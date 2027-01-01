//! Resends of a Calendar change. Each test records the first call and its reply
//! as the change itself would, then sends the resend over the wire.

use cerebellum_ability::changes::target::GrantGeneration;
use cortexkit_test_support::ScratchDir;

use super::*;
use crate::{
    ability_grants::organizer::fixture::{Store, StoredAbility},
    flat_tools::COMPUTER_USE,
    journal::call_records::{
        principal_label, Begin, CallRecords, CallScope, CallTicket, DispatchEvidence,
        InMemoryCallRecordStorage, ReplayAction, ReplayTool, ScopeIdentity, Settlement,
    },
};
use cerebellum_ability_service::for_tests::organizer::kept_change;
use cerebellum_core::journal::CallOriginRecord;

const EDIT: &str = "events.edit";
const PAIR: (&str, StoredAbility) = (AGENT, StoredAbility::Calendar);
const NEVER_COMMITTED: DispatchEvidence = DispatchEvidence {
    gate_dispatched: false,
    committed: false,
    commit_point: true,
    unattributed_commit: false,
    refused_before_dispatch: false,
};
const COMMITTED: DispatchEvidence = DispatchEvidence {
    committed: true,
    ..NEVER_COMMITTED
};

struct Rig {
    f: Fixture,
    records: InMemoryCallRecordStorage,
    home: ScratchDir,
}

impl std::ops::Deref for Rig {
    type Target = Fixture;
    fn deref(&self) -> &Fixture {
        &self.f
    }
}

/// A computer where this Fonso may read and change one calendar.
fn rig() -> Rig {
    let home = ScratchDir::new("organizer-resends");
    let mut f = Fixture::with_source(Platform::MacOs, FakeStore::default());
    let management = Arc::get_mut(&mut f.planes.management).unwrap();
    management.abilities.ability_grants = Some(Arc::new(Store::open(&home).bind(
        AbilityGrants::at_data_home(&home, Some("test-computer".into())),
    )));
    f.head();
    f.seed(AGENT);
    let records = InMemoryCallRecordStorage::new();
    let mut rig = Rig { f, records, home };
    rig.restart_records();
    rig.turn_on();
    rig
}

#[test]
fn a_kept_change_requires_both_the_grant_and_its_live_opt_in() {
    let rig = rig();
    assert!(kept_change(rig.store(), AGENT, CALENDAR).is_some());
    rig.turn_off();
    assert!(rig.store().snapshot(AGENT, CALENDAR).unwrap().row.is_some());
    assert!(kept_change(rig.store(), AGENT, CALENDAR).is_none());
    rig.turn_on();
    rig.store().revoke(AGENT, CALENDAR).unwrap().unwrap();
    assert!(kept_change(rig.store(), AGENT, CALENDAR).is_none());
}

impl Rig {
    fn restart_records(&mut self) {
        self.f.planes.calls = Arc::new(CallRecords::open(
            Box::new(self.records.clone()),
            crate::wall_clock_ms(),
        ));
    }

    fn changes(&self) -> Store {
        Store::bound(self.store())
    }

    fn grant(&self) -> GrantRow {
        self.store().snapshot(AGENT, CALENDAR).unwrap().row.unwrap()
    }

    fn turn_on(&self) {
        let grant = self.grant();
        let changes = self.changes();
        changes.enable_grants(&[&grant], 1).unwrap();
    }

    fn turn_off(&self) {
        let changes = self.changes();
        changes.replace_grants(&[PAIR]).unwrap();
    }

    fn generation(&self) -> GrantGeneration {
        let changes = self.changes();
        changes.live_opt_in(&self.grant()).unwrap().unwrap()
    }

