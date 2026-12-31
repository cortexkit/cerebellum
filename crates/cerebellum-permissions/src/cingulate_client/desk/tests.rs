//! Lifecycle checks against the scripted peer, using its generic wire vectors.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use super::super::card::fixtures::FixtureCard;
use super::super::double::{
    vector, vector_reply, vector_result, Reply, ScriptedCingulate, DETACH_PENDING, DETACH_SETTLED,
    DETACH_WRONG_OWNER, VECTORS,
};
use super::super::features::CingulateFeatures;
use super::test_support::{
    answered, created, detached, legacy_card_kinds, live_call, live_call_for_stamp,
    no_expiry_features, pending, raise_fixture, stamp, MemoryStore, Scratch,
};
use super::{
    pending_reply, wire, Apply, ApplyFailed, CallError, CardKind, ConsentDesk, DrainReport, Ending,
    ExecutionReport, InCall, LetGo, LiveCall, NoCard, RaisedCard, Record, RegistryStore,
    CINGULATE_RAISED_FORMAT,
};

const HOLD_DEADLINE: Duration = Duration::from_secs(120);

/// The card Cingulate served its vectors for (an app card offering
/// `allow_once` and `deny`), as a request of `kind`. This skips the
/// per-family payload checks on purpose: one vendored app-shaped body stands
/// in for every kind here, and the vendored vectors carry ids no cerebellum
/// producer emits.
fn vector_card(kind: CardKind) -> FixtureCard {
    let body = json!({"params": vector("cerebellum-ref-request.json")["params"]});
    FixtureCard::from_wire_vector(
        kind,
        &body,
        Duration::from_secs(60),
        Some("tool-call-42"),
        None,
    )
    .unwrap()
}

/// The raise sends the vector's own request bytes, with the call key as
/// `requester_ref`, and the desk remembers the card under the returned id.
#[tokio::test]
async fn a_raised_card_is_the_vector_request_and_is_remembered() {
    let cingulate = ScriptedCingulate::new();
    cingulate.then(wire::CONSENT_REQUEST, created());
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(
        &mut session,
        vector_card(CardKind::AppControl),
        "com.apple.TextEdit",
    )
    .await
    .unwrap();
    assert_eq!(id, "el_1");
    let (method, params) = cingulate.calls().remove(0);
    assert_eq!(
        String::from_utf8(wire::envelope(&method, params)).unwrap(),
        String::from_utf8(
            std::fs::read(std::path::Path::new(VECTORS).join("cerebellum-ref-request.json"))
                .unwrap()
        )
        .unwrap()
    );
    let card = desk.raised("el_1").unwrap();
    assert_eq!(card.session, *live.session());
    assert_eq!(card.grant_ids, vec!["allow_once".to_string()]);
}

#[tokio::test]
async fn an_app_card_join_replaces_the_registry_entry_across_sessions() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_GET, Reply::Result(answered()))
        .then(wire::CONSENT_REQUEST, created());
    let desk = ConsentDesk::new(Arc::new(cingulate));
    let (first, _) = live_call("sc_head_first");
    let (second, _) = live_call("sc_head_second");
    let mut origin = desk.session(&first).await.unwrap();
    let mut joiner = desk.session(&second).await.unwrap();

    let id = raise_fixture(
        &mut origin,
        vector_card(CardKind::AppControl),
        "com.apple.TextEdit",
    )
    .await
    .unwrap();
    origin.get(&id).await.unwrap();
    let original = desk.raised(&id).unwrap();
    assert_eq!(original.session, *first.session());
    assert!(original.lifecycle.answered);

    let joined = raise_fixture(
        &mut joiner,
        vector_card(CardKind::AppControl),
        "com.apple.TextEdit",
    )
    .await
    .unwrap();
    assert_eq!(joined, id);
    let replaced = desk.raised(&joined).unwrap();
    assert_eq!(replaced.session, *second.session());
    assert!(!replaced.lifecycle.answered);
}

/// The person sees the card of the first call, whatever a later call would have said
/// about the desktop's accessibility support.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_joined_app_card_offers_what_the_first_one_said() {
    for offered in [false, true] {
        let cingulate = ScriptedCingulate::new();
        cingulate
            .then(wire::CONSENT_REQUEST, created())
            .then(wire::CONSENT_REQUEST, created());
        let desk = ConsentDesk::new(Arc::new(cingulate));
        for (session, says) in [("sc_head_first", offered), ("sc_head_second", !offered)] {
            let mut body = json!({"params": vector("cerebellum-ref-request.json")["params"]});
            if says {
                body["params"]["facts"] = json!([{"label": "Accessibility", "value": "This also switches on your desktop's accessibility support. Without it, Fonsos can't see your apps."}]);
            }
            let card = FixtureCard::from_wire_vector(
                CardKind::AppControl,
                &body,
                Duration::from_secs(60),
                None,
                None,
            )
            .unwrap();
            let (live, _) = live_call(session);
            let mut session = desk.session(&live).await.unwrap();
            let id = raise_fixture(&mut session, card, "com.apple.TextEdit")
                .await
                .unwrap();
            let raised = desk.raised(&id).unwrap();
            assert_eq!(raised.session, *live.session());
            assert_eq!(raised.lifecycle.enables_linux_accessibility, offered);
        }
    }
}

/// An answer that lands while the call holds the card is answered in the
/// call, after one await capped at Cingulate's `consent.await` limit of two
/// minutes (`wire::AWAIT_CAP_MS`). The park does not mark it applied: the
/// flow that acts on it does, once, after storing the effect.
#[tokio::test]
async fn an_answer_inside_the_park_is_answered_in_the_call() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Result(answered()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
        .await
        .unwrap();
    let ending = session
        .park(&id, Duration::from_secs(600), std::future::pending())
        .await;
    assert_eq!(
        ending,
        InCall::Settled(Ending::Granted {
            choice_id: "allow_once".into()
        })
    );
    assert_eq!(cingulate.calls()[1].1, wire::await_params("el_1", 120_000));
    assert_eq!(
        cingulate.methods(),
        vec![wire::CONSENT_REQUEST, wire::CONSENT_AWAIT],
        "an answered card is not detached"
    );
    assert!(
        !desk.raised("el_1").unwrap().applied,
        "the park marked the answer applied before any flow acted on it"
    );
    assert_eq!(desk.mark_applied("el_1"), Ok(true));
    assert_eq!(
        desk.mark_applied("el_1"),
        Ok(false),
        "a second caller was told it marked the answer"
    );
}

