//! Who hears about the answer to a card that a suspended program waits for.
//!
//! The scripted consent service panics on a call the test did not script, so
//! an unexpected `consent.detach` fails the exchange that sent it.

use super::*;
use cingulate_client::wire;
use cingulate_client::Reply;
use computer_grants::{ConsentRefusal, GrantAdmission, GrantNeed, SignedByFixtureTeam};
use journal::call_records::{Begin, CallRecords, InMemoryCallRecordStorage, ScopeIdentity};

#[cfg(takeover_timed_approval_reviewed)]
#[path = "held_program_mouse_tests.rs"]
mod mouse;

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
    consent.script.advertise_answer_uptime();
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
            .apps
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
            with_program_detail(
                planes,
                Some(json!({"action":"read_state"})),
                cerebellum_core::reply_notes::RESULT_BIND.scope(
                    Some(("computer_use".into(), facts.clone())),
                    codemode::with_card_records(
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
    head_asks_on(planes, 8, need).await
}

async fn head_asks_on(
    planes: &Planes,
    channel: u16,
    need: &GrantNeed,
) -> Result<GrantAdmission, ConsentRefusal> {
    let facts = planes.routes.get(channel, 3).unwrap();
    let (tx, _rx) = mpsc::channel(1);
    let asked = async {
        let context = consent_context(planes, &facts, &tx, channel, 3);
        planes
            .management
            .apps
            .computer_grants()
            .require(need, &context, &CancelHandle::pending())
            .await
    };
    call_context::ROUTE_GUARD
        .scope(
            Arc::new(planes.health.enter_request()),
            with_program_detail(
                planes,
                None,
                codemode::with_card_records(planes.calls.clone(), asked),
            ),
        )
        .await
}

/// A second route of the head, whose closing leaves the program's own head
/// route open.
const SECOND_HEAD: u16 = 7;

fn bind_second_head(planes: &Planes) {
    let facts = planes.routes.get(8, 3).unwrap();
    planes.routes.insert(SECOND_HEAD, 3, facts);
}

fn count(consent: &tests::ScriptedConsent, method: &str) -> usize {
    consent.methods().iter().filter(|m| *m == method).count()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(HANG_GUARD, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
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
    answered_accepted(planes, CARD, choice)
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

#[tokio::test]
async fn person_stop_closes_the_held_app_card_without_granting_app_access() {
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD);
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    assert_held(&program_asks(&planes, &app(), "asked").await, "consent");
    let yes = lasting_allow(&planes);
    consent.script.then(
        wire::CONSENT_WITHDRAW,
        Reply::Result(json!({"elicitation_id":CARD,"state":"withdrawn"})),
    );
    let reply = decode(
        exchange(
            &planes,
            9,
            40,
            json!({"name":"tool.withdraw","arguments":{
                "call_key":"asked","reason":"person_stopped"
            }}),
        )
        .await,
    );
    assert_eq!(reply, json!({"answer":"withdrawn"}));
    assert!(planes.consent.raised(CARD).is_none());

    consent.raises("new-app-card");
    assert_held(&program_asks(&planes, &app(), "new-call").await, "consent");
    consent.feed(json!([yes]));
    assert_eq!(
        only_entry(&late_key(&planes, 9, "asked").await)["detail"]["consent"],
        "withdrawn"
    );
    assert_eq!(consent.cards().len(), 2);
    assert_eq!(count(&consent, wire::CONSENT_WITHDRAW), 1);
    assert_eq!(detaches(&consent), 0);
    let grants = planes.management.agent_grants();
    assert!(grants.live_rows(None, grants.now_ms()).unwrap().is_empty());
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
        let capture = cerebellum_browser::for_tests::capture_fixture::fixture();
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
        let capture = cerebellum_browser::for_tests::capture_fixture::fixture();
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

/// What a suspended program is told, whatever kind of card it waits for.
const HELD_REMEDY: &str =
    "Wait for the person's answer. If the request was stopped, re-read before acting.";

#[tokio::test]
async fn every_held_card_gives_the_program_the_same_next_step() {
    for need in [app(), GrantNeed::Takeover] {
        let consent = tests::ScriptedConsent::new();
        consent.raises(CARD);
        let planes = plain_planes(&consent);
        bind_held(&planes).await;
        let held = program_asks(&planes, &need, "asked").await;
        assert_held(&held, "consent");
        assert_eq!(held["structuredContent"]["remedy"], HELD_REMEDY, "{held}");
    }
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD);
    let capture = cerebellum_browser::for_tests::capture_fixture::fixture();
    let planes = attach_consent(tests::capture_planes(&capture), &consent);
    bind_held(&planes).await;
    let held = decode(exchange(&planes, 9, 3, capture_request("asked")).await);
    assert_held(&held, "consent");
    assert_eq!(held["structuredContent"]["remedy"], HELD_REMEDY, "{held}");
    assert!(
        !held["content"].to_string().contains("woken"),
        "the rendered text agrees: {held}"
    );
}

/// A call waiting in place on a program's card ends because its route closed
/// or this module drains. The card and what it is about stay for the program.
#[tokio::test]
async fn a_leaving_call_does_not_take_the_programs_app_or_mouse_card() {
    for need in [app(), GrantNeed::Takeover] {
        for drains in [false, true] {
            let consent = tests::ScriptedConsent::new();
            consent
                .raises(CARD)
                .script
                .then(wire::CONSENT_AWAIT, Reply::Hang);
            let planes = plain_planes(&consent);
            bind_held(&planes).await;
            bind_second_head(&planes);
            assert_held(&program_asks(&planes, &need, "asked").await, "consent");
            let waiting = {
                let (planes, need) = (planes.clone(), need.clone());
                tokio::spawn(async move { head_asks_on(&planes, SECOND_HEAD, &need).await })
            };
            until("the call waits", || {
                count(&consent, wire::CONSENT_AWAIT) == 1
            })
            .await;
            if drains {
                planes.drain_signal.send_replace(true);
            } else {
                planes.routes.remove(SECOND_HEAD, 3);
            }
            assert!(waiting.await.unwrap().is_err());
            assert_eq!(count(&consent, wire::CONSENT_WITHDRAW), 0);
            assert_eq!(detaches(&consent), 0);
            assert!(planes.consent.raised(CARD).unwrap().lifecycle.program_waits);
            // A draining module answers no poll. Lift the drain to see that
            // nothing the program needs was given up.
            planes.drain_signal.send_replace(false);

            consent.feed(json!([lasting_allow(&planes)]));
            let entries = late(&planes, 9).await;
            assert_eq!(only_entry(&entries)["detail"]["consent"], "approved");
            head_asks(&planes, &need).await.unwrap();
            assert_eq!(consent.cards().len(), 1, "the answer was applied");
        }
    }
}

#[tokio::test]
async fn after_a_call_left_the_card_the_programs_end_still_detaches_it() {
    let consent = tests::ScriptedConsent::new();
    consent
        .raises(CARD)
        .script
        .then(wire::CONSENT_AWAIT, Reply::Hang);
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    bind_second_head(&planes);
    assert_held(&program_asks(&planes, &app(), "asked").await, "consent");
    let waiting = {
        let planes = planes.clone();
        tokio::spawn(async move { head_asks_on(&planes, SECOND_HEAD, &app()).await })
    };
    until("the call waits", || {
        count(&consent, wire::CONSENT_AWAIT) == 1
    })
    .await;
    planes.routes.remove(SECOND_HEAD, 3);
    assert!(waiting.await.unwrap().is_err());
    consent.feed(json!([]));
    detached(&consent, CARD);
    assert_eq!(withdraw(&planes, "asked").await["answer"], "withdrawn");
    assert_eq!(detaches(&consent), 1);
    assert_eq!(count(&consent, wire::CONSENT_WITHDRAW), 0);
}

/// The agent's own browser: the program's navigation runs once after another
/// call that waited for the same site ended with its route.
#[tokio::test]
async fn a_leaving_call_does_not_take_the_programs_own_browser_card() {
    let (planes, consent, page, _) = held_browser_tests::fixture().await;
    bind_second_head(&planes);
    held_browser_tests::start_navigation(&planes).await;
    let id = "browser-card";
    consent.feed(json!([]));
    consent.script.then(wire::CONSENT_AWAIT, Reply::Hang);
    let mut navigate = held_browser_tests::navigate_request();
    navigate["call_key"] = json!("head-navigation");
    let (writer, _replies) = mpsc::channel(16);
    handle_frame_for_test(request(SECOND_HEAD, 12, navigate), &writer, &planes)
        .await
        .unwrap();
    until("the call waits", || {
        count(&consent, wire::CONSENT_AWAIT) == 1
    })
    .await;
    planes.routes.remove(SECOND_HEAD, 3);
    until("the call leaves the card", || !planes.consent.waited_on(id)).await;
    consent.feed(json!([answered_accepted(&planes, id, "allow_30m")]));
    let entries = late_key(&planes, 9, "held-navigation").await;
    assert_eq!(only_entry(&entries)["kind"], "result", "{entries}");
    assert_eq!(page.navigations.load(Ordering::SeqCst), 1);
    assert_eq!(count(&consent, wire::CONSENT_WITHDRAW), 0);
    assert_eq!(consent.cards().len(), 1);
}

#[tokio::test]
async fn a_leaving_call_does_not_take_the_programs_capture_card() {
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD);
    let capture = cerebellum_browser::for_tests::capture_fixture::fixture_with(|env| {
        env.poll_interval = Duration::from_millis(20);
        env.handoff_duration = Duration::from_secs(60);
    });
    let planes = attach_consent(tests::capture_planes(&capture), &consent);
    bind_held(&planes).await;
    bind_second_head(&planes);
    assert_held(
        &decode(exchange(&planes, 9, 3, capture_request("asked")).await),
        "consent",
    );
    consent.feed(json!([]));
    consent.script.then(wire::CONSENT_AWAIT, Reply::Hang);
    let (writer, _replies) = mpsc::channel(16);
    handle_frame_for_test(
        request(SECOND_HEAD, 12, capture_request("head-capture")),
        &writer,
        &planes,
    )
    .await
    .unwrap();
    until("the call waits", || {
        count(&consent, wire::CONSENT_AWAIT) == 1
    })
    .await;
    planes.routes.remove(SECOND_HEAD, 3);
    until("the call leaves the card", || {
        !planes.consent.waited_on(CARD)
    })
    .await;
    consent.feed(json!([answered(CARD, "allow")]));
    let entries = late_key(&planes, 9, "asked").await;
    assert_eq!(
        only_entry(&entries)["result"]["structuredContent"]["outcome"],
        "captured",
        "{entries}"
    );
    assert_eq!(capture.launcher.launches.load(Ordering::SeqCst), 1);
    assert_eq!(count(&consent, wire::CONSENT_WITHDRAW), 0);
}

/// Losing the consent service ends only the call that lost it.
#[tokio::test]
async fn a_call_that_loses_the_service_leaves_the_question_to_the_program() {
    let consent = tests::ScriptedConsent::new();
    consent
        .raises(CARD)
        .script
        .then(wire::CONSENT_AWAIT, Reply::Transport);
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    assert_held(&program_asks(&planes, &app(), "asked").await, "consent");
    assert!(matches!(
        head_asks(&planes, &app()).await,
        Err(ConsentRefusal::Unavailable {
            reason: "undeliverable",
            ..
        })
    ));
    consent.feed(json!([lasting_allow(&planes)]));
    let entries = late(&planes, 9).await;
    assert_eq!(only_entry(&entries)["detail"]["consent"], "approved");
    head_asks(&planes, &app()).await.unwrap();
    assert_eq!(consent.cards().len(), 1, "the answer was applied");
}

/// A consent service that can't detach leaves only withdrawal. The program
/// hears at once: the poll finds its result without asking the service.
#[tokio::test]
async fn a_card_that_must_be_withdrawn_settles_the_program_at_once() {
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD);
    let pending = || Reply::Result(json!({"elicitation_id":CARD,"state":"pending"}));
    consent
        .script
        .then(wire::CONSENT_AWAIT, pending())
        .then(wire::CONSENT_DETACH, pending())
        .then(
            wire::CONSENT_WITHDRAW,
            Reply::Result(json!({"elicitation_id":CARD,"state":"withdrawn"})),
        );
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    assert_held(&program_asks(&planes, &app(), "asked").await, "consent");
    assert!(head_asks(&planes, &app()).await.is_err());
    assert!(!planes.calls.has_pending_consents());
    // The ordinary call had no program context. Its withdrawal still leaves
    // the program's completed record for the program's own next read.
    let entries = late(&planes, 9).await;
    assert_eq!(only_entry(&entries)["kind"], "not_started");
    assert_eq!(only_entry(&entries)["detail"]["consent"], "withdrawn");
}

#[tokio::test]
async fn a_card_that_ends_unanswered_beside_a_waiting_call_settles_the_program_at_once() {
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD).script.then(
        wire::CONSENT_AWAIT,
        Reply::Result(json!({"elicitation_id":CARD,"state":"expired"})),
    );
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    assert_held(&program_asks(&planes, &app(), "asked").await, "consent");
    assert!(head_asks(&planes, &app()).await.is_err());
    let entries = late(&planes, 9).await;
    assert_eq!(only_entry(&entries)["detail"]["consent"], "expired");
}

