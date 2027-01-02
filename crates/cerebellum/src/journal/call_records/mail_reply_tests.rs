use super::*;
use crate::ability_grants::{AbilityGrants, GuardRefusal};
use std::num::NonZeroU64;

const PRINCIPAL: &str = "reserved:prefrontal";
const OWNER: &str = "synthetic-owner";
const KEY: &str = "test-key";

fn key() -> (String, String) {
    (PRINCIPAL.into(), KEY.into())
}

fn table_key() -> Key {
    Key::from((PRINCIPAL, KEY))
}

fn begin(calls: &CallRecords) -> Begin {
    calls.begin_tool(
        PRINCIPAL,
        KEY,
        "test-conversation",
        CallScope::Recorded(None),
        CallOriginRecord::Absent,
        1,
        Some(ReplayTool {
            name: Some(crate::flat_tools::ABILITY_USE.into()),
            agent: Some(OWNER.into()),
            action: ReplayAction::NoDispatch,
        }),
    )
}

fn make_frame(body: Value, ty: FrameType) -> Frame {
    Frame::build(
        ty,
        crate::control_flags(),
        1,
        1,
        7,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

fn settle(calls: &CallRecords, ticket: CallTicket, frame: &Frame) {
    calls.settle(
        ticket,
        Settlement::from_reply(
            frame,
            DispatchEvidence {
                gate_dispatched: true,
                ..Default::default()
            },
        ),
        2,
    );
}

async fn admitted(store: &Arc<AbilityGrants>) -> RecordedMail {
    store.enable_unrestricted_mail_fixture(OWNER);
    store
        .admit_mail(
            OWNER,
            crate::ability_grants::mail_limit::hold_cutoff(tokio::time::Instant::now(), None),
        )
        .await
        .unwrap()
        .recorded()
}

fn narrow_refusal() -> SafeReply {
    SafeReply::Withheld(
        json!({"outcome": GuardRefusal::MailLimitUnknown { retryable: true }.code(), "retryable": true}),
    )
}

#[cfg(mail_reviewed)]
#[tokio::test]
async fn mail_command_k6_an_early_settlement_return_is_not_a_terminal_write() {
    for ending in [
        "no_entry",
        "resumed_result",
        "no_entry_unknown",
        "unknown_written",
    ] {
        let store = Arc::new(AbilityGrants::in_memory());
        store.mail_call_records_opened(true).unwrap();
        let mail = admitted(&store).await;
        let cutoff = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let permit = store.fresh_mail_answer(OWNER, cutoff).await.unwrap();
        let reservation = store.reserve_mail_registry_test(&permit).unwrap();
        let calls = CallRecords::in_memory();
        let Begin::Execute(ticket) = begin(&calls) else {
            panic!("expected a new call")
        };
        calls.bind_mail_admission(PRINCIPAL.into(), KEY.into(), mail.clone());
        let revision = NonZeroU64::MIN;
        store.observe_mail_limit(OWNER, revision).unwrap();
        match ending {
            "no_entry" | "no_entry_unknown" => {
                calls.lock().entries.remove(&table_key());
            }
            "resumed_result" => {
                calls
                    .lock()
                    .entries
                    .get_mut(&table_key())
                    .unwrap()
                    .resumed_result = true;
            }
            _ => {}
        }
        if ending.ends_with("unknown") || ending == "unknown_written" {
            calls.settle_unknown(ticket, 2);
        } else {
            settle(
                &calls,
                ticket,
                &make_frame(json!({"result":{"status":"created"}}), FrameType::Response),
            );
        }
        assert!(
            !store.mail_limit_drained_for_test(OWNER, revision),
            "native work is still running"
        );
        mail.command_native_returned(reservation);
        assert_eq!(
            store.mail_limit_drained_for_test(OWNER, revision),
            ending == "unknown_written",
            "{ending}"
        );
    }
}

#[tokio::test]
async fn mail_release_before_or_after_settlement_gets_the_same_safe_reply() {
    for before in [false, true] {
        let store = Arc::new(AbilityGrants::in_memory());
        let mail = admitted(&store).await;
        let calls = CallRecords::in_memory();
        let Begin::Execute(ticket) = begin(&calls) else {
            panic!("expected a new call")
        };
        calls.bind_mail_admission(PRINCIPAL.into(), KEY.into(), mail.clone());
        let reply = make_frame(
            json!({"result": {"status": "created"}}),
            FrameType::Response,
        );
        let settle_command = |ticket| {
            calls.settle(
                ticket,
                Settlement::from_reply(
                    &reply,
                    DispatchEvidence {
                        gate_dispatched: true,
                        committed: true,
                        ..Default::default()
                    },
                ),
                2,
            );
        };
        let latch = || {
            mail.choose_reply(narrow_refusal());
            calls.keep_safe_mail_reply(
                &key(),
                &mail,
                Frame {
                    header: reply.header,
                    body: Vec::new(),
                },
            );
        };
        if before {
            latch();
            assert!(matches!(begin(&calls), Begin::InFlight));
            settle_command(ticket);
        } else {
            settle_command(ticket);
            assert!(matches!(begin(&calls), Begin::MailReplay(_)));
            latch();
        }
        let Begin::MailReplay(replay) = begin(&calls) else {
            panic!("the refusal has a cache place")
        };
        assert!(
            matches!(calls.mail_payload(&key(), &replay.mail, None), MailPayload::Safe(safe) if safe == narrow_refusal())
        );
        calls
            .lock()
            .entries
            .get_mut(&table_key())
            .unwrap()
            .cached_at = Some(Instant::now() - CACHE_MAX_AGE - Duration::from_secs(1));
        assert!(matches!(begin(&calls), Begin::NotRetained { .. }));
        // A delayed update must not resurrect the evicted safe frame.
        latch();
        assert!(matches!(begin(&calls), Begin::NotRetained { .. }));
    }
}

#[tokio::test]
async fn mail_release_old_frame_cannot_change_a_new_call_under_the_same_key() {
    let store = Arc::new(AbilityGrants::in_memory());
    let old = admitted(&store).await;
    let calls = CallRecords::in_memory();
    let Begin::Execute(ticket) = begin(&calls) else {
        panic!("expected first call")
    };
    calls.bind_mail_admission(PRINCIPAL.into(), KEY.into(), old.clone());
    let frame = make_frame(json!({"result": "old"}), FrameType::Response);
    settle(&calls, ticket, &frame);
    let Begin::MailReplay(replay) = begin(&calls) else {
        panic!("expected metadata")
    };
    let hold = store
        .hold_mail_replay(
            &replay.mail,
            tokio::time::Instant::now() + Duration::from_secs(5),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        calls.mail_payload(&key(), &replay.mail, Some(&hold)),
        MailPayload::Full(_)
    ));
    // Reach the normal key-count bound with newer calls. The old settled key
    // can go while its separate delivery still owns a hold.
    for i in 0..MAX_RECORDS {
        assert!(matches!(
            calls.begin_tool(
                PRINCIPAL,
                &format!("other-test-key-{i}"),
                "test-conversation",
                CallScope::Recorded(None),
                CallOriginRecord::Absent,
                3,
                None,
            ),
            Begin::Execute(_)
        ));
    }
    if matches!(calls.lookup(PRINCIPAL, KEY), Lookup::Own(_)) {
        let mut inner = calls.lock();
        assert!(CallRecords::apply_retention(&mut inner, 3, None));
    }
    assert!(matches!(calls.lookup(PRINCIPAL, KEY), Lookup::Unknown));
    let new = admitted(&store).await;
    let Begin::Execute(ticket) = begin(&calls) else {
        panic!("evicted key can run again")
    };
    calls.bind_mail_admission(PRINCIPAL.into(), KEY.into(), new.clone());
    let new_frame = make_frame(json!({"result": "new"}), FrameType::Response);
    settle(&calls, ticket, &new_frame);

    old.choose_reply(narrow_refusal());
    calls.keep_safe_mail_reply(&key(), &old, frame);
    assert!(matches!(
        calls.mail_payload(&key(), &old, Some(&hold)),
        MailPayload::Missing
    ));
    assert!(new.safe_reply().is_none());
    assert!(matches!(
        calls.mail_payload(&key(), &new, Some(&hold)),
        MailPayload::Missing
    ));
    let new_hold = store
        .hold_mail_replay(&new, tokio::time::Instant::now() + Duration::from_secs(5))
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(calls.mail_payload(&key(), &new, Some(&new_hold)), MailPayload::Full(full) if full.result() == Some(json!({"result": "new"})))
    );
    drop(hold);
}