    /// Admit the first call as the dispatcher does.
    fn begin(&self, key: &str) -> CallTicket {
        let facts = self.planes.routes.get(CHANNEL, 1).unwrap();
        let begun = self.planes.calls.begin_tool(
            &principal_label(facts.principal.as_ref()),
            key,
            &facts.identity.conversation_key,
            CallScope::Recorded(facts.scope.as_ref().map(ScopeIdentity::from_stamp)),
            CallOriginRecord::Absent,
            crate::wall_clock_ms(),
            Some(ReplayTool {
                name: Some(ABILITY_USE.into()),
                agent: Some(AGENT.into()),
                action: ReplayAction::NoDispatch,
            }),
        );
        let Begin::Execute(ticket) = begun else {
            panic!("a new key runs: {begun:?}");
        };
        ticket
    }

    /// Bind the permission the change runs under now.
    fn bind_change(&self, key: &str) {
        self.planes.calls.bind_ability_grant(
            "reserved:prefrontal".into(),
            key.into(),
            kept_change(self.store(), AGENT, CALENDAR).unwrap(),
        );
    }

    fn settle(&self, ticket: CallTicket, reply: &Value, evidence: DispatchEvidence) {
        self.settle_frame(ticket, FrameType::Response, reply, evidence);
    }

    fn settle_frame(
        &self,
        ticket: CallTicket,
        ty: FrameType,
        reply: &Value,
        evidence: DispatchEvidence,
    ) {
        let body = serde_json::to_vec(reply).unwrap();
        let frame = Frame::build(ty, crate::control_flags(), CHANNEL, 1, 7, body).unwrap();
        self.planes.calls.settle(
            ticket,
            Settlement::from_reply(&frame, evidence),
            crate::wall_clock_ms(),
        );
    }

    /// A finished change whose reply is kept.
    fn finished(&self, key: &str, reply: &Value) {
        let ticket = self.begin(key);
        self.bind_change(key);
        self.settle(ticket, reply, COMMITTED);
    }

    async fn resend(&self, key: &str) -> (FrameType, Value) {
        // Nothing in the resend's own input matters, not even whether it is valid.
        self.call(CHANNEL, CALENDAR, EDIT, json!({"private": 1}), Some(key))
            .await
    }

    async fn assert_error(&self, key: &str, code: &str, text: &str) {
        let (ty, reply) = self.resend(key).await;
        assert_eq!(ty, FrameType::Error, "{key}: {reply}");
        assert_eq!(reply["code"], code, "{key}: {reply}");
        assert!(
            reply["message"].as_str().unwrap().contains(text),
            "{key}: {reply}"
        );
    }

    async fn assert_withheld(&self) {
        self.assert_error("done", "call_result_not_retained", "'unrecorded'")
            .await;
        for key in ["uncertain", "stopped", "error"] {
            self.assert_error(key, "call_outcome_unknown", "may or may not have run")
                .await;
        }
    }

    fn assert_nothing_ran(&self, records: usize) {
        assert_eq!(self.planes.calls.record_count(), records);
        assert_eq!(self.service.opens(), 0);
        assert!(self.source.steps.lock().unwrap().is_empty());
    }
}

fn done() -> Value {
    json!({"ability": CALENDAR, "version": "1.0.0", "action": EDIT,
        "result": {"status": "done", "id": "private-id", "revision": "private-revision"}})
}

fn uncertain() -> Value {
    json!({"ability": CALENDAR, "version": "1.0.0", "action": EDIT,
        "result": {"status": "uncertain"}, "effect_status": "effect_indeterminate"})
}

/// The reply a stop chooses while the change is still running.
fn stopped() -> Value {
    json!({"outcome": "dispatch_outcome_unknown", "effect_status": "effect_indeterminate"})
}

/// Every reply that may be withheld.
fn finish_all(rig: &Rig) {
    rig.finished("done", &done());
    rig.finished("uncertain", &uncertain());
    rig.finished("stopped", &stopped());
    let ticket = rig.begin("error");
    rig.bind_change("error");
    let error = json!({"code": "internal_error", "message": "The call failed."});
    rig.settle_frame(ticket, FrameType::Error, &error, COMMITTED);
}