/// A question closed in memory can no longer grant anything, so the next poll
/// takes its card back and must tell the program in the same pass.
#[tokio::test]
async fn a_card_the_drain_withdraws_settles_the_program_in_that_pass() {
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD);
    let planes = plain_planes(&consent);
    bind_held(&planes).await;
    assert_held(&program_asks(&planes, &app(), "asked").await, "consent");
    assert!(planes.management.withdraw_consent_question(CARD).await);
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
}

/// A leaving call can withdraw the card while a program that just joined it
/// is still storing its hold. Neither saw the other, yet the program must not
/// wait for a card that is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_withdrawn_while_the_hold_is_stored_settles_the_program() {
    let gate = Arc::new(CustodyGate {
        block: std::sync::atomic::AtomicBool::new(true),
        entered: tokio::sync::Notify::new(),
        released: std::sync::Mutex::new(false),
        wake: std::sync::Condvar::new(),
    });
    let release = ReleaseCustody(gate.clone());
    let consent = tests::ScriptedConsent::new();
    consent.raises(CARD);
    let mut planes = plain_planes(&consent);
    planes.calls = Arc::new(CallRecords::open(
        Box::new(GatedStorage {
            inner: InMemoryCallRecordStorage::new(),
            gate: gate.clone(),
        }),
        wall_clock_ms(),
    ));
    bind_held(&planes).await;
    let asking = {
        let planes = planes.clone();
        tokio::spawn(async move { program_asks(&planes, &app(), "asked").await })
    };
    tokio::time::timeout(HANG_GUARD, gate.entered.notified())
        .await
        .expect("the hold is being stored");
    planes.consent.forget(&[CARD.to_string()]);
    drop(release);
    assert_held(&asking.await.unwrap(), "consent");
    let entries = late(&planes, 9).await;
    assert_eq!(only_entry(&entries)["detail"]["consent"], "withdrawn");
}
