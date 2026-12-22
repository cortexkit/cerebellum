//! Who hears about the answer to a card that a suspended program waits for.
//!
//! The scripted consent service panics on a call the test did not script, so
//! an unexpected `consent.detach` fails the exchange that sent it.

use super::*;
use cingulate_client::wire;
use cingulate_client::Reply;
use computer_grants::{ConsentRefusal, GrantAdmission, GrantNeed, SignedByFixtureTeam};
use journal::call_records::{Begin, CallRecords, InMemoryCallRecordStorage, ScopeIdentity};

const CARD: &str = "program-card";

fn detaches(consent: &tests::ScriptedConsent) -> usize {
    consent
        .methods()
        .iter()
        .filter(|method| *method == wire::CONSENT_DETACH)
        .count()
}

fn app() -> GrantNeed {
    GrantNeed::App {
        bundle_identity: "com.example.Test".into(),
        display_name: "Test".into(),
        code: Arc::new(SignedByFixtureTeam),
    }
}

fn plain_planes(consent: &tests::ScriptedConsent) -> Planes {
    attach_consent(isolated_test_planes(&Arc::new(HealthState::new())), consent)
}

/// A program's call for app or mouse control, up to the reply it is sent.
async fn program_asks(planes: &Planes, need: &GrantNeed, key: &str) -> Value {
    let facts = planes.routes.get(9, 3).unwrap();
    assert!(matches!(
        planes.calls.begin_scoped(
            "reserved:basal",
            key,
            "head-conversation",
            facts.scope.as_ref().map(ScopeIdentity::from_stamp),
            wall_clock_ms()
        ),
        Begin::Execute(_)
    ));
    let (tx, mut rx) = mpsc::channel(1);
    let operation = async {
        let context = consent_context(planes, &facts, &tx, 9, 3);
        let refusal = planes
            .management
            .computer_grants()
            .require(need, &context, &CancelHandle::pending())
            .await
            .unwrap_err();
        assert!(matches!(refusal, ConsentRefusal::Pending { .. }));
        send_tool_response(&tx, PROTOCOL_VERSION, 9, 3, 3, refusal.reply(None))
            .await
            .unwrap();
    };
    call_context::ROUTE_GUARD
        .scope(
            Arc::new(planes.health.enter_request()),
            codemode::CALL_DETAIL.scope(
                std::cell::RefCell::new(Some(json!({"action":"read_state"}))),
                tool_result::RESULT_BIND.scope(
                    Some(("computer_use".into(), facts.clone())),
                    codemode::CALL_RECORDS.scope(
                        planes.calls.clone(),
                        call_context::CALL_KEY.scope(key.into(), operation),
                    ),
                ),
            ),
        )
        .await;
    decode(rx.recv().await.unwrap())
}

/// The same request as an ordinary call of the head's own session.
async fn head_asks(planes: &Planes, need: &GrantNeed) -> Result<GrantAdmission, ConsentRefusal> {
    let facts = planes.routes.get(8, 3).unwrap();
    let (tx, _rx) = mpsc::channel(1);
    call_context::ROUTE_GUARD
        .scope(Arc::new(planes.health.enter_request()), async {
            let context = consent_context(planes, &facts, &tx, 8, 3);
            planes
                .management
                .computer_grants()
                .require(need, &context, &CancelHandle::pending())
                .await
        })
        .await
}

async fn withdraw(planes: &Planes, key: &str) -> Value {
    decode(
        exchange(
            planes,
            9,
            40,
            json!({"name":"tool.withdraw","arguments":{"call_key":key}}),
        )
        .await,
    )
}

/// An answer choosing a granting option that outlives the call.
fn lasting_allow(planes: &Planes) -> Value {
    let card = planes.consent.raised(CARD).unwrap();
    let choice = card
        .grant_ids
        .iter()
        .find(|id| *id != "allow_once")
        .unwrap_or_else(|| panic!("a lasting choice among {:?}", card.grant_ids));
    let mut record = answered(CARD, choice);
    record["answered_at_ms"] = json!(wall_clock_ms());
    record
}