/// The call stops waiting on the card unanswered: the card is detached at
/// that moment and the call reports it pending, telling the agent it will be
/// woken by Cingulate's notice when the card settles.
#[tokio::test]
async fn an_unanswered_park_detaches_and_is_pending_with_a_wake() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Result(pending()))
        .then(wire::CONSENT_DETACH, Reply::Result(detached()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
        .await
        .unwrap();
    let ending = session
        .park(&id, Duration::from_secs(120), std::future::pending())
        .await;
    assert_eq!(
        ending,
        InCall::Pending {
            ask_id: "el_1".into(),
        }
    );
    assert_eq!(cingulate.calls()[2].1, json!({"elicitation_id": "el_1"}));
    let reply = pending_reply("el_1");
    assert_eq!(reply["outcome"], "consent_pending");
    assert_eq!(reply["ask_id"], "el_1");
    assert!(reply["remedy"].as_str().unwrap().contains("woken"));
}

/// A card that settled before the detach landed is answered in the call:
/// Cingulate will never notify the agent about it. The settlement is left
/// unmarked for the flow that acts on it.
#[tokio::test]
async fn a_card_settled_at_detach_is_answered_in_the_call() {
    let cingulate = ScriptedCingulate::new();
    // Cingulate's settled-detach vector answers `el_2`.
    let mut waiting = pending();
    waiting["elicitation_id"] = json!("el_2");
    cingulate
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id": "el_2"})),
        )
        .then(wire::CONSENT_AWAIT, Reply::Result(waiting))
        .then(wire::CONSENT_DETACH, vector_reply(DETACH_SETTLED));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
        .await
        .unwrap();
    let ending = session
        .park(&id, Duration::from_secs(120), std::future::pending())
        .await;
    assert_eq!(
        ending,
        InCall::Settled(Ending::Granted {
            choice_id: "allow_once".into()
        })
    );
    assert!(
        !desk.raised("el_2").unwrap().applied,
        "the park marked the answer applied before any flow acted on it"
    );
}

/// A card that could not be detached (the consent module refuses
/// `consent.detach` as an unknown method) would stay open with no notice to
/// come for it. It is withdrawn, and the call ends `DeliveryFailed` rather
/// than reporting a pending card nobody would ever hear about.
#[tokio::test]
async fn an_undetached_card_is_withdrawn_and_undeliverable() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Result(pending()))
        .then(wire::CONSENT_DETACH, Reply::Refused("unknown_method"))
        .then(wire::CONSENT_WITHDRAW, Reply::Result(withdrawn()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
        .await
        .unwrap();
    let ending = session
        .park(&id, Duration::from_secs(120), std::future::pending())
        .await;
    assert_eq!(ending, InCall::Settled(Ending::DeliveryFailed));
    assert_eq!(
        cingulate.methods(),
        vec![
            wire::CONSENT_REQUEST,
            wire::CONSENT_AWAIT,
            wire::CONSENT_DETACH,
            wire::CONSENT_WITHDRAW
        ]
    );
    assert_eq!(desk.raised("el_1"), None);
}

/// A detach refusal other than `unknown_method` ends the call with its typed
/// `Ending`, here `DeliveryFailed` for `consent_unavailable`.
#[tokio::test]
async fn another_detach_refusal_is_a_typed_ending() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Result(pending()))
        .then(wire::CONSENT_DETACH, Reply::Refused("consent_unavailable"));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
        .await
        .unwrap();
    let ending = session
        .park(&id, Duration::from_secs(120), std::future::pending())
        .await;
    assert_eq!(ending, InCall::Settled(Ending::DeliveryFailed));
}

/// A withdrawn card's record, as `consent.withdraw` reads it back.
fn withdrawn() -> Value {
    let mut record = pending();
    record["state"] = json!("withdrawn");
    record
}

/// The same card past its deadline.
fn expired() -> Value {
    let mut record = pending();
    record["state"] = json!("expired");
    record
}

/// A cancel that lands after the await is in flight, as a caller's would,
/// asking for `let_go`.
async fn cancel_after_a_moment(let_go: LetGo) -> LetGo {
    tokio::time::sleep(Duration::from_millis(20)).await;
    let_go
}

/// Cancelling the call when nobody is left to want the answer withdraws its
/// card, and the desk forgets it.
#[tokio::test]
async fn a_cancelled_call_withdraws_its_card() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Hang)
        .then(wire::CONSENT_WITHDRAW, Reply::Result(withdrawn()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
        .await
        .unwrap();
    let ending = session
        .park(
            &id,
            Duration::from_secs(120),
            cancel_after_a_moment(LetGo::Withdraw),
        )
        .await;
    assert_eq!(ending, InCall::Cancelled);
    assert_eq!(cingulate.methods()[2], wire::CONSENT_WITHDRAW);
    assert_eq!(desk.raised("el_1"), None);
}

/// Cancelling the call while its conversation is still bound detaches the
/// card instead: it stays answerable and remembered, and its answer reaches
/// the agent as a late answer.
#[tokio::test]
async fn a_cancelled_call_of_a_bound_conversation_detaches_its_card() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Hang)
        .then(wire::CONSENT_DETACH, vector_reply(DETACH_PENDING));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
        .await
        .unwrap();
    let ending = session
        .park(
            &id,
            Duration::from_secs(120),
            cancel_after_a_moment(LetGo::Detach),
        )
        .await;
    assert_eq!(ending, InCall::Cancelled);
    assert_eq!(
        cingulate.methods(),
        vec![
            wire::CONSENT_REQUEST,
            wire::CONSENT_AWAIT,
            wire::CONSENT_DETACH
        ],
        "a cancel of a bound conversation withdrew the card"
    );
    assert!(desk.raised("el_1").is_some_and(|card| !card.applied));
}

