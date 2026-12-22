//! What a built-in ability read doesn't leave after its permission ended.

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
            change(management.ability_grants.as_ref().unwrap());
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
        let audit = fixture.planes.browser.journal_export_for_test().await;
        assert!(audit.contains(r#""outcome":"ability_grant_required""#));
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
