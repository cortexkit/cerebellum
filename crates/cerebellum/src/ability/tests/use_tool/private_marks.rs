//! Which sessions count as having read private content after an ability call.

use super::*;
use crate::{
    private_content::PrivateContent,
    private_content_marks_tests::{exact_scope, head_stamp},
};
use subc_protocol::scope::ParentState;

impl Fixture {
    /// The sources a session of the granted agent answers with.
    pub(super) fn marks(&self, scope: &str) -> Value {
        let answer = self
            .planes
            .private_content
            .answer_exact_at(&head_stamp(scope, AGENT), crate::wall_clock_ms());
        assert_eq!(answer["private_content"], answer["sources"] != json!([]));
        answer["sources"].clone()
    }

    /// Start from an unmarked store, so later marks have only later causes.
    pub(super) fn forget_marks(&mut self) {
        self.planes.private_content = Arc::new(PrivateContent::in_memory());
    }

    fn bind_head(&self, channel: u16, scope: &str) {
        self.bind(
            channel,
            scope,
            false,
            Some(AGENT),
            true,
            ABILITY_USE_CAPABILITY,
        );
    }

    fn bind_run(&self, channel: u16, scope: &str, parent: Option<&ScopeStamp>) {
        let stamp = ScopeStamp::new(
            principal("prefrontal").unwrap(),
            scope,
            1,
            ScopeKind::Ephemeral,
        )
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_delegates(true)
                .with_agent_id(Some(AGENT.into()))
                .with_run_id(Some(scope.into())),
        )
        .with_parent(parent.map(exact_scope))
        .with_parent_state(parent.map(|_| ParentState::Linked));
        let mut facts = AcceptedBindFacts::from_bind(
            &BindIdentity::new("ability-use-fixture", "session"),
            principal("prefrontal"),
            None,
            None,
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        )
        .with_scope(Some(stamp));
        facts.effective_capability_scope = Some(vec![ABILITY_USE_CAPABILITY.into()]);
        self.planes.routes.insert(channel, 1, facts);
    }
}

#[tokio::test]
async fn every_personal_store_marks_even_for_an_empty_container_list() {
    let fixture = Fixture::with_source(Platform::MacOs, FakeStore::default());
    for (index, (token, ability, action)) in native::BUILTINS.into_iter().enumerate() {
        let channel = CHANNEL + index as u16;
        fixture.bind_head(channel, ability);
        fixture.seed_picks(AGENT, token, &["first"]);
        assert_eq!(fixture.marks(ability), json!([]));
        let (ty, reply) = fixture
            .call(channel, ability, action, json!({}), None)
            .await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        assert_eq!(reply["result"], json!({"items":[]}));
        assert_eq!(fixture.marks(ability), json!(["desktop_app"]), "{ability}");
    }
}

#[tokio::test]
async fn refusals_with_fixed_text_do_not_mark_when_sent_or_repeated() {
    for (availability, read_error, outcome) in [
        (Some("permission_missing"), None, "permission_missing"),
        (None, Some(Refusal::ItemNotFound), "ability_item_not_found"),
        (None, Some(Refusal::ScopeStale), "ability_scope_stale"),
        (None, Some(Refusal::SourceFailed), "ability_source_failed"),
    ] {
        let fixture = Fixture::with_source(
            Platform::Linux,
            FakeStore {
                availability,
                read_error,
                ..Default::default()
            },
        );
        fixture.head();
        fixture.seed(AGENT);
        for _ in 0..2 {
            let reply = fixture.calendar(Some("refused-read")).await;
            assert_eq!(reply["outcome"], outcome);
            assert_eq!(fixture.marks("ability-head"), json!([]), "{outcome}");
        }
    }
}