#[tokio::test(start_paused = true)]
async fn person_stop_closes_a_parked_app_card_with_or_without_the_wire_reason() {
    for feature in [true, false] {
        let kind = CardKind::AppControl;
        let cingulate = ScriptedCingulate::new();
        cingulate.report_features(Some(CingulateFeatures {
            card_picks: true,
            withdraw_person_stopped: feature,
            ..Default::default()
        }));
        cingulate
            .then(wire::CONSENT_REQUEST, created())
            .then(wire::CONSENT_AWAIT, Reply::Hang)
            .then(wire::CONSENT_WITHDRAW, Reply::Result(withdrawn()));
        let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
        let (live, _) = live_call("sc_head_alf");
        let mut session = desk.session(&live).await.unwrap();
        let id = raise_fixture(&mut session, vector_card(kind), "subject")
            .await
            .unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ending = super::program::PERSON_STOP
            .scope(
                Arc::clone(&stop),
                session.park(&id, HOLD_DEADLINE, async {
                    let let_go = cancel_after_a_moment(LetGo::Detach).await;
                    stop.store(true, Ordering::Release);
                    let_go
                }),
            )
            .await;
        assert_eq!(ending, InCall::Cancelled);
        let mut params = wire::id_params(&id);
        if feature {
            params["reason"] = json!("person_stopped");
        }
        assert_eq!(
            cingulate.methods(),
            [
                wire::CONSENT_REQUEST,
                wire::CONSENT_AWAIT,
                wire::CONSENT_WITHDRAW
            ]
        );
        assert_eq!(cingulate.calls()[2].1, params);
        assert!(desk.raised(&id).is_none());

        cingulate
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(vector_result("cerebellum-ref-answers-reply.json")),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({"ok":true})))
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":"replacement","state":"pending"})),
            );
        let applied = Applied::default();
        drain(&desk, &live, &applied).await;
        assert!(applied.seen().is_empty());
        assert_eq!(
            raise_fixture(&mut session, vector_card(kind), "subject")
                .await
                .unwrap(),
            "replacement"
        );
    }
}

#[tokio::test]
async fn person_stop_cannot_reopen_a_taken_back_card_when_approvals_returns_the_same_id() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_WITHDRAW, Reply::Transport)
        .then(wire::CONSENT_REQUEST, created());
    let desk = ConsentDesk::new(Arc::new(cingulate));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let app = || vector_card(CardKind::AppControl);
    let id = raise_fixture(&mut session, app(), "app").await.unwrap();
    let lock = desk.settlement_lock(live.session());
    let pass = lock.lock().await;
    assert!(desk.mark_person_stop(live.session(), Some(&id), None, || {}));
    assert!(session.send_person_stop(&id).await.is_err());
    drop(pass);

    assert_eq!(
        raise_fixture(&mut session, app(), "app").await,
        Err(Ending::DeliveryFailed)
    );
    assert!(desk.raised(&id).unwrap().lifecycle.taken_back);
    assert!(desk.open_card_for(live.session(), "app").is_none());
}

/// If the route the call arrived on closes while the call waits on the card,
/// the card is withdrawn, as on cancellation.
#[tokio::test]
async fn a_closed_route_withdraws_its_card() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Hang)
        .then(wire::CONSENT_WITHDRAW, Reply::Result(withdrawn()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, hold) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
        .await
        .unwrap();
    let closer = {
        let hold = hold.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            hold.close();
        })
    };
    let ending = session
        .park(&id, Duration::from_secs(120), std::future::pending())
        .await;
    closer.await.unwrap();
    assert_eq!(ending, InCall::RouteClosed);
    assert_eq!(cingulate.methods()[2], wire::CONSENT_WITHDRAW);
}

/// What a test's `apply` saw, by elicitation id.
#[derive(Default)]
struct Applied(Mutex<Vec<(String, Ending)>>);

impl Applied {
    fn apply(&self, card: &RaisedCard, _record: &Record, ending: &Ending) {
        self.0
            .lock()
            .unwrap()
            .push((card.elicitation_id.clone(), ending.clone()));
    }
    fn seen(&self) -> Vec<(String, Ending)> {
        self.0.lock().unwrap().clone()
    }
}

async fn drain(desk: &ConsentDesk, live: &LiveCall, applied: &Applied) -> DrainReport {
    let mut session = desk.session(live).await.unwrap();
    session
        .drain_answers(&mut |card, record, ending| {
            applied.apply(card, record, ending);
            Ok(Apply::Applied)
        })
        .await
        .unwrap()
}

/// A card that settles after its call detached is not answered in that
/// call; the session's next call reads it from the answers feed, applies
/// it, and acknowledges the feed.
#[tokio::test]
async fn a_detached_card_settled_later_is_picked_up_on_the_next_call() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Result(pending()))
        .then(wire::CONSENT_DETACH, Reply::Result(detached()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    {
        let (first, _) = live_call("sc_head_alf");
        let mut session = desk.session(&first).await.unwrap();
        let id = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
            .await
            .unwrap();
        let ending = session
            .park(&id, Duration::from_secs(120), std::future::pending())
            .await;
        assert!(matches!(ending, InCall::Pending { .. }), "{ending:?}");
    }
    cingulate
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(vector_result("cerebellum-ref-answers-reply.json")),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({"ok": true})));
    let (next, _) = live_call("sc_head_alf");
    let applied = Applied::default();
    let report = drain(&desk, &next, &applied).await;
    assert_eq!(
        applied.seen(),
        vec![(
            "el_1".to_string(),
            Ending::Granted {
                choice_id: "allow_once".into()
            }
        )]
    );
    assert_eq!(report.acked, Some(1));
    assert_eq!(cingulate.calls().last().unwrap().1, json!({"cursor": 1}));
    assert!(desk.raised("el_1").unwrap().lifecycle.acked);
}