#[tokio::test]
async fn a_kept_reply_is_repeated_while_its_grant_and_opt_in_hold_whatever_the_input() {
    let rig = rig();
    finish_all(&rig);
    for (key, reply) in [
        ("done", done()),
        ("uncertain", uncertain()),
        ("stopped", stopped()),
    ] {
        for (ability, action, input) in [
            (CALENDAR, EDIT, json!({"private": 1})),
            (CALENDAR, "events.delete", json!({})),
            (CALENDAR, "calendars.list", json!({})),
            ("@cortexkit/ability-contacts", "no.such.action", json!(7)),
        ] {
            let resent = rig.call(CHANNEL, ability, action, input, Some(key)).await;
            assert_eq!(resent, (FrameType::Response, reply.clone()));
        }
    }
    assert_eq!(rig.resend("error").await.1["code"], "internal_error");
    rig.assert_nothing_ran(4);
}

#[tokio::test]
async fn a_reply_is_withheld_once_its_opt_in_or_grant_no_longer_holds() {
    // Turning changes off and on again leaves the grant and its stamp alone.
    let rig = rig();
    finish_all(&rig);
    let before = rig.store().snapshot(AGENT, CALENDAR).unwrap();
    rig.turn_off();
    rig.assert_withheld().await;
    rig.turn_on();
    assert_eq!(rig.store().snapshot(AGENT, CALENDAR).unwrap(), before);
    rig.assert_withheld().await;
    rig.assert_nothing_ran(4);

    // The same grant made again keeps the opt-in's digest but not the stamp.
    let rig = self::rig();
    finish_all(&rig);
    let row = rig.grant();
    rig.store().revoke(AGENT, CALENDAR).unwrap().unwrap();
    rig.assert_withheld().await;
    // A build with only the readers can write the same read row without
    // touching the separate change store. It cannot restore the stamp that
    // the earlier call lost when its read permission was removed.
    let readers = AbilityGrants::at_data_home(&rig.home, Some("test-computer".into()));
    let stamp = readers.snapshot(AGENT, CALENDAR).unwrap().stamp;
    let saved = readers.compare_and_write(row.clone(), stamp).unwrap();
    assert!(saved.is_some());
    assert_eq!(rig.grant(), row);
    rig.generation();
    rig.assert_withheld().await;
    rig.assert_nothing_ran(4);
}

#[tokio::test]
async fn a_reply_is_withheld_when_its_permission_cannot_be_checked() {
    let mut rig = rig();
    finish_all(&rig);
    let path = cerebellum_core::format_floor::module_directory(&rig.home)
        .join(cerebellum_core::format_floor::ABILITY_CHANGES_TREE)
        .join("ability-changes.json");
    let saved = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"unreadable").unwrap();
    rig.assert_withheld().await;
    std::fs::write(&path, saved).unwrap();
    assert_eq!(rig.resend("done").await.1, done());

    // The call ended without its permission being recorded.
    let ticket = rig.begin("unbound");
    rig.settle(ticket, &done(), COMMITTED);
    rig.assert_error("unbound", "call_result_not_retained", "'unrecorded'")
        .await;

    let management = Arc::get_mut(&mut rig.f.planes.management).unwrap();
    management.abilities.ability_grants = None;
    rig.assert_withheld().await;
    rig.assert_nothing_ran(5);
}

#[tokio::test]
async fn a_kept_refusal_is_repeated_without_checking_the_permission() {
    let rig = rig();
    let refusal = |code: &str| json!({"outcome": code, "message": "Nothing was changed."});
    let ticket = rig.begin("declined");
    rig.settle(ticket, &refusal("declined"), NEVER_COMMITTED);
    // The permission is bound before the change can be handed over.
    let ticket = rig.begin("withdrawn");
    rig.bind_change("withdrawn");
    rig.settle(ticket, &refusal("withdrawn"), NEVER_COMMITTED);
    // The framework refused the save after the journal commit.
    rig.finished("not_saved", &refusal("not_saved"));
    let ticket = rig.begin("error");
    rig.bind_change("error");
    let error = json!({"code": "internal_error", "message": "The call failed."});
    rig.settle_frame(ticket, FrameType::Error, &error, NEVER_COMMITTED);

    rig.turn_off();
    rig.store().revoke(AGENT, CALENDAR).unwrap().unwrap();
    for code in ["declined", "withdrawn", "not_saved"] {
        assert_eq!(
            rig.resend(code).await,
            (FrameType::Response, refusal(code)),
            "{code}"
        );
    }
    assert_eq!(rig.resend("error").await, (FrameType::Error, error));
    rig.assert_nothing_ran(4);
}