fn only_entry(entries: &Value) -> &Value {
    let [entry] = entries["entries"].as_array().unwrap().as_slice() else {
        panic!("exactly one result: {entries}")
    };
    entry
}

#[tokio::test]
async fn an_app_or_mouse_answer_reaches_the_program_once_and_never_the_agent() {
    for need in [app(), GrantNeed::Takeover] {
        let consent = tests::ScriptedConsent::new();
        consent.raises(CARD);
        let planes = plain_planes(&consent);
        bind_held(&planes).await;
        assert_held(&program_asks(&planes, &need, "asked").await, "consent");
        assert_eq!(consent.methods(), [wire::CONSENT_REQUEST]);
        consent.feed(json!([lasting_allow(&planes)]));
        let first = late(&planes, 9).await;
        assert_eq!(only_entry(&first)["call_key"], "asked");
        assert_eq!(only_entry(&first)["detail"]["consent"], "approved");
        assert_eq!(late(&planes, 9).await, first, "the result is settled once");
        assert_eq!(detaches(&consent), 0);
        // The answer was applied: the same request needs no second card.
        head_asks(&planes, &need).await.unwrap();
        assert_eq!(consent.cards().len(), 1);
    }
}

/// The agent may still want what the program asked for, so the card stays open
/// and its later answer is announced and applied.
#[tokio::test]
async fn ending_a_program_hands_its_open_card_to_the_agent() {
    enum Asks {
        Website,
        Capture,
        Computer(GrantNeed),
    }
    for asks in [
        Asks::Website,
        Asks::Capture,
        Asks::Computer(app()),
        Asks::Computer(GrantNeed::Takeover),
    ] {
        let consent = tests::ScriptedConsent::new();
        consent.script.advertise_answer_uptime();
        consent.raises(CARD);
        let capture = login_capture::test_support::fixture();
        let planes = if matches!(asks, Asks::Capture) {
            attach_consent(tests::capture_planes(&capture), &consent)
        } else {
            plain_planes(&consent)
        };
        bind_held(&planes).await;
        let held = match &asks {
            Asks::Website => decode(exchange(&planes, 9, 3, grant_request(Some("asked"))).await),
            Asks::Capture => decode(exchange(&planes, 9, 3, capture_request("asked")).await),
            Asks::Computer(need) => program_asks(&planes, need, "asked").await,
        };
        assert_held(&held, "consent");
        assert_eq!(detaches(&consent), 0);

        // Nobody has answered when the program ends.
        consent.feed(json!([]));
        detached(&consent, CARD);
        assert_eq!(withdraw(&planes, "asked").await["answer"], "withdrawn");
        assert_eq!(consent.methods().last().unwrap(), wire::CONSENT_DETACH);
        assert!(!planes.calls.has_pending_consents());

        // The later answer is applied for the agent and changes no result.
        consent.feed(json!([match &asks {
            Asks::Website => answered_accepted(&planes, CARD, "allow_30m"),
            Asks::Capture => answered(CARD, "allow"),
            Asks::Computer(_) => lasting_allow(&planes),
        }]));
        let entries = late(&planes, 9).await;
        assert_eq!(only_entry(&entries)["detail"]["consent"], "withdrawn");
        assert_eq!(detaches(&consent), 1);
        assert!(planes.consent.raised(CARD).unwrap().applied);
        match &asks {
            Asks::Website => assert_eq!(
                planes
                    .management
                    .agent_grants()
                    .live_rows(None, planes.management.agent_grants().now_ms())
                    .unwrap()
                    .len(),
                1
            ),
            Asks::Capture => {
                assert!(planes.consent.has_single_use_approvals());
                assert_eq!(capture.launcher.launches.load(Ordering::SeqCst), 0);
            }
            Asks::Computer(need) => {
                head_asks(&planes, need).await.unwrap();
            }
        }
    }
}

