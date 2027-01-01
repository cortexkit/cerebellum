use super::{Fixture, AGENT};
use cerebellum_ability::{items::Event, tokens::Platform};
use cerebellum_ability_service::for_tests::ability::{status::Block, stores::FakeStore};
use serde_json::Value;
use std::sync::Arc;

pub const KEY: &str = "read-while-permission-ends";
pub const TITLE: &str = "Private appointment";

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

pub fn fixture_with(block_read: Option<Arc<Block>>) -> Fixture {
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

pub fn withheld(reply: &Value) {
    assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
    assert!(!reply.to_string().contains(TITLE), "{reply}");
    assert!(reply.get("result").is_none(), "{reply}");
}