#[tokio::test]
async fn a_failed_answer_in_the_middle_leaves_the_cursor_but_not_the_later_answers() {
    let cingulate = ScriptedCingulate::new();
    let (live, _) = live_call("sc_head_alf");
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let mut session = desk.session(&live).await.unwrap();
    let ids = ["el_1", "el_2", "el_3"];
    let mut records = Vec::new();
    for id in ids {
        let mut pending = pending();
        pending["elicitation_id"] = json!(id);
        cingulate.then(wire::CONSENT_REQUEST, Reply::Result(pending));
        // Put the two website answers on different pages of the answer feed.
        let kind = if id == "el_1" {
            CardKind::AppControl
        } else {
            CardKind::WebsiteAccessInCall
        };
        raise_fixture(&mut session, vector_card(kind), id)
            .await
            .unwrap();
        let mut record = answered();
        record["elicitation_id"] = json!(id);
        records.push(record);
    }
    cingulate
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({
                "records": records[..2], "cursor": 2, "continuation": 2
            })),
        )
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({
                "records": records[2..], "cursor": 3
            })),
        );
    let report = session
        .drain_answers_recording(&mut |_, _, _| Ok(Apply::Applied), &mut |card, _| {
            if card.elicitation_id == "el_2" {
                return Err(ApplyFailed("could not save the call record".into()));
            }
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(report.applied, ["el_1", "el_3"]);
    assert_eq!(report.failed, ["el_2"]);
    assert_eq!(report.acked, None);
    assert!(!cingulate.methods().contains(&wire::CONSENT_ACK.to_owned()));

    cingulate
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records": records, "cursor": 3})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let mut stored = Vec::new();
    let report = session
        .drain_answers_recording(
            &mut |_, _, _| panic!("effect already applied"),
            &mut |card, _| {
                stored.push(card.elicitation_id.clone());
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(stored, ids);
    assert_eq!(report.acked, Some(3));
}

#[tokio::test]
async fn unread_answers_are_counted_without_acknowledging_past_them() {
    let cingulate = ScriptedCingulate::new();
    cingulate.then(wire::CONSENT_REQUEST, created());
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
        .await
        .unwrap();
    cingulate.then(wire::CONSENT_ANSWERS, Reply::Result(json!({
        "records": [{"elicitation_id":"el_future", "state":"a_future_state"}, {"state":"answered"}, answered()],
        "cursor": 3
    })));
    let report = session
        .drain_answers(&mut |_, _, _| Ok(Apply::Applied))
        .await
        .unwrap();
    assert_eq!(report.applied, ["el_1"]);
    assert_eq!(report.acked, None);
    assert_eq!(desk.unread_answer_count(), 2);
    assert_eq!(report.unread, 2);
    assert!(!cingulate
        .calls()
        .iter()
        .any(|(method, _)| method == wire::CONSENT_ACK));

    cingulate
        .then(wire::CONSENT_ANSWERS, Reply::Result(json!({
            "records": [{"elicitation_id":"el_future", "state":"expired", "settled_at": 10}, answered()],
            "cursor": 3
        })))
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let report = session
        .drain_answers(&mut |_, _, _| panic!("effect already applied"))
        .await
        .unwrap();
    assert_eq!(report.acked, Some(3));
    assert_eq!(report.unread, 0);
}

/// An answer in the feed to a card this desk did not raise on this session
/// is never applied, whatever it chose: only cards cerebellum raised mint
/// grants.
#[tokio::test]
async fn an_answer_to_a_card_cerebellum_did_not_raise_mints_nothing() {
    let cingulate = ScriptedCingulate::new();
    cingulate.then(wire::CONSENT_REQUEST, created());
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    {
        // el_1 raised on another session of the same agent.
        let (other, _) = live_call("sc_other");
        let mut session = desk.session(&other).await.unwrap();
        raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
            .await
            .unwrap();
    }
    let mut feed = vector_result("cerebellum-ref-answers-reply.json");
    let mut foreign = answered();
    foreign["elicitation_id"] = json!("el_9");
    feed["records"].as_array_mut().unwrap().push(foreign);
    cingulate
        .then(wire::CONSENT_ANSWERS, Reply::Result(feed))
        .then(wire::CONSENT_ACK, Reply::Result(json!({"ok": true})));
    let (live, _) = live_call("sc_head_alf");
    let applied = Applied::default();
    let report = drain(&desk, &live, &applied).await;
    assert_eq!(
        applied.seen(),
        vec![],
        "a grant was minted from a card nobody here raised"
    );
    assert_eq!(report.ignored, vec!["el_1".to_string(), "el_9".to_string()]);
    assert!(
        desk.raised("el_1").is_some(),
        "the other session's card is kept"
    );
}

/// A late approval of a login card is single-use: the retry takes it once,
/// and reports its execution to Cingulate once.
#[tokio::test]
async fn a_late_login_approval_is_used_once_and_reported() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Result(pending()))
        .then(wire::CONSENT_DETACH, Reply::Result(detached()))
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(vector_result("cerebellum-ref-answers-reply.json")),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({"ok": true})));
    let mut executed = answered();
    executed["execution"] = json!("executed");
    cingulate.then(wire::CONSENT_REPORT_EXECUTION, Reply::Result(executed));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone())).with_clock(Arc::new(|| 11001));
    let (first, _) = live_call("sc_head_alf");
    {
        let mut session = desk.session(&first).await.unwrap();
        let id = session
            .raise(
                vector_card(CardKind::LoginImport).ordinary(),
                "import:https://x.com",
            )
            .await
            .unwrap();
        session
            .park(&id, Duration::from_secs(120), std::future::pending())
            .await;
    }
    let (retry, _) = live_call("sc_head_alf");
    let applied = Applied::default();
    drain(&desk, &retry, &applied).await;
    let (id, _) = desk
        .take_single_use_approval(retry.session(), "import:https://x.com")
        .expect("the late approval is recorded for the retry");
    assert_eq!(
        desk.take_single_use_approval(retry.session(), "import:https://x.com"),
        None,
        "one approval admitted two retries"
    );
    let mut session = desk.session(&retry).await.unwrap();
    session
        .report_execution(&id, wire::Execution::Executed)
        .await
        .unwrap();
    let reports: Vec<_> = cingulate
        .calls()
        .into_iter()
        .filter(|(method, _)| method == wire::CONSENT_REPORT_EXECUTION)
        .collect();
    assert_eq!(
        reports,
        vec![(
            wire::CONSENT_REPORT_EXECUTION.to_string(),
            json!({"elicitation_id": "el_1", "execution": "executed"})
        )]
    );
}