#[tokio::test]
async fn mail_release_limit_between_metadata_and_payload_retires_the_replay() {
    let store = Arc::new(AbilityGrants::in_memory());
    let mail = admitted(&store).await;
    let calls = CallRecords::in_memory();
    let Begin::Execute(ticket) = begin(&calls) else {
        panic!("expected a new call")
    };
    calls.bind_mail_admission(PRINCIPAL.into(), KEY.into(), mail.clone());
    let private = make_frame(
        json!({"code": "test_error", "message": "test private detail"}),
        FrameType::Error,
    );
    settle(&calls, ticket, &private);
    let Begin::MailReplay(replay) = begin(&calls) else {
        panic!("error also returns only metadata")
    };
    let cutoff = tokio::time::Instant::now() + Duration::from_secs(5);
    let first = store
        .hold_mail_replay(&replay.mail, cutoff)
        .await
        .unwrap()
        .unwrap();
    let MailPayload::Full(control) = calls.mail_payload(&key(), &replay.mail, Some(&first)) else {
        panic!("permitted control")
    };
    assert!(control.result().is_none());
    assert_eq!(control.readdressed(1, 1, 1, 7).body, private.body);
    store.observe_mail_limit(OWNER, NonZeroU64::MIN).unwrap();
    assert_eq!(
        store.hold_mail_replay(&replay.mail, cutoff).await.err(),
        Some(GuardRefusal::MailLimited)
    );
    assert_eq!(
        mail.flights_for_test(),
        1,
        "only the replay admitted before the limit drains"
    );
    assert!(matches!(
        calls.mail_payload(&key(), &replay.mail, None),
        MailPayload::Missing
    ));
    mail.choose_reply(narrow_refusal());
    assert!(matches!(
        calls.mail_payload(&key(), &replay.mail, Some(&first)),
        MailPayload::Safe(_)
    ));
    assert!(store
        .hold_mail_replay(&replay.mail, cutoff)
        .await
        .unwrap()
        .is_none());
    drop(first);
    assert_eq!(mail.flights_for_test(), 0);
}