#[tokio::test]
async fn a_failed_detach_is_sent_again_by_the_next_call() {
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD);
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    assert_held(
        &decode(exchange(&planes, 9, 3, grant_request(Some("asked"))).await),
        "consent",
    );
    consent.feed(json!([]));
    consent.script.then(wire::CONSENT_DETACH, Reply::Transport);
    assert_eq!(withdraw(&planes, "asked").await["answer"], "withdrawn");
    detached(&consent, CARD);
    consent.feed(json!([]));
    late(&planes, 9).await;
    assert_eq!(detaches(&consent), 2);
    consent.feed(json!([]));
    late(&planes, 9).await;
    assert_eq!(detaches(&consent), 2, "a confirmed detach is not repeated");
}

#[tokio::test]
async fn a_program_whose_hold_was_not_stored_is_refused_and_its_card_detached() {
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let consent = tests::ScriptedConsent::new();
    detach(&consent, CARD);
    let mut planes = plain_planes(&consent);
    planes.calls = Arc::new(CallRecords::open(
        Box::new(FailingStorage {
            inner: InMemoryCallRecordStorage::new(),
            fail: fail.clone(),
        }),
        wall_clock_ms(),
    ));
    bind_held(&planes).await;
    consent
        .script
        .on_next_open(move || fail.store(true, Ordering::SeqCst));
    let refused = decode(exchange(&planes, 9, 3, grant_request(Some("asked"))).await);
    assert!(refused.get("held").is_none(), "{refused}");
    assert_eq!(refused["errorCode"], "consent_unavailable", "{refused}");
    assert_eq!(
        consent.methods(),
        [wire::CONSENT_REQUEST, wire::CONSENT_DETACH]
    );
}

#[tokio::test]
async fn an_ordinary_call_joining_a_programs_card_keeps_its_own_wake() {
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD).unanswered(CARD);
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    assert_held(&program_asks(&planes, &app(), "asked").await, "consent");
    assert_eq!(detaches(&consent), 0);
    assert!(matches!(
        head_asks(&planes, &app()).await,
        Err(ConsentRefusal::Pending { .. })
    ));
    assert_eq!(detaches(&consent), 1);
    // The agent already hears about the answer, so the program's end adds
    // nothing.
    consent.feed(json!([]));
    assert_eq!(withdraw(&planes, "asked").await["answer"], "withdrawn");
    assert_eq!(detaches(&consent), 1);
    assert_eq!(consent.cards().len(), 1);
}

#[tokio::test]
async fn an_answer_taken_by_an_ordinary_call_still_settles_the_program() {
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD);
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    assert_held(&program_asks(&planes, &app(), "asked").await, "consent");
    let answer = lasting_allow(&planes);
    consent
        .script
        .then(wire::CONSENT_AWAIT, Reply::Result(answer.clone()));
    assert!(head_asks(&planes, &app()).await.unwrap().waited);
    consent.feed(json!([answer]));
    let entries = late(&planes, 9).await;
    assert_eq!(only_entry(&entries)["detail"]["consent"], "approved");
    assert_eq!(detaches(&consent), 0);
}

#[tokio::test]
async fn a_program_ending_beside_a_waiting_call_leaves_the_card_to_that_call() {
    let consent = tests::ScriptedConsent::new();
    let (called, waiting) = tokio::sync::oneshot::channel();
    let (answer, reply) = tokio::sync::oneshot::channel();
    consent
        .raises(CARD)
        .script
        .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    let ordinary = {
        let planes = planes.clone();
        tokio::spawn(async move { head_asks(&planes, &app()).await })
    };
    waiting.await.unwrap();
    assert_held(&program_asks(&planes, &app(), "asked").await, "consent");
    consent.feed(json!([]));
    assert_eq!(withdraw(&planes, "asked").await["answer"], "withdrawn");
    assert_eq!(
        detaches(&consent),
        0,
        "the waiting call takes the answer itself"
    );
    answer.send(lasting_allow(&planes)).unwrap();
    assert!(ordinary.await.unwrap().unwrap().waited);
    assert_eq!(detaches(&consent), 0);
}