/// A crash after a late answer was applied but before the feed was
/// acknowledged loses nothing: the answer is read again and applied again
/// (the effect is idempotent), and once the applied mark is stored a lost
/// acknowledgment never applies it a second time.
#[tokio::test]
async fn a_crash_between_apply_and_ack_reapplies_once_without_duplicating() {
    let store = Arc::new(MemoryStore::default());
    let cingulate = ScriptedCingulate::new();
    cingulate.then(wire::CONSENT_REQUEST, created());
    {
        let desk = ConsentDesk::with_store(Arc::new(cingulate.clone()), store.clone());
        let (live, _) = live_call("sc_head_alf");
        let mut session = desk.session(&live).await.unwrap();
        raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
            .await
            .unwrap();
    }
    let feed = || Reply::Result(vector_result("cerebellum-ref-answers-reply.json"));
    let applied = Applied::default();

    // Applied, then the applied mark cannot be stored: no acknowledgment.
    store.failing.store(true, Ordering::SeqCst);
    cingulate.then(wire::CONSENT_ANSWERS, feed());
    {
        let desk = ConsentDesk::with_store(Arc::new(cingulate.clone()), store.clone());
        let (live, _) = live_call("sc_head_alf");
        let report = drain(&desk, &live, &applied).await;
        assert_eq!(report.acked, None);
    }
    assert_eq!(applied.seen().len(), 1);

    // Restarted: read again and applied again, then the acknowledgment is lost.
    store.failing.store(false, Ordering::SeqCst);
    cingulate
        .then(wire::CONSENT_ANSWERS, feed())
        .then(wire::CONSENT_ACK, Reply::Transport);
    {
        let desk = ConsentDesk::with_store(Arc::new(cingulate.clone()), store.clone());
        let (live, _) = live_call("sc_head_alf");
        let report = drain(&desk, &live, &applied).await;
        assert_eq!(report.acked, None);
    }
    assert_eq!(
        applied.seen().len(),
        2,
        "the unmarked answer was not re-applied"
    );

    // Restarted again: the mark survived, so it is acknowledged, not re-applied.
    cingulate
        .then(wire::CONSENT_REPORT_EXECUTION, Reply::Result(answered()))
        .then(wire::CONSENT_ANSWERS, feed())
        .then(wire::CONSENT_ACK, Reply::Result(json!({"ok": true})));
    let desk = ConsentDesk::with_store(Arc::new(cingulate.clone()), store.clone());
    let (live, _) = live_call("sc_head_alf");
    let report = drain(&desk, &live, &applied).await;
    assert_eq!(report.acked, Some(1));
    assert_eq!(
        applied.seen().len(),
        2,
        "an answer marked applied was applied again"
    );
    assert!(
        store
            .load()
            .unwrap()
            .iter()
            .all(|card| card.applied && card.lifecycle.acked),
        "the acknowledgment must retain the execution receipt"
    );
}

/// A refused raise ends as its typed ending and leaves nothing remembered.
#[tokio::test]
async fn a_refused_raise_is_a_typed_ending() {
    for (code, ending) in [
        ("elicitation_requester_refused", Ending::NotPutToAnyone),
        ("elicitation_unknown_kind", Ending::DeliveryFailed),
        ("consent_unavailable", Ending::DeliveryFailed),
    ] {
        let cingulate = ScriptedCingulate::new();
        cingulate.then(wire::CONSENT_REQUEST, Reply::Refused(code));
        let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
        let (live, _) = live_call("sc_head_alf");
        let mut session = desk.session(&live).await.unwrap();
        let raised = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app").await;
        assert_eq!(raised, Err(ending), "{code}");
        assert_eq!(desk.raised("el_1"), None, "{code}");
    }
}

// ---------------------------------------------------------------------------
// Holding a card that is never detached
// ---------------------------------------------------------------------------

/// A held card answered in the call is returned as the answer, with no
/// detach and no withdrawal, and is left for the flow to mark applied.
#[tokio::test]
async fn a_held_card_answered_in_the_wait_is_the_answer() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Result(answered()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::UserBrowserSite), "site")
        .await
        .unwrap();
    let ending = session
        .hold(&id, HOLD_DEADLINE, std::future::pending())
        .await;
    assert_eq!(
        ending,
        InCall::Settled(Ending::Granted {
            choice_id: "allow_once".into()
        })
    );
    assert_eq!(
        cingulate.methods(),
        vec![wire::CONSENT_REQUEST, wire::CONSENT_AWAIT]
    );
    assert!(desk.raised("el_1").is_some_and(|card| !card.applied));
}

/// Whatever the card is about, only a reply that names it can answer it: while
/// the call waits, and when the call lets the card go.
#[tokio::test]
async fn an_answer_that_names_another_card_answers_no_kind_of_card() {
    // The generic card of these tests can't stand in for these two.
    let has_own_shape =
        |kind: &CardKind| matches!(kind, CardKind::SecretUse | CardKind::AbilityTurnOn);
    for kind in CardKind::ALL
        .into_iter()
        .filter(|kind| !has_own_shape(kind))
    {
        for while_waiting in [true, false] {
            for other_card in [true, false] {
                let mut answer = answered();
                if other_card {
                    answer["elicitation_id"] = json!("el_2");
                }
                let cingulate = ScriptedCingulate::new();
                cingulate.then(wire::CONSENT_REQUEST, created());
                if while_waiting {
                    cingulate.then(wire::CONSENT_AWAIT, Reply::Result(answer));
                } else {
                    let mut settled = vector_result(DETACH_SETTLED);
                    settled["elicitation_id"] = answer["elicitation_id"].clone();
                    cingulate
                        .then(wire::CONSENT_AWAIT, Reply::Result(pending()))
                        .then(wire::CONSENT_DETACH, Reply::Result(settled));
                }
                let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
                let (live, _) = live_call("sc_head_alf");
                let mut session = desk.session(&live).await.unwrap();
                let id = raise_fixture(&mut session, vector_card(kind), "subject")
                    .await
                    .unwrap();
                let ending = session
                    .park(&id, Duration::from_secs(120), std::future::pending())
                    .await;
                assert_eq!(
                    ending == InCall::Settled(Ending::DeliveryFailed),
                    other_card,
                    "{kind:?}, while waiting: {while_waiting}: {ending:?}"
                );
            }
        }
    }
}