#[tokio::test]
async fn a_repeated_answer_marks_the_run_and_the_parent_session_receiving_it() {
    let mut fixture = Fixture::new(None);
    let parent = head_stamp("parent-session", AGENT);
    fixture.bind_head(CHANNEL + 1, "parent-session");
    fixture.bind_head(CHANNEL + 2, "other-session");
    fixture.bind_run(CHANNEL, "ability-run", None);
    fixture.seed(AGENT);
    let key = Some("repeated-read");
    let original = fixture.calendar(key).await;
    assert_eq!(original["result"], json!({"items":[]}));
    assert_eq!(fixture.marks("ability-run"), json!(["desktop_app"]));
    assert_eq!(fixture.marks("parent-session"), json!([]));

    // The kept answer stays with the session that asked, even for the same agent.
    let (ty, refused) = fixture
        .call(CHANNEL + 2, CALENDAR, "calendars.list", json!({}), key)
        .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(refused["code"], "call_result_not_retained");
    assert_eq!(fixture.marks("other-session"), json!([]));

    // The run is bound again, now linked to a session the first answer never
    // reached. Only the repeated answer can mark either of them.
    fixture.forget_marks();
    fixture.bind_run(CHANNEL, "ability-run", Some(&parent));
    assert_eq!(fixture.calendar(key).await, original);
    assert_eq!(fixture.source.scopes.lock().unwrap().len(), 1);
    assert_eq!(fixture.marks("ability-run"), json!(["desktop_app"]));
    assert_eq!(fixture.marks("parent-session"), json!(["desktop_app"]));
    assert_eq!(fixture.marks("other-session"), json!([]));

    fixture.forget_marks();
    fixture.store().revoke(AGENT, CALENDAR).unwrap().unwrap();
    assert_eq!(
        fixture.calendar(key).await["outcome"],
        "ability_grant_required"
    );
    assert_eq!(fixture.marks("ability-run"), json!([]));
}

#[tokio::test]
async fn a_permission_withdrawn_while_the_mark_is_written_withholds_the_answer() {
    let scratch = cortexkit_test_support::ScratchDir::new("ability-mark-withdrawn");
    let mut fixture = Fixture::new(None);
    let marks = Arc::new(PrivateContent::open(scratch.path().join("marks.json")));
    marks.set_write_deadline(crate::test_support::HANG_GUARD);
    fixture.planes.private_content = Arc::clone(&marks);
    fixture.head();
    fixture.seed(AGENT);
    let management = Arc::clone(&fixture.planes.management);
    *marks.write_hook.lock().unwrap() = Some(Arc::new(move || {
        let grants = management.ability_grants.as_ref().unwrap();
        // The second write finds nothing left to withdraw.
        let _ = grants.revoke(AGENT, CALENDAR).unwrap();
    }));
    for _ in 0..2 {
        let reply = fixture.calendar(Some("withdrawn-while-marking")).await;
        assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
        assert!(reply.get("result").is_none(), "{reply}");
    }
    assert_eq!(fixture.source.scopes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_store_answer_waits_for_its_mark_and_a_late_write_fails_closed() {
    let scratch = cortexkit_test_support::ScratchDir::new("ability-mark-write");
    let mut fixture = Fixture::new(None);
    let marks = Arc::new(PrivateContent::open(scratch.path().join("marks.json")));
    fixture.planes.private_content = Arc::clone(&marks);
    let block = Arc::new(Block::default());
    let release = Release(Arc::clone(&block));
    let held = Arc::clone(&block);
    *marks.write_hook.lock().unwrap() = Some(Arc::new(move || {
        held.started.notify_one();
        let mut done = held.done.lock().unwrap();
        while !*done {
            done = held.wake.wait(done).unwrap();
        }
    }));
    fixture.head();
    fixture.seed(AGENT);
    assert_eq!(fixture.marks("unrelated-session"), json!([]));

    let call = fixture.calendar(None);
    tokio::pin!(call);
    tokio::select! {
        reply = &mut call => panic!("the answer left before its mark was written: {reply}"),
        () = block.started.notified() => {}
    }
    assert_eq!(fixture.marks("ability-head"), json!(["desktop_app"]));
    assert_eq!(fixture.marks("unrelated-session"), json!([]));
    assert_eq!(call.await["result"], json!({"items":[]}));
    assert_eq!(marks.health(), "unreadable");
    assert_eq!(
        fixture.marks("unrelated-session"),
        json!(["person_browser", "desktop_app", "signed_in_site"])
    );
    drop(release);
    marks.wait_for_writer().await;
}
