//! What an ability read doesn't leave after its permission ended.

use super::*;
use crate::test_support::HANG_GUARD;

const KEY: &str = "read-while-permission-ends";
const TITLE: &str = "Private appointment";

fn events() -> Vec<Event> {
    vec![Event {
        id: "one".into(),
        calendar: "second".into(),
        title: Some(TITLE.into()),
        start_ms: Some(10),
        end_ms: Some(20),
        ..Default::default()
    }]
}

fn fixture_with(block_read: Option<Arc<Block>>) -> Fixture {
    let fixture = Fixture::with_source(
        Platform::Linux,
        FakeStore {
            events: events(),
            block_read,
            ..Default::default()
        },
    );
    fixture.head();
    fixture.seed(AGENT);
    fixture
}

async fn read(fixture: &Fixture) -> Value {
    let input = json!({"from_ms":0, "to_ms":60_000});
    let (ty, reply) = fixture
        .call_with_timeout(
            CHANNEL,
            CALENDAR,
            "events.list",
            input,
            Some(KEY),
            HANG_GUARD,
        )
        .await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    reply
}

fn withheld(reply: &Value) {
    assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
    assert!(!reply.to_string().contains(TITLE), "{reply}");
    assert!(reply.get("result").is_none(), "{reply}");
}

/// Neither the kept reply nor a repeat of the call has the event.
async fn nothing_is_kept(fixture: &Fixture) {
    crate::call_record_supervisor::settled_in_order(&fixture.planes).await;
    let kept = fixture
        .planes
        .calls
        .kept_body_for_test("reserved:prefrontal", KEY)
        .expect("the call keeps its refusal");
    withheld(&serde_json::from_slice(&kept).unwrap());
    withheld(&read(fixture).await);
    // Turning the ability on again doesn't bring the old answer back.
    fixture.seed(AGENT);
    withheld(&read(fixture).await);
    assert_eq!(fixture.source.scopes.lock().unwrap().len(), 1);
}

/// Run `change` once, when the next reply already waits to be sent.
fn before_the_next_reply(fixture: &Fixture, change: impl FnOnce(&AbilityGrants) + Send + 'static) {
    let change = Mutex::new(Some(change));
    let management = Arc::clone(&fixture.planes.management);
    *fixture
        .planes
        .egress_deadlines
        .stored_test_barrier
        .lock()
        .unwrap() = Some(Arc::new(move |_| {
        if let Some(change) = change.lock().unwrap().take() {
            change(management.abilities.ability_grants.as_ref().unwrap());
        }
        Box::pin(async {})
    }));
}

#[tokio::test]
async fn a_permission_withdrawn_or_replaced_during_the_read_withholds_the_answer() {
    for turned_on_again in [false, true] {
        let block = Arc::new(Block::default());
        let _release = Release(Arc::clone(&block));
        let fixture = fixture_with(Some(Arc::clone(&block)));
        let call = read(&fixture);
        tokio::pin!(call);
        tokio::select! {
            () = block.started.notified() => {},
            reply = &mut call => panic!("the read must start before a reply: {reply}"),
        }
        let store = fixture.store();
        let change = store.revoke(AGENT, CALENDAR).unwrap().unwrap();
        assert!(change.row_removed, "the withdrawal is confirmed");
        if turned_on_again {
            fixture.seed(AGENT);
        }
        block.release();
        withheld(&call.await);
        let audit = fixture.planes.activity_lines_for_test();
        assert!(audit.contains(r#""how":"ability_grant_required""#));
        assert!(!audit.contains(TITLE));
        nothing_is_kept(&fixture).await;
    }
}

#[tokio::test]
async fn a_permission_that_ends_while_the_answer_waits_to_be_sent_withholds_it() {
    let fixture = fixture_with(None);
    before_the_next_reply(&fixture, |store| {
        store.revoke(AGENT, CALENDAR).unwrap().unwrap();
    });
    withheld(&read(&fixture).await);
    nothing_is_kept(&fixture).await;
}

#[tokio::test]
async fn a_permission_that_ends_while_a_repeated_answer_waits_to_be_sent_withholds_it() {
    let fixture = fixture_with(None);
    let first = read(&fixture).await;
    assert_eq!(first["result"]["items"][0]["title"], TITLE);
    assert_eq!(read(&fixture).await, first);
    before_the_next_reply(&fixture, |store| {
        store.revoke(AGENT, CALENDAR).unwrap().unwrap();
    });
    withheld(&read(&fixture).await);
    nothing_is_kept(&fixture).await;
}

/// The refusal in place of an answer says that the ability may have changed
/// something, both when the answer is first sent and when it is repeated.
#[tokio::test]
async fn a_withheld_answer_says_that_the_ability_had_acted() {
    let fixture = fixture_with(None);
    let stamp = fixture.store().snapshot(AGENT, CALENDAR).unwrap().stamp;
    let kept =
        cerebellum_ability_service::for_tests::ability_use::kept_after_one_action(CALENDAR, stamp);
    fixture.store().revoke(AGENT, CALENDAR).unwrap().unwrap();
    let answer = json!({"ability": CALENDAR, "result": TITLE});

    let facts = fixture.planes.routes.get(CHANNEL, 1).unwrap();
    let (writer, mut outgoing) = mpsc::channel(1);
    crate::tool_dispatch::ability_calls::send_replay(
        &fixture.planes,
        &facts,
        &writer,
        (subc_protocol::PROTOCOL_VERSION, CHANNEL, 1, 7),
        answer.clone(),
        Some(kept.clone()),
        KEY.into(),
    )
    .await
    .unwrap();
    let sent = serde_json::from_slice(&outgoing.try_recv().unwrap().body).unwrap();
    let repeated = crate::ability_use::check_delivery(
        fixture.planes.ability_lookup(),
        AGENT,
        &answer,
        Some(&kept),
    )
    .await
    .unwrap()
    .unwrap();
    for refusal in [sent, repeated] {
        withheld(&refusal);
        assert_eq!(
            refusal["ability_progress"],
            json!({"host_calls":1,"acted":true})
        );
        assert!(
            refusal["remedy"]
                .as_str()
                .unwrap()
                .starts_with("Earlier steps may already have run"),
            "{refusal}"
        );
    }
}