#[test]
fn mail_release_an_ordinary_ability_replays_its_original_bytes() {
    let calls = CallRecords::in_memory();
    let Begin::Execute(ticket) = begin(&calls) else {
        panic!("expected a new call")
    };
    let frame = make_frame(json!({"result": "calendar fixture"}), FrameType::Response);
    settle(&calls, ticket, &frame);
    let Begin::AbilityReplay(reply, _, None) = begin(&calls) else {
        panic!("ordinary replay is unchanged")
    };
    assert_eq!(reply.readdressed(1, 1, 1, 7).body, frame.body);
}

#[tokio::test]
async fn mail_release_retained_reading_is_not_a_late_result_or_a_withdraw_body() {
    let store = Arc::new(AbilityGrants::in_memory());
    let mail = admitted(&store).await;
    let calls = CallRecords::in_memory();
    let Begin::Execute(ticket) = begin(&calls) else {
        panic!("expected a new call")
    };
    calls.bind_mail_admission(PRINCIPAL.into(), KEY.into(), mail);
    settle(
        &calls,
        ticket,
        &make_frame(json!({"result": {"count": 17}}), FrameType::Response),
    );
    assert!(matches!(begin(&calls), Begin::MailReplay(_)));

    let Lookup::Own(snapshot) = calls.lookup(PRINCIPAL, KEY) else {
        panic!("the call is still known")
    };
    assert!(snapshot.reply.is_none());
    assert!(withdraw_answer(&snapshot).get("result").is_none());
    let results = calls
        .late_results(
            PRINCIPAL,
            &cortexkit_role_tool_provider::late_results::LateResultsRequest::new(),
            3,
        )
        .unwrap();
    assert!(results.entries.is_empty());
}