/// A legacy card that expired needs no withdrawal or detach. It can no longer
/// be answered, so a stray feed record must not mint a grant.
#[tokio::test]
async fn a_held_card_that_expires_is_forgotten_and_never_detached() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Result(expired()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    {
        let mut session = desk.session(&live).await.unwrap();
        let id = raise_fixture(&mut session, vector_card(CardKind::UserBrowserSite), "site")
            .await
            .unwrap();
        let ending = session
            .hold(&id, HOLD_DEADLINE, std::future::pending())
            .await;
        assert_eq!(ending, InCall::Settled(Ending::NoAnswer));
    }
    assert_eq!(
        cingulate.methods(),
        vec![wire::CONSENT_REQUEST, wire::CONSENT_AWAIT,],
        "a held card was detached"
    );
    assert_eq!(desk.raised("el_1"), None, "the expired card is remembered");
    assert!(desk.unapplied(live.session()).is_empty());

    cingulate
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(vector_result("cerebellum-ref-answers-reply.json")),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({"ok": true})));
    let applied = Applied::default();
    let report = drain(&desk, &live, &applied).await;
    assert_eq!(report.ignored, vec!["el_1".to_string()]);
    assert!(applied.seen().is_empty());
}

/// A bounded unanswered wait detaches. Cancellation withdraws the unwanted
/// card; a failed withdrawal remains recorded for a later call to reconcile.
#[tokio::test]
async fn a_held_card_detaches_on_timeout_and_withdraws_on_cancellation() {
    // Still pending as the wait ends.
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Result(pending()))
        .then(wire::CONSENT_DETACH, Reply::Result(detached()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::UserBrowserSite), "site")
        .await
        .unwrap();
    let ending = session
        .hold(&id, HOLD_DEADLINE, std::future::pending())
        .await;
    assert_eq!(ending, InCall::Pending { ask_id: id });
    assert!(desk.raised("el_1").is_some());

    // Cancelled, and the withdrawal fails in transit.
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_AWAIT, Reply::Hang)
        .then(wire::CONSENT_WITHDRAW, Reply::Transport);
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let mut session = desk.session(&live).await.unwrap();
    let id = raise_fixture(&mut session, vector_card(CardKind::UserBrowserSite), "site")
        .await
        .unwrap();
    let ending = session
        .hold(
            &id,
            HOLD_DEADLINE,
            tokio::time::sleep(Duration::from_millis(20)),
        )
        .await;
    assert_eq!(ending, InCall::Cancelled);
    assert!(!cingulate
        .methods()
        .contains(&wire::CONSENT_DETACH.to_string()));
    assert!(desk.raised("el_1").is_some());
}

// ---------------------------------------------------------------------------
// Cards asked ahead
// ---------------------------------------------------------------------------

/// A card asked ahead is raised and detached at once, never awaited, and
/// remembered for the session's next call.
#[tokio::test]
async fn a_card_asked_ahead_is_detached_at_once_and_never_awaited() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_DETACH, vector_reply(DETACH_PENDING));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let id = session
        .raise_grant(
            vector_card(CardKind::WebsiteAccessInAdvance).grant(),
            "site",
            &crate::agent_grants::AgentGrants::in_memory(Some("machine-test".into())),
            true,
        )
        .await
        .unwrap();
    assert_eq!(id, "el_1");
    assert_eq!(
        cingulate.methods(),
        vec![wire::CONSENT_REQUEST, wire::CONSENT_DETACH]
    );
    assert_eq!(cingulate.calls()[1].1, wire::id_params("el_1"));
    assert_eq!(desk.unapplied(live.session()).len(), 1);
}

