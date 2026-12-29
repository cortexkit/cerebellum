use super::*;
use crate::computer_grants::linux_accessibility::{Attempt, TestSwitch, TEST_SWITCH};
use std::sync::atomic::AtomicUsize;

const WARNING: &str =
    "This also switches on your desktop's accessibility support. Without it, Fonsos can't see your apps.";

fn switch(state: Option<bool>, accepts_write: bool) -> Arc<TestSwitch> {
    Arc::new(TestSwitch {
        state: Mutex::new(state),
        writes: AtomicUsize::new(0),
        accepts_write,
    })
}

fn app(identity: &str) -> GrantNeed {
    GrantNeed::App {
        bundle_identity: identity.into(),
        display_name: "Fixture App".into(),
        code: Arc::new(SignedByFixtureTeam),
    }
}

fn answer(choice: &str) -> ScriptedAnswer {
    ScriptedAnswer::Answered(json!({"decision": choice}))
}

fn facts(card: &Frame) -> Vec<Value> {
    serde_json::from_slice::<Value>(&card.body).unwrap()["params"]["facts"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn only_the_shown_warning_and_a_live_yes_switch_on_accessibility() {
    for (before, choice, count) in [
        (Some(false), Some(ALLOW_30M), 1),
        (Some(false), Some(COMPUTER_30M), 1),
        (Some(false), Some(DENY), 0),
        (Some(false), None, 0),
        (Some(true), Some(ALLOW_30M), 0),
        (None, Some(ALLOW_30M), 0),
    ] {
        let service = CardService::new();
        let carrier = TestCarrier::new(&service);
        let grants = Arc::new(ComputerGrants::in_memory());
        let consent = context(carrier.clone());
        let fixture = switch(before, true);
        let need = app(crate::computer_grants::terminal_apps::FIXTURE);
        let cancel = CancelHandle::pending();
        let (result, ()) = tokio::join!(
            TEST_SWITCH.scope(fixture.clone(), grants.require(&need, &consent, &cancel)),
            async {
                let card = service.card(1, 1).await;
                let facts = facts(&card);
                let warning = facts.iter().position(|fact| fact["value"] == WARNING);
                assert_eq!(warning.is_some(), before == Some(false));
                if let Some(position) = warning {
                    assert_eq!(facts[position]["label"], "Accessibility");
                    assert_eq!(facts[position - 1]["label"], "Commands");
                }
                // A card sent without the sentence never acquires it, even
                // if the desktop goes off before the person answers.
                if before != Some(false) {
                    *fixture.state.lock().unwrap() = Some(false);
                }
                assert!(service.answer(
                    card.header.corr,
                    choice.map_or(ScriptedAnswer::NoAnswer, answer)
                ));
            },
        );
        assert_eq!(
            result.is_ok(),
            matches!(choice, Some(ALLOW_30M | COMPUTER_30M))
        );
        assert_eq!(fixture.writes.load(Ordering::Relaxed), count);
    }
}

#[tokio::test]
async fn a_failed_switch_keeps_the_grant_and_explains_what_to_do() {
    let service = CardService::new();
    let carrier = TestCarrier::new(&service);
    let grants = Arc::new(ComputerGrants::in_memory());
    let consent = context(carrier);
    let fixture = switch(Some(false), false);
    let need = app("dpkg:editor");
    let cancel = CancelHandle::pending();
    let (result, ()) = tokio::join!(
        TEST_SWITCH.scope(fixture, grants.require(&need, &consent, &cancel)),
        async {
            let card = service.card(1, 1).await;
            assert!(service.answer(card.header.corr, answer(ALLOW_30M)));
        },
    );
    let admission = result.unwrap();
    assert_eq!(admission.accessibility, Some(Attempt::Off));
    assert!(grants.holds(&consent.caller, &need));
    let mut reply = json!({"outcome": "completed"});
    crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
    assert!(reply["remedy"].as_str().unwrap().contains("gsettings set"));
}

#[tokio::test]
async fn a_withdrawn_question_and_an_automation_never_switch_on() {
    let service = CardService::new();
    let carrier = TestCarrier::new(&service);
    let grants = Arc::new(ComputerGrants::in_memory());
    let mut consent = context(carrier.clone());
    let fixture = switch(Some(false), true);
    let need = app("dpkg:editor");
    let cancel = CancelHandle::pending();

    consent.unattended = true;
    let refused = TEST_SWITCH
        .scope(fixture.clone(), grants.require(&need, &consent, &cancel))
        .await;
    assert!(matches!(
        refused,
        Err(ConsentRefusal::MissingFlowGrant { .. })
    ));
    assert!(service.calls().is_empty());
    consent.unattended = false;

    let (result, ()) = tokio::join!(
        TEST_SWITCH.scope(fixture.clone(), grants.require(&need, &consent, &cancel)),
        async {
            let card = service.card(1, 1).await;
            let id = format!("el_test_{}", card.header.corr);
            assert!(facts(&card).iter().any(|fact| fact["value"] == WARNING));
            let desk = carrier.desk();
            let live = carrier.live().unwrap();
            desk.session(&live)
                .await
                .unwrap()
                .withdraw(&id)
                .await
                .unwrap();
        },
    );
    assert!(result.is_err());
    assert_eq!(fixture.writes.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_warned_card_can_switch_on_after_restart_and_the_answer_is_not_replayed() {
    let service = CardService::new();
    let fixture = switch(Some(false), true);
    let card = {
        let carrier = TestCarrier::new(&service);
        let grants = Arc::new(ComputerGrants::in_memory());
        let consent = context(carrier).with_park_limit(Duration::from_millis(20));
        let need = GrantNeed::Takeover;
        let cancel = CancelHandle::pending();
        let (result, card) = tokio::join!(
            TEST_SWITCH.scope(fixture.clone(), grants.require(&need, &consent, &cancel)),
            service.card(1, 1),
        );
        assert!(matches!(result, Err(ConsentRefusal::Pending { .. })));
        assert!(facts(&card).iter().any(|fact| fact["value"] == WARNING));
        card
    };

    let bytes = fs::read(service.root.join("direct.json")).unwrap();
    assert_v010_reads_warned_card(&bytes);

    let carrier = TestCarrier::new(&service);
    let desk = carrier.desk();
    let live = carrier.live().unwrap();
    let id = format!("el_test_{}", card.header.corr);
    assert!(
        desk.raised(&id)
            .unwrap()
            .lifecycle
            .enables_linux_accessibility
    );
    let drain = crate::consent_drain::ConsentDrain::default();
    drain.register(CardKind::Takeover, Arc::new(ComputerGrants::in_memory()));
    TEST_SWITCH
        .scope(fixture.clone(), async {
            // The restored card must not be withdrawn while the person still has
            // it in front of them, even though no in-memory question remains.
            drain.run(&desk, &live).await.unwrap();
            assert!(desk.raised(&id).is_some());
            assert!(service.answer(card.header.corr, answer(COMPUTER_30M)));
            drain.run(&desk, &live).await.unwrap();
            assert_eq!(fixture.writes.load(Ordering::Relaxed), 1);
            *fixture.state.lock().unwrap() = Some(false);
            drain.run(&desk, &live).await.unwrap();
            assert_eq!(fixture.writes.load(Ordering::Relaxed), 1);
        })
        .await;
}

fn assert_v010_reads_warned_card(bytes: &[u8]) {
    // v0.1.0 reads versions 1 through 4 with a Serde RegistryFile and ordinary
    // structs for RaisedCard and CardLifecycle. Like that reader, keep the
    // required card fields, decode the lifecycle, and ignore unknown members.
    #[derive(serde::Deserialize)]
    struct RegistryFile {
        version: u64,
        cards: Vec<RaisedCard>,
    }
    #[derive(serde::Deserialize)]
    struct RaisedCard {
        elicitation_id: String,
        session: crate::cingulate_client::live_call::SessionKey,
        kind: CardKind,
        subject: String,
        grant_ids: Vec<String>,
        decline_id: String,
        next_steps: std::collections::BTreeMap<String, String>,
        applied: bool,
        #[serde(default)]
        lifecycle: CardLifecycle,
    }
    #[derive(Default, serde::Deserialize)]
    struct CardLifecycle {
        agent_id: Option<String>,
        answered: bool,
        answer_choice: Option<String>,
        approval: Option<String>,
        approval_taken: bool,
        dispatch_started: bool,
        reported: bool,
        report_attempted: bool,
        report_undeliverable: bool,
        settled_at_ms: Option<u64>,
        answer_lost: bool,
        ended: bool,
        acked: bool,
        deferred_use: bool,
        raised_at_ms: Option<u64>,
    }
    let registry: RegistryFile = serde_json::from_slice(bytes).unwrap();
    assert_eq!(registry.version, 2);
    let [card] = registry.cards.as_slice() else {
        panic!("expected one saved card")
    };
    assert_eq!(card.kind, CardKind::Takeover);
    assert_eq!(card.elicitation_id, "el_test_1");
    assert!(!card.subject.is_empty());
    let _session = &card.session;
    assert!(card.grant_ids.contains(&COMPUTER_30M.to_owned()));
    assert_eq!(card.decline_id, DENY);
    assert!(card.next_steps.is_empty());
    assert!(!card.applied);
    let status = &card.lifecycle;
    assert_eq!(status.agent_id.as_deref(), Some("test-project"));
    assert!(status.raised_at_ms.is_some());
    assert!(
        status.answer_choice.is_none()
            && status.approval.is_none()
            && status.settled_at_ms.is_none()
    );
    assert!(![
        status.answered,
        status.approval_taken,
        status.dispatch_started,
        status.reported,
        status.report_attempted,
        status.report_undeliverable,
        status.answer_lost,
        status.ended,
        status.acked,
        status.deferred_use
    ]
    .into_iter()
    .any(|set| set));
}