#[tokio::test]
async fn without_a_kept_reply_the_record_answers_also_after_a_restart() {
    let mut rig = rig();
    finish_all(&rig);
    rig.finished("not_saved", &json!({"outcome": "not_saved"}));
    let ticket = rig.begin("declined");
    rig.settle(ticket, &json!({"outcome": "declined"}), NEVER_COMMITTED);
    let ticket = rig.begin("no-reply");
    rig.planes
        .calls
        .settle_unknown(ticket, crate::wall_clock_ms());
    // Another call in the same scope used this key to read.
    rig.finished(
        "read",
        &json!({"ability": CALENDAR, "action": "calendars.list", "result": {"items": []}}),
    );
    let running = rig.begin("running");
    rig.assert_error("running", "call_in_flight", "not run a second time")
        .await;

    let facts = rig.planes.routes.get(CHANNEL, 1).unwrap();
    rig.planes
        .calls
        .end_conversation(&facts.identity.conversation_key);
    for restarted in [false, true] {
        if restarted {
            rig.restart_records();
            // Its call was still running when the module stopped.
            rig.assert_error("running", "call_outcome_unknown", "may or may not have run")
                .await;
        }
        rig.assert_withheld().await;
        rig.assert_error(
            "no-reply",
            "call_outcome_unknown",
            "may or may not have run",
        )
        .await;
        for (key, outcome) in [
            ("not_saved", "'not_saved'"),
            ("declined", "'declined'"),
            ("read", "'unrecorded'"),
        ] {
            rig.assert_error(key, "call_result_not_retained", outcome)
                .await;
        }
    }
    drop(running);
    rig.assert_nothing_ran(9);
}

#[tokio::test]
async fn another_caller_tool_or_scope_gets_the_existing_refusal() {
    let rig = rig();
    finish_all(&rig);
    let _running = rig.begin("running");
    let bind = |channel, scope, agent| {
        rig.bind(
            channel,
            scope,
            false,
            Some(agent),
            true,
            ABILITY_USE_CAPABILITY,
        );
    };
    bind(CHANNEL + 1, "ability-head", "another-fonso");
    bind(CHANNEL + 2, "another-head", AGENT);
    let refused = |(ty, reply): (FrameType, Value)| {
        assert_eq!(ty, FrameType::Error, "{reply}");
        assert_eq!(reply["code"], "call_result_not_retained", "{reply}");
        assert_eq!(
            reply["message"],
            "this call key cannot replay a reply outside its original caller and tool"
        );
    };
    for key in ["done", "uncertain", "stopped", "error", "running"] {
        for channel in [CHANNEL + 1, CHANNEL + 2] {
            refused(
                rig.call(channel, CALENDAR, EDIT, json!({}), Some(key))
                    .await,
            );
        }
        let body = json!({"name": COMPUTER_USE, "arguments": {}, "call_key": key});
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            CHANNEL,
            1,
            7,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        let (writer, mut outgoing) = mpsc::channel(8);
        crate::handle_frame_for_test(frame, &writer, &rig.planes)
            .await
            .unwrap();
        let reply = outgoing.recv().await.unwrap();
        refused((
            reply.header.ty,
            serde_json::from_slice(&reply.body).unwrap(),
        ));
    }
    rig.assert_nothing_ran(5);
}
