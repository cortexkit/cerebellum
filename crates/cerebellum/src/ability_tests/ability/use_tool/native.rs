use super::*;

use crate::for_tests::abilities::use_tool::native_event as event;
use crate::{ability_helper::PermissionStatus, permission_setup as setup};
use setup::SetupCall;

#[tokio::test]
async fn permission_setup_standing_head_grant_needs_no_card_and_never_awaits_daemon() {
    let mut fixture = Fixture::with_source(Platform::MacOs, FakeStore::default());
    let (reader, status) = crate::ability_tests::readers::for_readers::for_permission_setup_test();
    Arc::get_mut(&mut fixture.planes.management)
        .unwrap()
        .abilities
        .abilities = reader.into();
    fixture.head();
    fixture.seed(AGENT);
    let (signals, mut calls) = setup::scripted_signals();
    fixture.planes.permission_setup = signals;
    let bound = std::time::Duration::from_secs(2);
    let refusal = json!({
        "outcome": "permission_missing",
        "message": "the ability token is unavailable",
        "ability_progress": {"host_calls": 1, "acted": false},
    });

    for service_reply in [
        Err(setup::Error::Refused {
            code: "desktop_unavailable".into(),
        }),
        Ok((setup::RequestId("calendar-request".into()), 300_000)),
    ] {
        let reply = tokio::time::timeout(bound, fixture.calendar(None))
            .await
            .expect("tool reply does not wait for setup_show");
        assert_eq!(reply, refusal);
        let Some(SetupCall::Show(feature, permissions, resolve)) =
            tokio::time::timeout(bound, calls.recv())
                .await
                .expect("standing head grant should signal without a card")
        else {
            panic!("expected a setup_show call");
        };
        assert_eq!(feature, setup::Feature::Calendar);
        assert_eq!(permissions, [setup::Permission::Calendars]);
        // The helper and tool can finish successfully before the daemon has
        // returned the show id. Withdrawal must still use that id.
        if service_reply.is_ok() {
            status(PermissionStatus::Granted);
            let reply = tokio::time::timeout(bound, fixture.calendar(None))
                .await
                .unwrap();
            assert_eq!(reply["result"], json!({"items":[]}));
        }
        resolve
            .send(service_reply)
            .expect("setup_show is still pending after the tool replied");
    }
    let Some(SetupCall::Withdraw(id)) = tokio::time::timeout(bound, calls.recv()).await.unwrap()
    else {
        panic!("expected a setup_withdraw call");
    };
    assert_eq!(id, setup::RequestId("calendar-request".into()));
}

#[tokio::test]
async fn calendar_success_and_paging_match_the_pinned_reply_without_marking_private_content() {
    let fixture = Fixture::with_source(
        Platform::Linux,
        FakeStore {
            events: vec![
                event("outside-private-title", "outside", 1),
                event("event-b", "bound", 20),
                event("event-a", "bound", 10),
            ],
            ..Default::default()
        },
    );
    fixture.head();
    fixture.seed_picks(AGENT, Token::Calendar, &["bound"]);
    let input = json!({"from_ms":0, "to_ms":100, "limit":1});
    let first = fixture.native(CALENDAR, "events.list", input.clone()).await;
    let pinned =
        include_str!("../../../../tests/vectors/ability-access-v1/calendar-use.reply.json");
    assert_eq!(
        format!("{}\n", serde_json::to_string_pretty(&first).unwrap()),
        pinned
    );
    // The pinned result includes the first page and cursor from the retired ability.call method.
    let pinned: Value = serde_json::from_str(pinned).unwrap();

    let mut next = input;
    next["cursor"] = first["result"]["next_cursor"].clone();
    let second = fixture.native(CALENDAR, "events.list", next.clone()).await;
    let mut next_event = pinned["result"]["items"][0].clone();
    next_event["id"] = json!("event-b");
    next_event["title"] = json!("Fixture event-b");
    next_event["start_ms"] = json!(20);
    next_event["end_ms"] = json!(25);
    assert_eq!(second["result"], json!({"items":[next_event]}));
    let (heads, runs) = fixture.planes.private_content.state_for_test();
    assert!(heads.is_empty() && runs.is_empty());

    fixture.seed_picks(AGENT, Token::Calendar, &["first"]);
    assert_eq!(
        fixture.native(CALENDAR, "events.list", next).await["outcome"],
        "ability_args_invalid"
    );
    assert_eq!(
        *fixture.source.steps.lock().unwrap(),
        ["status", "read", "status", "read"]
    );
    let journal = fixture.planes.activity_lines_for_test();
    for content in [
        "outside-private-title",
        "Fixture event-a",
        "Fixture event-b",
        first["result"]["next_cursor"].as_str().unwrap(),
    ] {
        assert!(
            !journal.contains(content),
            "journal contains private content: {content}"
        );
    }
}

#[tokio::test]
async fn a_hung_activity_writer_does_not_delay_or_refuse_a_native_read() {
    use cerebellum_core::activity::{ActivityLog, Code, Place, Who};
    use std::{io, sync::mpsc as signal};

    struct Hung(signal::Sender<()>, signal::Receiver<()>);
    impl io::Write for Hung {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let _ = self.0.send(());
            let _ = self.1.recv();
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let (writing, started) = signal::channel();
    let (_release, wait) = signal::channel();
    let mut fixture = Fixture::with_source(Platform::Linux, FakeStore::default());
    fixture.planes.activity = ActivityLog::with_test_writer(Hung(writing, wait));
    fixture.planes.activity.note(
        Who::module(None),
        Code::new("control"),
        Place::unknown(),
        Code::new("ok"),
    );
    let guard = crate::test_support::HANG_GUARD;
    started.recv_timeout(guard).unwrap();
    fixture.flow();
    fixture.seed(AGENT);
    let reply = tokio::time::timeout(guard, fixture.native(CALENDAR, "calendars.list", json!({})))
        .await
        .unwrap();
    assert!(reply["result"]["items"].is_array(), "{reply}");
    assert_eq!(*fixture.source.steps.lock().unwrap(), ["status", "read"]);
}