/// A card asked ahead that cannot be detached is withdrawn, and the call
/// ends `DeliveryFailed`. A refused `consent.request` ends with that
/// refusal's ending and no detach is attempted.
#[tokio::test]
async fn a_card_asked_ahead_that_cannot_be_detached_is_withdrawn() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(wire::CONSENT_DETACH, Reply::Refused("unknown_method"))
        .then(wire::CONSENT_WITHDRAW, Reply::Result(withdrawn()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let raised = session
        .raise_detached(
            vector_card(CardKind::ProfileReidentification).ordinary(),
            "rebind",
        )
        .await;
    assert_eq!(raised, Err(Ending::DeliveryFailed));
    assert_eq!(
        cingulate.methods(),
        vec![
            wire::CONSENT_REQUEST,
            wire::CONSENT_DETACH,
            wire::CONSENT_WITHDRAW
        ]
    );
    assert_eq!(desk.raised("el_1"), None);

    let cingulate = ScriptedCingulate::new();
    cingulate.then(
        wire::CONSENT_REQUEST,
        Reply::Refused("elicitation_requester_refused"),
    );
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let mut session = desk.session(&live).await.unwrap();
    let raised = session
        .raise_detached(
            vector_card(CardKind::StuckProfileClearance).ordinary(),
            "clear",
        )
        .await;
    assert_eq!(raised, Err(Ending::NotPutToAnyone));
    assert_eq!(cingulate.methods(), vec![wire::CONSENT_REQUEST]);
}

// ---------------------------------------------------------------------------
// Withdrawal
// ---------------------------------------------------------------------------

/// A withdrawal that succeeds, or that Cingulate refuses because the card
/// is not this session's or no longer exists, forgets the card: no answer
/// to it can ever be read. A withdrawal that failed in transit, or was
/// refused for another reason, keeps it.
#[tokio::test]
async fn a_withdrawal_refused_as_gone_forgets_the_card() {
    for (reply, forgotten) in [
        (vector_reply(DETACH_WRONG_OWNER), true),
        (Reply::Refused("elicitation_not_found"), true),
        (Reply::Result(withdrawn()), true),
        (Reply::Transport, false),
        (Reply::Refused("consent_unavailable"), false),
    ] {
        let cingulate = ScriptedCingulate::new();
        cingulate
            .then(wire::CONSENT_REQUEST, created())
            .then(wire::CONSENT_WITHDRAW, reply);
        let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
        let (live, _) = live_call("sc_head_alf");
        let mut session = desk.session(&live).await.unwrap();
        let id = raise_fixture(&mut session, vector_card(CardKind::AppControl), "app")
            .await
            .unwrap();
        let withdrawal = session.withdraw(&id).await;
        assert_eq!(
            desk.raised("el_1").is_none(),
            forgotten,
            "withdrawal ended {withdrawal:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Settlements with no record to apply to
// ---------------------------------------------------------------------------

/// A settlement the flow has no record for is acknowledged without effect:
/// listed in `without_effect`, not in `applied`, marked so it is never read
/// again, and, for a single-use card, never recorded as an approval.
#[tokio::test]
async fn a_settlement_with_no_record_is_acked_without_effect() {
    let cingulate = ScriptedCingulate::new();
    cingulate
        .then(wire::CONSENT_REQUEST, created())
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(vector_result("cerebellum-ref-answers-reply.json")),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({"ok": true})));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    session
        .raise(vector_card(CardKind::LoginImport).ordinary(), "login")
        .await
        .unwrap();
    let report = session
        .drain_answers(&mut |_, _, _| Ok(Apply::NoRecord))
        .await
        .unwrap();
    assert_eq!(report.without_effect, vec!["el_1".to_string()]);
    assert!(report.applied.is_empty());
    assert_eq!(report.acked, Some(1));
    assert!(desk.raised("el_1").unwrap().lifecycle.acked);
    assert_eq!(
        desk.take_single_use_approval(live.session(), "login"),
        None,
        "an approval with no record was kept for a retry"
    );
}

/// The registry file carries its version and survives a restart. Its format
/// is recorded in the format-floor file when the registry is first written,
/// not when it is merely loaded.
#[tokio::test]
async fn the_registry_file_is_versioned_and_survives_a_restart() {
    let scratch = Scratch::new("restart");
    let cingulate = ScriptedCingulate::new();
    cingulate.then(wire::CONSENT_REQUEST, created());
    {
        let desk = ConsentDesk::with_store(Arc::new(cingulate.clone()), Arc::new(scratch.store()));
        assert!(
            !scratch.floor().exists(),
            "the floor was raised before anything was written"
        );
        let (live, _) = live_call("sc_head_alf");
        let mut session = desk.session(&live).await.unwrap();
        session
            .raise(vector_card(CardKind::LoginCapture).ordinary(), "login")
            .await
            .unwrap();
    }
    let floor = std::fs::read_to_string(scratch.floor()).unwrap();
    assert!(floor.contains(CINGULATE_RAISED_FORMAT.name), "{floor}");
    let file: Value =
        serde_json::from_slice(&std::fs::read(scratch.store().path()).unwrap()).unwrap();
    assert_eq!(file["version"], 2);
    let desk = ConsentDesk::with_store(Arc::new(cingulate.clone()), Arc::new(scratch.store()));
    let card = desk.raised("el_1").expect("the card did not survive");
    assert_eq!(card.kind, CardKind::LoginCapture);
    assert_eq!(card.subject, "login");
}

#[tokio::test(start_paused = true)]
async fn a_raised_card_becomes_readable_again_without_restarting() {
    let cingulate = ScriptedCingulate::new();
    let (live, _) = live_call("sc_head_alf");
    let scratch = Scratch::new("read-again");
    let store = Arc::new(scratch.store());
    cingulate.then(wire::CONSENT_REQUEST, created());
    let writing = ConsentDesk::with_store(Arc::new(cingulate.clone()), store.clone());
    raise_fixture(
        &mut writing.session(&live).await.unwrap(),
        vector_card(CardKind::AppControl),
        "app",
    )
    .await
    .unwrap();
    let saved = std::fs::read(store.path()).unwrap();
    std::fs::write(store.path(), b"{not json").unwrap();
    let desk = ConsentDesk::with_store(Arc::new(cingulate.clone()), store.clone());
    assert!(matches!(
        desk.session(&live).await,
        Err(CallError::RegistryUnreadable)
    ));
    std::fs::write(store.path(), &saved).unwrap();
    assert!(matches!(
        desk.session(&live).await,
        Err(CallError::RegistryUnreadable)
    ));
    tokio::time::advance(Duration::from_secs(3)).await;
    assert!(desk.session(&live).await.is_ok());
    assert!(desk.raised("el_1").is_some());
    assert_eq!(desk.registry_health_message(), None);
    assert_eq!(std::fs::read(store.path()).unwrap(), saved);
}

#[tokio::test]
async fn an_execution_report_gets_a_new_delivery_window_after_a_restart() {
    const DAY: u64 = 24 * 60 * 60 * 1000;
    let cingulate = ScriptedCingulate::new();
    let (live, _) = live_call("sc_head_alf");
    let scratch = Scratch::new("report-after-restart");
    let store = Arc::new(scratch.store());
    cingulate.then(wire::CONSENT_REQUEST, created());
    let writing = ConsentDesk::with_store(Arc::new(cingulate.clone()), store.clone());
    raise_fixture(
        &mut writing.session(&live).await.unwrap(),
        vector_card(CardKind::AppControl),
        "app",
    )
    .await
    .unwrap();
    let mut card = writing.raised("el_1").unwrap();
    card.lifecycle.answered = true;
    card.lifecycle.settled_at_ms = Some(1_000);
    card.lifecycle.final_report = Some(ExecutionReport {
        execution: wire::Execution::Executed,
        reason: None,
    });
    store.save(&[card]).unwrap();

    cingulate.then(wire::CONSENT_REPORT_EXECUTION, Reply::Result(answered()));
    let desk = ConsentDesk::with_store(Arc::new(cingulate.clone()), store)
        .with_clock(Arc::new(|| 2 * DAY));
    desk.session(&live).await.unwrap();
    assert!(cingulate
        .calls()
        .iter()
        .any(|(method, _)| method == wire::CONSENT_REPORT_EXECUTION));
    assert!(desk.raised("el_1").unwrap().lifecycle.reported);
}

/// `unapplied` lists only the given session's unapplied cards. A call uses
/// it to decide whether there is anything to read from Cingulate's answers
/// feed, and so whether to open a route at all.
#[tokio::test]
async fn unapplied_lists_one_sessions_open_cards() {
    let cingulate = ScriptedCingulate::new();
    cingulate.then(wire::CONSENT_REQUEST, created()).then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id": "el_2"})),
    );
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (alf, _) = live_call("sc_head_alf");
    let (other, _) = live_call("sc_other");
    raise_fixture(
        &mut desk.session(&alf).await.unwrap(),
        vector_card(CardKind::AppControl),
        "app",
    )
    .await
    .unwrap();
    raise_fixture(
        &mut desk.session(&other).await.unwrap(),
        vector_card(CardKind::AppControl),
        "app",
    )
    .await
    .unwrap();
    let ids = |live: &LiveCall| -> Vec<String> {
        desk.unapplied(live.session())
            .into_iter()
            .map(|card| card.elicitation_id)
            .collect()
    };
    assert_eq!(ids(&alf), vec!["el_1".to_string()]);
    assert_eq!(desk.mark_applied("el_1"), Ok(true));
    assert!(ids(&alf).is_empty());
    assert_eq!(ids(&other), vec!["el_2".to_string()]);
}

#[tokio::test]
async fn rename_cleanup_consent_cards_follow_alias_and_epoch_boundary() {
    for (before, after) in [
        ("prefrontal-core", "prefrontal"),
        ("prefrontal", "prefrontal-core"),
    ] {
        let cingulate = ScriptedCingulate::new();
        cingulate.then(wire::CONSENT_REQUEST, created());
        let desk = ConsentDesk::new(Arc::new(cingulate));
        let mut old = stamp("head", Some("test-project"));
        old.owner = subc_protocol::Principal::Reserved {
            module_id: before.into(),
        };
        let (live, _) = live_call_for_stamp(&old);
        raise_fixture(
            &mut desk.session(&live).await.unwrap(),
            vector_card(CardKind::AppControl),
            "app",
        )
        .await
        .unwrap();
        let owner = serde_json::to_string(&subc_protocol::Principal::Reserved {
            module_id: after.into(),
        })
        .unwrap();
        desk.forget_sessions_before(&owner, "different", old.scope_epoch + 1)
            .unwrap();
        desk.forget_sessions_before(&owner, "head", old.scope_epoch)
            .unwrap();
        assert_eq!(desk.unapplied(live.session()).len(), 1);
        desk.forget_sessions_before(&owner, "head", old.scope_epoch + 1)
            .unwrap();
        assert!(desk.unapplied(live.session()).is_empty());
    }
}

#[tokio::test]
async fn website_and_app_device_checks_keep_their_picks_only_gate() {
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_presence: false,
        ..Default::default()
    }));
    let desk = ConsentDesk::new(Arc::new(peer.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    for (kind, id) in [
        (CardKind::WebsiteAccessInCall, "el_website"),
        (CardKind::AppControl, "el_app"),
    ] {
        let mut reply = vector_result("cerebellum-ref-reply.json");
        reply["elicitation_id"] = json!(id);
        peer.then(wire::CONSENT_REQUEST, Reply::Result(reply));
        let raised_id = raise_fixture(&mut session, vector_card(kind).everyday(true), "subject")
            .await
            .unwrap();
        assert_eq!(raised_id, id);
    }
    assert_eq!(
        desk.raised("el_website").unwrap().kind,
        CardKind::WebsiteAccessInCall
    );
    assert_eq!(desk.raised("el_app").unwrap().kind, CardKind::AppControl);
    assert_eq!(peer.calls().len(), 2);
    assert!(peer
        .calls()
        .iter()
        .all(|(_, params)| params["require_presence"] == true));
}

/// A capability needed only for a client-required device check must not
/// block the card when Approvals decides whether to ask for that check.
#[tokio::test]
async fn an_everyday_card_needs_no_other_capability_when_approvals_decides() {
    for approvals_decides in [false, true] {
        let service = ScriptedCingulate::new();
        service.report_features(Some(CingulateFeatures {
            card_check_setting: approvals_decides,
            ..Default::default()
        }));
        if approvals_decides {
            service.then(wire::CONSENT_REQUEST, created());
        }
        let desk = ConsentDesk::new(Arc::new(service.clone()));
        let (live, _) = live_call("head-features");
        let mut session = desk.session(&live).await.unwrap();
        let raised = raise_fixture(
            &mut session,
            vector_card(CardKind::AppControl).everyday(true),
            "subject",
        )
        .await;
        if approvals_decides {
            raised.unwrap();
        } else {
            assert_eq!(raised, Err(Ending::NoCard(NoCard::DeviceCheckUnsupported)));
        }
    }
}
#[tokio::test(start_paused = true)]
async fn every_legacy_generic_120_second_give_up_detaches_including_a_hung_await_and_user_browser_hold(
) {
    for enabled in [false, true] {
        for kind in legacy_card_kinds().filter(|kind| *kind != CardKind::SecretUse) {
            for hangs in [false, true] {
                let peer = ScriptedCingulate::new();
                peer.report_features(Some(no_expiry_features(enabled)));
                peer.then(wire::CONSENT_REQUEST, created())
                    .then(
                        wire::CONSENT_AWAIT,
                        if hangs {
                            Reply::Hang
                        } else {
                            Reply::Result(pending())
                        },
                    )
                    .then(wire::CONSENT_DETACH, Reply::Result(detached()));
                let desk = ConsentDesk::new(Arc::new(peer.clone()));
                let (live, _) = live_call("sc_head_alf");
                let mut session = desk.session(&live).await.unwrap();
                let id = raise_fixture(&mut session, vector_card(kind), "subject")
                    .await
                    .unwrap();
                let start = tokio::time::Instant::now();
                let result = if kind == CardKind::UserBrowserSite {
                    session
                        .hold(&id, Duration::from_secs(120), std::future::pending())
                        .await
                } else {
                    session
                        .park(&id, Duration::from_secs(120), std::future::pending())
                        .await
                };
                assert_eq!(result, InCall::Pending { ask_id: id });
                assert!(start.elapsed() <= Duration::from_secs(120));
                assert_eq!(
                    peer.methods(),
                    [
                        wire::CONSENT_REQUEST,
                        wire::CONSENT_AWAIT,
                        wire::CONSENT_DETACH
                    ],
                    "{kind:?} hangs={hangs}"
                );
                assert_eq!(peer.calls()[1].1["timeout_ms"], 120_000);
            }
        }
    }
}