#[tokio::test]
async fn a_card_two_programs_share_is_detached_when_the_last_one_ends() {
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD);
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    for key in ["first", "second"] {
        assert_held(&program_asks(&planes, &app(), key).await, "consent");
    }
    consent.feed(json!([]));
    assert_eq!(withdraw(&planes, "first").await["answer"], "withdrawn");
    assert_eq!(detaches(&consent), 0);
    consent.feed(json!([]));
    detached(&consent, CARD);
    assert_eq!(withdraw(&planes, "second").await["answer"], "withdrawn");
    assert_eq!(detaches(&consent), 1);
    assert_eq!(consent.cards().len(), 1);
}

/// `planes` as this module starts them again on the same stored state.
async fn restarted(mut planes: Planes, storage: &InMemoryCallRecordStorage) -> Planes {
    planes.calls = Arc::new(CallRecords::open(
        Box::new(storage.clone()),
        wall_clock_ms(),
    ));
    bind_held(&planes).await;
    planes
}

/// The capture card's approval is kept for the agent's next call whether the
/// person answers before or after this module is back.
#[tokio::test]
async fn a_restart_applies_a_parked_capture_answer_once_and_detaches_an_open_card() {
    for answered_first in [false, true] {
        let storage = InMemoryCallRecordStorage::new();
        let consent = tests::ScriptedConsent::new();
        consent.raises(CARD);
        let capture = login_capture::test_support::fixture();
        let planes = restarted(
            attach_consent(tests::capture_planes(&capture), &consent),
            &storage,
        )
        .await;
        assert_held(
            &decode(exchange(&planes, 9, 3, capture_request("asked")).await),
            "consent",
        );
        drop(planes);
        assert_eq!(detaches(&consent), 0);

        let planes = restarted(
            attach_consent(tests::capture_planes(&capture), &consent),
            &storage,
        )
        .await;
        let saved = planes.consent.raised(CARD).unwrap();
        assert!(saved.lifecycle.program_waits);
        assert!(!saved.lifecycle.user_browser_detached);
        if answered_first {
            consent
                .script
                .then(wire::CONSENT_DETACH, Reply::Result(answered(CARD, "allow")));
            consent.feed(json!([answered(CARD, "allow")]));
        } else {
            detached(&consent, CARD);
            consent.feed(json!([]));
        }
        let first = late(&planes, 9).await;
        assert_eq!(only_entry(&first)["kind"], "not_started");
        assert_eq!(only_entry(&first)["detail"]["consent"], "withdrawn");
        if !answered_first {
            consent.feed(json!([answered(CARD, "allow")]));
            assert_eq!(late(&planes, 9).await, first);
        }
        assert_eq!(detaches(&consent), 1);
        assert!(planes.consent.has_single_use_approvals());
        let card = planes.consent.raised(CARD).unwrap();
        assert!(card.applied && !card.lifecycle.program_waits);
        assert_eq!(capture.launcher.launches.load(Ordering::SeqCst), 0);
    }
}

/// What an app card would grant lives only in memory, so after a restart its
/// answer can do nothing. The card is taken back rather than announced.
#[tokio::test]
async fn an_app_card_left_open_by_a_restart_is_withdrawn_without_a_wake() {
    let storage = InMemoryCallRecordStorage::new();
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD);
    let planes = restarted(plain_planes(&consent), &storage).await;
    assert_held(&program_asks(&planes, &app(), "asked").await, "consent");
    drop(planes);
    let planes = restarted(plain_planes(&consent), &storage).await;
    consent
        .script
        .then(
            wire::CONSENT_GET,
            Reply::Result(json!({"elicitation_id":CARD,"state":"pending"})),
        )
        .then(
            wire::CONSENT_WITHDRAW,
            Reply::Result(json!({"elicitation_id":CARD,"state":"withdrawn"})),
        );
    consent.feed(json!([]));
    let entries = late(&planes, 9).await;
    assert_eq!(only_entry(&entries)["detail"]["consent"], "withdrawn");
    assert_eq!(detaches(&consent), 0);
    assert!(planes.consent.raised(CARD).is_none());
}
