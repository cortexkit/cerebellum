use std::future::{pending, ready};
mod catalog;
mod mail_limits;
mod organizer_changes;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cerebellum_ability::{
    package::{builtin_manifest, parse_builtin, Package},
    page::ScopeChoice,
    Platform, Token,
};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    Principal,
};
use tokio::sync::{oneshot, Notify};

use super::*;
use crate::ability_grants::{
    card_picks::{self, OfferedPicks, PickError, Surface},
    turn_on::*,
};
use crate::cingulate_client::{
    card::CardKind,
    desk::{ConsentDesk, DeskSession, Ending, InCall, NoCard, RaisedCard, RegistryStore},
    features::CingulateFeatures,
    live_call::{CallHold, LiveCall},
    route::BoxFuture,
    wire, Reply, ScriptedCingulate,
};
use crate::consent_drain::ConsentDrain;
use crate::test_support::HANG_GUARD;

const ASK: &str = "el_ability";
const PARK: Duration = Duration::from_secs(60);

struct Held;
impl CallHold for Held {
    fn held(&self) -> bool {
        true
    }
}

fn live(scope: &str) -> LiveCall {
    live_with_hold(scope, Arc::new(Held))
}

fn live_with_hold(scope: &str, hold: Arc<dyn CallHold>) -> LiveCall {
    live_for_with_hold(scope, AGENT, hold)
}

fn live_for(scope: &str, agent: &str) -> LiveCall {
    live_for_with_hold(scope, agent, Arc::new(Held))
}

fn live_for_with_hold(scope: &str, agent: &str, hold: Arc<dyn CallHold>) -> LiveCall {
    let stamp = ScopeStamp::new(
        Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        scope,
        1,
        ScopeKind::Head,
    )
    .with_attributes(ScopeAttributes::new().with_agent_id(Some(agent.into())))
    .with_owner_authorized(true);
    LiveCall::with_hold_for_test(Some(&stamp), hold).unwrap()
}

#[derive(Default)]
struct Registry {
    cards: Mutex<Vec<RaisedCard>>,
    fail: AtomicBool,
}

impl RegistryStore for Registry {
    fn load(&self) -> Result<Vec<RaisedCard>, String> {
        Ok(self.cards.lock().unwrap().clone())
    }

    fn save(&self, cards: &[RaisedCard]) -> Result<(), String> {
        if self.fail.swap(false, Ordering::SeqCst) {
            return Err("injected registry failure".into());
        }
        self.cards.lock().unwrap().clone_from(&cards.to_vec());
        Ok(())
    }
}

fn cingulate() -> Arc<ScriptedCingulate> {
    cingulate_with(false)
}

fn cingulate_with(card_check_setting: bool) -> Arc<ScriptedCingulate> {
    let service = ScriptedCingulate::new().accept_execution_reports();
    service.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_pick_layers: false,
        card_presence: true,
        no_expiry: true,
        answer_uptime: false,
        option_group: true,
        single_use: false,
        secret_use_approval: false,
        transient_preview_once: false,
        option_presence: false,
        deny_revoke_check: false,
        card_check_setting,
        permissions_sign: false,
        option_grant: false,
        own_cards: false,
        history_removals: None,
        history_given: None,
        card_words: false,
        withdraw_person_stopped: false,
    }));
    service
}

fn package() -> Package {
    parse_builtin(builtin_manifest(Token::Calendar)).unwrap()
}

fn choice(id: &str) -> ScopeChoice {
    ScopeChoice {
        id: id.into(),
        label: format!("Calendar {id}"),
        account: None,
        kind: None,
        detail: None,
    }
}

async fn offer(package: &Package, ids: &[&str]) -> OfferedPicks {
    card_picks::build(
        &AbilityVersion::from_package(package).reach,
        Platform::MacOs,
        Surface::Card,
        |_| None,
        |_| ready(Ok(ids.iter().map(|id| choice(id)).collect())),
    )
    .await
    .unwrap()
}

fn raised(id: &str) -> Reply {
    Reply::Result(json!({"elicitation_id": id}))
}

async fn file(
    store: &AbilityGrants,
    session: &mut DeskSession<'_>,
    package: &Package,
    offered: OfferedPicks,
) -> FiledTurnOn {
    store
        .file_turn_on(session, package, offered, None)
        .await
        .unwrap()
}

fn allow(offered: &OfferedPicks, selections: Value) -> Value {
    json!({"elicitation_id": ASK, "state": "answered", "answered_choice_id": "allow",
        "picks_digest": offered.picks_digest, "presence": "verified", "selections": selections})
}

fn first(offered: &OfferedPicks) -> Value {
    json!({"calendar": [&offered.card_picks.sections[0].options[0].id]})
}

fn feed(service: &Arc<ScriptedCingulate>, records: Vec<Value>) {
    service.then(
        wire::CONSENT_ANSWERS,
        Reply::Result(json!({"records": records, "cursor": 1})),
    );
}

#[derive(Default)]
struct Sources {
    listing: Mutex<Option<Vec<ScopeChoice>>>,
    hold: Mutex<Option<(oneshot::Sender<()>, Arc<Notify>)>>,
}

impl FreshChoices for Sources {
    fn list(&self, token: Token) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>> {
        assert_eq!(token, Token::Calendar);
        let hold = self.hold.lock().unwrap().take();
        Box::pin(async move {
            if let Some((started, release)) = hold {
                started.send(()).unwrap();
                release.notified().await;
            }
            self.listing
                .lock()
                .unwrap()
                .clone()
                .ok_or(PickError::unavailable("calendar", "unavailable"))
        })
    }
}

fn sources(ids: &[&str]) -> Sources {
    Sources {
        listing: Mutex::new(Some(ids.iter().map(|id| choice(id)).collect())),
        ..Default::default()
    }
}

#[tokio::test]
async fn cancellation_at_any_edge_of_refresh_does_not_save_an_answered_turn_on() {
    struct HeldFlag(AtomicBool);
    impl CallHold for HeldFlag {
        fn held(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }
    }

    struct Refresh {
        held: Arc<HeldFlag>,
        phase: &'static str,
        started: Notify,
        release: Notify,
    }
    impl FreshChoices for Refresh {
        fn list(&self, token: Token) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>> {
            assert_eq!(token, Token::Calendar);
            Box::pin(async move {
                if self.phase == "before" {
                    return Err(PickError::Stopped);
                }
                if self.phase == "during" {
                    self.started.notify_one();
                    self.release.notified().await;
                }
                let listed = vec![choice("selected")];
                if self.phase == "after" {
                    self.held.0.store(false, Ordering::Release);
                }
                Ok(listed)
            })
        }
    }

    for phase in ["before", "during", "after"] {
        let held = Arc::new(HeldFlag(AtomicBool::new(true)));
        let refresh = Refresh {
            held: held.clone(),
            phase,
            started: Notify::new(),
            release: Notify::new(),
        };
        let peer = cingulate();
        let desk = ConsentDesk::new(Arc::new(peer.clone()));
        let live = live_with_hold("calendar", held.clone());
        let mut session = desk.session(&live).await.unwrap();
        let store = AbilityGrants::in_memory();
        let pkg = package();
        let version = AbilityVersion::from_package(&pkg);
        let offered = offer(&pkg, &["selected"]).await;
        peer.then(wire::CONSENT_REQUEST, raised(ASK));
        let filing = file(&store, &mut session, &pkg, offered.clone()).await;
        peer.then(
            wire::CONSENT_AWAIT,
            Reply::Result(allow(&offered, first(&offered))),
        );
        let settle = TurnOnSettlement {
            grants: &store,
            resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
                Lookup::Available(version.clone())
            }),
            choices: &refresh,
            publish: &|_| panic!("a cancelled turn-on published a grant"),
            catalog: None,
        };
        let answer = settle.await_filed(&mut session, &filing, PARK, std::future::pending());
        let cancel_during = async {
            if phase == "during" {
                refresh.started.notified().await;
                held.0.store(false, Ordering::Release);
                refresh.release.notify_one();
            }
        };
        let (answer, ()) = tokio::time::timeout(crate::test_support::HANG_GUARD, async {
            tokio::join!(answer, cancel_during)
        })
        .await
        .expect("turn-on reached its choice refresh");
        assert!(
            matches!(answer, CallAnswer::Desk(InCall::Cancelled)),
            "{phase}"
        );
        assert!(
            store
                .snapshot(AGENT, &version.ability)
                .unwrap()
                .row
                .is_none(),
            "{phase}"
        );
    }
}

#[tokio::test]
async fn the_card_always_asks_for_the_check_even_if_approvals_decides_on_everyday_cards() {
    let mut requests = Vec::new();
    for approvals_decides in [false, true] {
        let home = DataHome::new();
        let store = home.store(None);
        let service = cingulate_with(approvals_decides);
        let desk = ConsentDesk::new(Arc::new(service.clone()));
        let call = live("first");
        let mut session = desk.session(&call).await.unwrap();
        let package = package();
        service.then(wire::CONSENT_REQUEST, raised(ASK));
        file(
            &store,
            &mut session,
            &package,
            offer(&package, &["a"]).await,
        )
        .await;
        requests.push(service.calls()[0].1.clone());
    }
    assert_eq!(requests[0]["require_presence"], true);
    assert!(requests[0].get("everyday").is_none());
    assert_eq!(requests[1], requests[0]);
}

#[tokio::test]
async fn joined_turn_on_preserves_registry_and_original_offer() {
    let home = DataHome::new();
    let store = home.store(None);
    let service = cingulate();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let a = live("first");
    let b = live("second");
    let mut origin = desk.session(&a).await.unwrap();
    let mut other = desk.session(&b).await.unwrap();
    let package = package();
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    let started = file(
        &store,
        &mut origin,
        &package,
        offer(&package, &["a", "b"]).await,
    )
    .await;
    // A prior read has updated the registry. A re-raise must keep that state.
    service.then(
        wire::CONSENT_GET,
        Reply::Result(allow(&started.offered, first(&started.offered))),
    );
    origin.get(ASK).await.unwrap();
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    let joined = file(&store, &mut origin, &package, offer(&package, &["b"]).await).await;
    assert!(Arc::ptr_eq(&started.offered, &joined.offered));
    assert!(desk.raised(ASK).unwrap().lifecycle.answered);
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    let error = store
        .file_turn_on(&mut other, &package, offer(&package, &["b"]).await, None)
        .await
        .unwrap_err();
    let FilingError::Desk(Ending::NoCard(reason)) = error else {
        panic!("{error:?}")
    };
    assert_eq!(reason.reason(), Some("ability_card_busy"));
    assert_eq!(reason.remedy(), Some(card_text::BUSY_REMEDY));
    let original = desk.raised(ASK).unwrap();
    assert_eq!(&original.session, a.session());
    assert!(original.lifecycle.answered);

    let resolved = AbilityVersion::from_package(&package);
    let seen = Mutex::new(Vec::new());
    let settle = TurnOnSettlement {
        grants: &store,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
            Lookup::Available(resolved.clone())
        }),
        choices: &sources(&["a", "b"]),
        publish: &|change| seen.lock().unwrap().push(change),
        catalog: None,
    };
    service.then(
        wire::CONSENT_AWAIT,
        Reply::Result(allow(&started.offered, first(&started.offered))),
    );
    let CallAnswer::Covered { row, .. } = settle
        .await_filed(&mut origin, &joined, PARK, pending())
        .await
    else {
        panic!("expected a grant")
    };
    assert_eq!(row.picks.stores["cap/calendar.read@1"], ["a"]);
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(service.calls().last().unwrap().1["execution"], "executed");
}

#[tokio::test]
async fn filing_is_serialized_and_revoke_while_rpc_is_held_voids_the_offer() {
    let home = DataHome::new();
    let store = home.store(None);
    let service = cingulate();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let first_call = live("first");
    let other_call = live("second");
    let mut origin = desk.session(&first_call).await.unwrap();
    let mut second = desk.session(&other_call).await.unwrap();
    let package = package();
    let offered = offer(&package, &["a"]).await;
    let version = AbilityVersion::from_package(&package);
    let (called, started) = oneshot::channel();
    let (send_id, reply) = oneshot::channel();
    service.then(wire::CONSENT_REQUEST, Reply::Controlled { called, reply });
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    let filed = {
        let a = file(&store, &mut origin, &package, offered.clone());
        tokio::pin!(a);
        tokio::select! {
            _ = &mut a => panic!("the first raise is held"),
            result = tokio::time::timeout(HANG_GUARD, started) => result.unwrap().unwrap(),
        }
        let b = store.file_turn_on(&mut second, &package, offered.clone(), None);
        tokio::pin!(b);
        tokio::select! {
            biased;
            _ = &mut b => panic!("a second raise passed the filing lock"),
            _ = ready(()) => {},
        }
        assert_eq!(service.methods(), [wire::CONSENT_REQUEST]);
        assert!(!store.revoke(AGENT, ABILITY).unwrap().unwrap().row_removed);
        send_id.send(json!({"elicitation_id":ASK})).unwrap();
        let (original, joined) = tokio::time::timeout(HANG_GUARD, async { tokio::join!(a, b) })
            .await
            .unwrap();
        assert!(matches!(
            joined,
            Err(FilingError::Desk(Ending::NoCard(NoCard::AbilityCardBusy)))
        ));
        original
    };
    let settle = TurnOnSettlement {
        grants: &store,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
            Lookup::Available(version.clone())
        }),
        choices: &sources(&["a"]),
        publish: &|_| panic!("stale offer published"),
        catalog: None,
    };
    service.then(
        wire::CONSENT_AWAIT,
        Reply::Result(allow(&offered, first(&offered))),
    );
    assert_eq!(
        settle
            .await_filed(&mut origin, &filed, PARK, pending())
            .await
            .denial_reply(),
        Some(
            json!({"outcome":"consent_denied","grant":"ability","detail":{"reason":"ability_changed"}})
        )
    );
    assert!(snapshot(&store).row.is_none());
}

#[tokio::test]
async fn failed_allow_uses_a_grant_written_while_the_card_was_open() {
    let home = DataHome::new();
    let store = home.store(None);
    let service = cingulate();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let live = live("first");
    let mut session = desk.session(&live).await.unwrap();
    let package = package();
    let version = AbilityVersion::from_package(&package);
    let offered = offer(&package, &["a", "b"]).await;
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    let filed = file(&store, &mut session, &package, offered.clone()).await;
    let mut management_row = row();
    management_row.reach = version.reach.clone();
    management_row
        .reach_digest
        .clone_from(&version.reach_digest);
    management_row.picks = Picks {
        apps: vec![],
        sites: vec![],
        stores: [("cap/calendar.read@1".into(), vec!["b".into()])].into(),
    };
    save(&store, management_row);
    let settle = TurnOnSettlement {
        grants: &store,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
            Lookup::Available(version.clone())
        }),
        choices: &Sources::default(),
        publish: &|_| panic!("second grant published"),
        catalog: None,
    };
    service.then(
        wire::CONSENT_AWAIT,
        Reply::Result(allow(&offered, first(&offered))),
    );
    let CallAnswer::Covered { row, stamp } = settle
        .await_filed(&mut session, &filed, PARK, pending())
        .await
    else {
        panic!("expected current coverage")
    };
    assert_eq!(row.picks.stores["cap/calendar.read@1"], ["b"]);
    assert_eq!(stamp.generation, 1);
    assert_eq!(
        service.calls().last().unwrap().1,
        json!({
            "elicitation_id": ASK, "execution": "approved_not_executed", "reason": "refused_at_dispatch"
        })
    );
}

#[tokio::test]
async fn invalid_allow_reasons_and_decline_leave_no_row() {
    let package = package();
    let original = AbilityVersion::from_package(&package);
    let ids: Vec<_> = (0..500).map(|id| id.to_string()).collect();
    let offered = offer(
        &package,
        &ids.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .await;
    let mut all = offered.card_picks.sections[0]
        .options
        .iter()
        .map(|option| option.id.as_str())
        .collect::<Vec<_>>();
    all.push("not-in-the-offer");
    for (case, expected) in [
        ("empty", Some("no_picks")),
        ("unknown", Some("not_offered")),
        ("over_card_cap", Some("not_offered")),
        ("presence", Some("not_offered")),
        ("digest", Some("not_offered")),
        ("disappeared", Some("not_offered")),
        ("source", Some("store_unavailable")),
        ("acts", Some("ability_changed")),
        ("reach", Some("ability_changed")),
        ("decline", None),
    ] {
        let home = DataHome::new();
        let store = home.store(Some(MACHINE));
        let service = cingulate();
        let desk = ConsentDesk::new(Arc::new(service.clone()));
        let live = live("first");
        let mut session = desk.session(&live).await.unwrap();
        service.then(wire::CONSENT_REQUEST, raised(ASK));
        let filed = file(&store, &mut session, &package, offered.clone()).await;
        let mut current = original.clone();
        let mut fresh = sources(&["0"]);
        let mut record = allow(&offered, first(&offered));
        match case {
            "empty" => record["selections"] = json!({"calendar": []}),
            "unknown" => record["selections"] = json!({"calendar": ["not-in-the-offer"]}),
            "over_card_cap" => record["selections"] = json!({"calendar": all}),
            "presence" => {
                record.as_object_mut().unwrap().remove("presence");
            }
            "digest" => record["picks_digest"] = json!("sha256:wrong-card"),
            "disappeared" => fresh = sources(&["1"]),
            "source" => fresh = Sources::default(),
            "acts" => current.acts = true,
            "reach" => current.reach_digest = "sha256:updated".into(),
            "decline" => {
                record = json!({"elicitation_id": ASK, "state":"answered", "answered_choice_id":"decline"})
            }
            _ => unreachable!(),
        }
        let settle = TurnOnSettlement {
            grants: &store,
            resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
                Lookup::Available(current.clone())
            }),
            choices: &fresh,
            publish: &|_| panic!("rejected answer published"),
            catalog: None,
        };
        service.then(wire::CONSENT_AWAIT, Reply::Result(record));
        let denial = settle
            .await_filed(&mut session, &filed, PARK, pending())
            .await
            .denial_reply()
            .unwrap();
        assert_eq!(denial["outcome"], "consent_denied", "{case}");
        assert_eq!(denial["grant"], "ability", "{case}");
        assert_eq!(denial["detail"]["reason"].as_str(), expected, "{case}");
        assert_eq!(snapshot(&store).stamp, Stamp::default());
        assert!(!home.path().exists());
        assert_eq!(
            service.calls().last().unwrap().1["reason"],
            "refused_at_dispatch"
        );
    }
}

fn login(id: &str, owner: &LiveCall) -> RaisedCard {
    RaisedCard {
        elicitation_id: id.into(),
        session: owner.session().clone(),
        kind: CardKind::LoginImport,
        subject: id.into(),
        grant_ids: vec!["allow".into()],
        decline_id: "deny".into(),
        next_steps: Default::default(),
        applied: false,
        lifecycle: Default::default(),
    }
}

#[tokio::test]
async fn raising_session_drain_awaits_fresh_choices_in_feed_order_before_lookup() {
    answers_apply_in_feed_order(false).await;
}

/// With a route of the module's own, an ability's card is still settled only by a call
/// of the chat that asked.
#[tokio::test]
async fn the_modules_own_route_settles_the_askers_ability_card_in_feed_order() {
    answers_apply_in_feed_order(true).await;
}

async fn answers_apply_in_feed_order(own_cards: bool) {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    let service = cingulate();
    service.offer_own_cards(own_cards);
    let owner = live("original");
    let other = live("other");
    let registry = Arc::new(Registry::default());
    registry
        .save(&[
            login("el_login_first", &owner),
            login("el_login_next", &owner),
        ])
        .unwrap();
    let desk = ConsentDesk::with_store(Arc::new(service.clone()), registry);
    let package = package();
    let offered = offer(&package, &["work"]).await;
    let answer = allow(&offered, first(&offered));
    let version = AbilityVersion::from_package(&package);
    let choices = sources(&["work"]);
    let release = Arc::new(Notify::new());
    let (called, started) = oneshot::channel();
    *choices.hold.lock().unwrap() = Some((called, release.clone()));
    let drain = ConsentDrain::default();
    let publish = Mutex::new(Vec::new());
    let settle = TurnOnSettlement {
        grants: &store,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
            Lookup::Available(version.clone())
        }),
        choices: &choices,
        publish: &|change| publish.lock().unwrap().push(change),
        catalog: None,
    };

    {
        let mut session = desk.session(&owner).await.unwrap();
        service
            .then(wire::CONSENT_REQUEST, raised(ASK))
            .then(
                wire::CONSENT_AWAIT,
                Reply::Result(json!({"elicitation_id": ASK, "state":"pending"})),
            )
            .then(
                wire::CONSENT_DETACH,
                Reply::Result(json!({"elicitation_id": ASK, "state":"pending", "detached": true})),
            );
        let filed = file(&store, &mut session, &package, offered).await;
        assert!(
            matches!(settle.await_filed(&mut session, &filed, PARK, pending()).await,
            CallAnswer::Desk(InCall::Pending { ask_id }) if ask_id == ASK)
        );
    }
    assert!(settle
        .drain_before_lookup(&drain, &desk, &other, None)
        .await
        .unwrap()
        .applied
        .is_empty());
    assert_eq!(service.opens(), 1);

    let login_answer =
        |id| json!({"elicitation_id": id, "state":"answered", "answered_choice_id":"allow"});
    feed(
        &service,
        vec![
            login_answer("el_login_first"),
            answer.clone(),
            login_answer("el_login_next"),
        ],
    );
    service
        .then(wire::CONSENT_GET, Reply::Result(answer))
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let pass = settle.drain_before_lookup(&drain, &desk, &owner, None);
    tokio::pin!(pass);
    tokio::select! {
        _ = &mut pass => panic!("the ability answer must wait for a fresh listing"),
        result = tokio::time::timeout(HANG_GUARD, started) => result.unwrap().unwrap(),
    }
    assert!(desk.raised("el_login_first").unwrap().applied);
    assert!(!desk.raised("el_login_next").unwrap().applied);
    assert!(!service.methods().contains(&wire::CONSENT_ACK.into()));
    assert!(snapshot(&store).row.is_none());
    release.notify_one();
    let report = tokio::time::timeout(HANG_GUARD, pass)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.applied, ["el_login_first", ASK, "el_login_next"]);
    assert_eq!(report.acked, Some(1));
    assert_eq!(
        snapshot(&store).row.unwrap().picks.stores["cap/calendar.read@1"],
        ["work"]
    );
    assert_eq!(publish.lock().unwrap().len(), 1);
    let calls = service.calls();
    let (answers, ack) = if own_cards {
        (wire::own_answers_params(0), wire::own_ack_params(1))
    } else {
        (json!({"since": 0}), json!({"cursor": 1}))
    };
    assert_eq!(
        calls[3..],
        [
            (wire::CONSENT_ANSWERS.into(), answers),
            (wire::CONSENT_GET.into(), json!({"elicitation_id": ASK})),
            (
                wire::CONSENT_REPORT_EXECUTION.into(),
                json!({"elicitation_id": ASK, "execution": "executed"})
            ),
            (wire::CONSENT_ACK.into(), ack),
        ]
    );
    assert_eq!(
        desk.take_single_use_approval(owner.session(), "el_login_first"),
        Some(("el_login_first".into(), "allow".into()))
    );
    assert_eq!(
        desk.take_single_use_approval(owner.session(), "el_login_next"),
        Some(("el_login_next".into(), "allow".into()))
    );
}

#[tokio::test]
async fn late_mark_applied_failure_redelivers_the_result_without_restoring_a_revoke() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    let service = cingulate();
    let registry = Arc::new(Registry::default());
    let desk = ConsentDesk::with_store(Arc::new(service.clone()), registry.clone());
    let live = live("first");
    let package = package();
    let version = AbilityVersion::from_package(&package);
    let offered = offer(&package, &["a"]).await;
    let answer = allow(&offered, first(&offered));
    let drain = ConsentDrain::default();
    {
        let mut session = desk.session(&live).await.unwrap();
        service.then(wire::CONSENT_REQUEST, raised(ASK));
        file(&store, &mut session, &package, offered).await;
    }
    assert!(drain.run(&desk, &live).await.unwrap().applied.is_empty());
    assert_eq!(
        service.opens(),
        1,
        "ordinary calls don't drain ability cards"
    );

    let publish = Mutex::new(Vec::new());
    let settle = TurnOnSettlement {
        grants: &store,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
            Lookup::Available(version.clone())
        }),
        choices: &sources(&["a"]),
        catalog: None,
        publish: &|change| {
            assert!(
                snapshot(&store).row.is_some(),
                "publish after releasing the store lock"
            );
            publish.lock().unwrap().push(change);
            registry.fail.store(true, Ordering::SeqCst);
        },
    };
    feed(&service, vec![answer.clone()]);
    service.then(wire::CONSENT_GET, Reply::Result(answer.clone()));
    let first = settle
        .drain_before_lookup(&drain, &desk, &live, None)
        .await
        .unwrap();
    assert_eq!(first.acked, None);
    assert!(!desk.raised(ASK).unwrap().applied);
    assert!(snapshot(&store).row.is_some());
    store.revoke(AGENT, ABILITY).unwrap().unwrap();
    let revoked = fs::read(home.path()).unwrap();

    feed(&service, vec![answer]);
    service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let second = settle
        .drain_before_lookup(&drain, &desk, &live, None)
        .await
        .unwrap();
    assert_eq!(second.applied, [ASK]);
    assert_eq!(second.acked, Some(1));
    assert_eq!(fs::read(home.path()).unwrap(), revoked);
    assert_eq!(snapshot(&store).stamp.generation, 2);
    assert!(snapshot(&store).row.is_none());
    assert_eq!(publish.lock().unwrap().len(), 1);
    let reports: Vec<_> = service
        .calls()
        .into_iter()
        .filter(|(method, _)| method == wire::CONSENT_REPORT_EXECUTION)
        .collect();
    assert_eq!(
        reports,
        [(
            wire::CONSENT_REPORT_EXECUTION.into(),
            json!({"elicitation_id": ASK,"execution":"executed"})
        )]
    );
}

#[tokio::test]
async fn durable_write_failure_refuses_in_call_and_leaves_late_answer_unacknowledged() {
    let home = DataHome::new();
    let mut store = home.store(Some(MACHINE));
    let service = cingulate();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let live = live("first");
    let package = package();
    let offered = offer(&package, &["a"]).await;
    let answer = allow(&offered, first(&offered));
    let version = AbilityVersion::from_package(&package);
    let drain = ConsentDrain::default();
    let mut session = desk.session(&live).await.unwrap();
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    let filed = file(&store, &mut session, &package, offered).await;
    store.grants.storage_mut().fault = Some(Fault::Write);
    let seen = Mutex::new(Vec::new());
    let choices = sources(&["a"]);
    let resolve = |_: &str| Lookup::Available(version.clone());
    let publish = |change| seen.lock().unwrap().push(change);
    {
        let settle = TurnOnSettlement {
            grants: &store,
            resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&resolve),
            choices: &choices,
            publish: &publish,
            catalog: None,
        };
        service.then(wire::CONSENT_AWAIT, Reply::Result(answer.clone()));
        let result = settle
            .await_filed(&mut session, &filed, PARK, pending())
            .await;
        assert!(matches!(result, CallAnswer::Store(StoreError::Write(_))));
        assert!(!desk.raised(ASK).unwrap().applied);
        feed(&service, vec![answer.clone()]);
        service.then(wire::CONSENT_GET, Reply::Result(answer.clone()));
        assert_eq!(
            settle
                .drain_before_lookup(&drain, &desk, &live, None)
                .await
                .unwrap()
                .acked,
            None
        );
        assert!(seen.lock().unwrap().is_empty());
        assert!(!home.path().exists());
    }
    store.grants.storage_mut().fault = None;
    let settle = TurnOnSettlement {
        grants: &store,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&resolve),
        choices: &choices,
        publish: &publish,
        catalog: None,
    };
    feed(&service, vec![answer.clone()]);
    service
        .then(wire::CONSENT_GET, Reply::Result(answer))
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    assert_eq!(
        settle
            .drain_before_lookup(&drain, &desk, &live, None)
            .await
            .unwrap()
            .acked,
        Some(1)
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(snapshot(&home.store(Some(MACHINE))).row.is_some());
}

#[tokio::test]
async fn restart_refuses_rejoin_and_removal_drops_pending_only_offer() {
    for restart in [false, true] {
        let home = DataHome::new();
        let store = home.store(Some(MACHINE));
        let service = cingulate();
        let registry = Arc::new(Registry::default());
        let desk = ConsentDesk::with_store(Arc::new(service.clone()), registry.clone());
        let live = live("first");
        let package = package();
        let offered = offer(&package, &["a"]).await;
        let version = AbilityVersion::from_package(&package);
        service.then(wire::CONSENT_REQUEST, raised(ASK));
        {
            let mut session = desk.session(&live).await.unwrap();
            file(&store, &mut session, &package, offered.clone()).await;
        }
        let (desk, store) = if restart {
            store.revoke(AGENT, ABILITY).unwrap();
            (
                ConsentDesk::with_store(Arc::new(service.clone()), registry.clone()),
                home.store(Some(MACHINE)),
            )
        } else {
            let missing = store
                .resolve_named(
                    AGENT,
                    ABILITY,
                    uninstalled::<()>,
                    |_| BTreeSet::new(),
                    |_| panic!("no row to remove"),
                )
                .unwrap();
            assert_eq!(
                missing,
                NamedResolution::Missing(MissingAbility::NotInstalled)
            );
            (desk, store)
        };
        let mut session = desk.session(&live).await.unwrap();
        service.then(wire::CONSENT_REQUEST, raised(ASK));
        assert!(matches!(
            store
                .file_turn_on(&mut session, &package, offered.clone(), None)
                .await,
            Err(FilingError::Desk(Ending::NoCard(NoCard::AbilityCardBusy)))
        ));
        let settle = TurnOnSettlement {
            grants: &store,
            resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
                Lookup::Available(version.clone())
            }),
            choices: &Sources::default(),
            publish: &|_| panic!("no live offer"),
            catalog: None,
        };
        feed(&service, vec![allow(&offered, first(&offered))]);
        service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
        let report = settle
            .drain_before_lookup(&ConsentDrain::default(), &desk, &live, None)
            .await
            .unwrap();
        assert_eq!(report.without_effect, [ASK]);
        assert_eq!(report.acked, Some(1));
        assert!(snapshot(&store).row.is_none());
    }
}

#[tokio::test]
async fn answering_a_recovered_card_for_a_retired_ability_does_not_grant_anything() {
    let retired = cerebellum_ability::package::MAIL_ADDRESS;
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    let service = cingulate();
    let live = live("first");
    let registry = Arc::new(Registry::default());
    registry
        .save(&[RaisedCard {
            kind: CardKind::AbilityTurnOn,
            subject: crate::cingulate_client::subject::ability_turn_on(
                AGENT,
                retired,
                "sha256:example",
                true,
            ),
            ..login(ASK, &live)
        }])
        .unwrap();
    let desk = ConsentDesk::with_store(Arc::new(service.clone()), registry);
    feed(
        &service,
        vec![
            json!({"elicitation_id": ASK, "state": "answered", "answered_choice_id": "allow", "picks": ["one@example.invalid"]}),
        ],
    );
    service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let report = TurnOnSettlement {
        grants: &store,
        resolve: OfferLookup::Fixture(&|_| panic!("a recovered card does not provide an offer")),
        choices: &Sources::default(),
        publish: &|_| panic!("a retired ability cannot change grants"),
        catalog: None,
    }
    .drain_before_lookup(&ConsentDrain::default(), &desk, &live, None)
    .await
    .unwrap();
    assert_eq!(report.without_effect, [ASK]);
    assert_eq!(report.acked, Some(1));
    assert!(report.applied.is_empty());
    assert!(store.snapshot(AGENT, retired).unwrap().row.is_none());
    assert!(!home.path().exists());
    assert!(!format!("{:?}", service.calls()).contains("one@example.invalid"));
}

#[tokio::test(start_paused = true)]
async fn unanswered_and_settled_offers_expire_on_separate_clocks() {
    let home = DataHome::new();
    let store = home.store(None);
    let service = cingulate();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let live = live("first");
    let mut session = desk.session(&live).await.unwrap();
    let package = package();
    let offered = offer(&package, &["a"]).await;
    let version = AbilityVersion::from_package(&package);
    let settle = TurnOnSettlement {
        grants: &store,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
            Lookup::Available(version.clone())
        }),
        choices: &sources(&["a"]),
        publish: &|_| {},
        catalog: None,
    };
    service
        .then(wire::CONSENT_REQUEST, raised(ASK))
        .then(wire::CONSENT_REQUEST, raised("el_unanswered"));
    let filed = file(&store, &mut session, &package, offered.clone()).await;
    file(&store, &mut session, &package, offered.clone()).await;
    tokio::time::advance(Duration::from_secs(29 * 60)).await;
    service.then(
        wire::CONSENT_AWAIT,
        Reply::Result(allow(&offered, first(&offered))),
    );
    assert!(matches!(
        settle
            .await_filed(&mut session, &filed, PARK, pending())
            .await,
        CallAnswer::Covered { .. }
    ));
    tokio::time::advance(Duration::from_secs(60)).await;
    service
        .then(wire::CONSENT_REQUEST, raised(ASK))
        .then(wire::CONSENT_REQUEST, raised("el_unanswered"));
    assert!(Arc::ptr_eq(
        &file(&store, &mut session, &package, offered.clone())
            .await
            .offered,
        &filed.offered
    ));
    assert!(matches!(
        store
            .file_turn_on(&mut session, &package, offered.clone(), None)
            .await,
        Err(FilingError::Desk(Ending::NoCard(NoCard::AbilityCardBusy)))
    ));
    tokio::time::advance(Duration::from_secs(29 * 60)).await;
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    assert!(matches!(
        store
            .file_turn_on(&mut session, &package, offered, None)
            .await,
        Err(FilingError::Desk(Ending::NoCard(NoCard::AbilityCardBusy)))
    ));
}

#[tokio::test]
async fn an_exclusive_option_must_be_the_only_pick_in_its_section() {
    let reach = crate::ability_grants::Reach {
        app_commands: vec![],
        apps: vec![],
        sites: vec![],
        stores: vec![Token::Messages.as_str().into()],
    };
    let choice = |id: &str, label: &str| ScopeChoice {
        id: id.into(),
        label: label.into(),
        account: None,
        kind: None,
        detail: None,
    };
    let offered = card_picks::build(
        &reach,
        Platform::MacOs,
        Surface::Settings,
        |_| None,
        |_| {
            ready(Ok(vec![
                choice("p:bob", "Bob"),
                choice("all", "All chats"),
                choice("p:ada", "Ada"),
            ]))
        },
    )
    .await
    .unwrap();
    let section = &offered.card_picks.sections[0];
    let [all, ada, bob] = [0, 1, 2].map(|index| section.options[index].id.clone());
    assert_eq!(section.exclusive, std::slice::from_ref(&all));
    let pick = |ids: &[&String]| {
        let ids = ids.iter().map(|id| (*id).clone()).collect();
        map_picks(&offered, &[("conversation".to_owned(), ids)].into())
            .map(|picks| picks.stores[Token::Messages.as_str()].clone())
    };
    assert_eq!(pick(&[&all]), Ok(vec!["all".to_owned()]));
    assert_eq!(
        pick(&[&ada, &bob]),
        Ok(vec!["p:ada".to_owned(), "p:bob".to_owned()])
    );
    for conflict in [vec![&all, &ada], vec![&bob, &all], vec![&ada, &all, &bob]] {
        assert_eq!(pick(&conflict), Err(Settlement::ExclusiveConflict));
    }
    // An id the offer never made stays a plain refusal.
    let unknown = "not-offered".to_owned();
    assert_eq!(pick(&[&all, &unknown]), Err(Settlement::NotOffered));
    // Settling a card names the reason with the same word.
    assert_eq!(
        CallAnswer::Denied(Some(Settlement::ExclusiveConflict)).denial_reply(),
        Some(json!({"outcome":"consent_denied","grant":"ability",
            "detail":{"reason":"exclusive_conflict"}}))
    );
}

/// What the Messages source lists for the settings page.
fn messages_listing() -> Vec<ScopeChoice> {
    [
        ("all", "All chats", None),
        ("h:ada@example.com", "Ada", Some("ada@example.com")),
    ]
    .map(|(id, label, detail)| ScopeChoice {
        id: id.into(),
        label: label.into(),
        account: None,
        kind: None,
        detail: detail.map(str::to_owned),
    })
    .into()
}

async fn messages_offer(version: &AbilityVersion, surface: Surface) -> OfferedPicks {
    card_picks::build(
        &version.reach,
        Platform::MacOs,
        surface,
        |_| None,
        |_| ready(Ok(messages_listing())),
    )
    .await
    .unwrap()
}

struct MessagesReady;
impl FreshChoices for MessagesReady {
    fn list(&self, token: Token) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>> {
        assert_eq!(token, Token::Messages);
        Box::pin(ready(Ok(vec![card_text::covering_choice("all")])))
    }
}

/// Answering the card with "All chats" saves what the settings page saves for
/// "All chats", whether or not the Fonso had an earlier Messages grant. The
/// card itself says nothing about a saved grant and preselects nothing.
#[tokio::test]
async fn a_messages_card_answer_settles_to_the_settings_grant_of_all_chats() {
    let package = parse_builtin(builtin_manifest(Token::Messages)).unwrap();
    let version = AbilityVersion::from_package(&package);
    let settings = messages_offer(&version, Surface::Settings).await;
    let card = messages_offer(&version, Surface::Card).await;
    let all = settings.card_picks.sections[0].options[0].id.clone();
    let selections = json!({"conversation": [all]});
    let settings_picks = map_picks(
        &settings,
        &serde_json::from_value(selections.clone()).unwrap(),
    )
    .unwrap();

    for earlier in [false, true] {
        let home = DataHome::new();
        if earlier {
            // An earlier macOS build saved chat ids; this one is literally `all`.
            let row = GrantRow {
                agent_id: AGENT.into(),
                ability: version.ability.clone(),
                reach: version.reach.clone(),
                reach_digest: version.reach_digest.clone(),
                acts_allowed: version.acts,
                picks: settings_picks.clone(),
                granted_at_ms: 1,
                machine_uuid: Some(MACHINE.into()),
            };
            home.seed(&serde_json::to_vec(&json!({"format": 1, "rows": [row]})).unwrap());
        }
        let store = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
        let covered =
            |row: Option<GrantRow>| row.is_some_and(|row| row.covers(&version.reach, version.acts));
        assert!(!covered(
            store.snapshot(AGENT, &version.ability).unwrap().row
        ));
        let service = cingulate();
        let desk = ConsentDesk::new(Arc::new(service.clone()));
        let live = live("first");
        let mut session = desk.session(&live).await.unwrap();
        service.then(wire::CONSENT_REQUEST, raised(ASK));
        let filed = file(&store, &mut session, &package, card.clone()).await;
        assert_eq!(*filed.offered, card, "a saved grant changes no card");
        service.then(
            wire::CONSENT_AWAIT,
            Reply::Result(allow(&card, selections.clone())),
        );
        let settle = TurnOnSettlement {
            grants: &store,
            resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
                Lookup::Available(version.clone())
            }),
            choices: &MessagesReady,
            publish: &|_| {},
            catalog: None,
        };
        let CallAnswer::Covered { row, .. } = settle
            .await_filed(&mut session, &filed, PARK, pending())
            .await
        else {
            panic!("expected a grant")
        };
        assert_eq!(row.picks, settings_picks);
        assert_eq!(row.picks.stores["cap/messages.read@1"], ["all"]);
        assert_eq!(row.reach, version.reach);
        assert_eq!(row.reach_digest, version.reach_digest);
    }
}

/// The two offers share option ids, so only the digest tells an answer to one
/// from an answer to the other. An answer to the settings offer, or one that
/// picks someone the card never listed, grants nothing.
#[tokio::test]
async fn a_messages_card_refuses_an_answer_made_for_the_settings_offer() {
    let package = parse_builtin(builtin_manifest(Token::Messages)).unwrap();
    let version = AbilityVersion::from_package(&package);
    let settings = messages_offer(&version, Surface::Settings).await;
    let card = messages_offer(&version, Surface::Card).await;
    assert_ne!(settings.picks_digest, card.picks_digest);
    let id = |index: usize| settings.card_picks.sections[0].options[index].id.clone();
    for (answered, picks) in [
        (&settings, json!([id(0)])),
        (&card, json!([id(1)])),
        (&card, json!([id(0), id(1)])),
        (&card, json!([])),
    ] {
        let home = DataHome::new();
        let store = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
        let service = cingulate();
        let desk = ConsentDesk::new(Arc::new(service.clone()));
        let live = live("first");
        let mut session = desk.session(&live).await.unwrap();
        service.then(wire::CONSENT_REQUEST, raised(ASK));
        let filed = file(&store, &mut session, &package, card.clone()).await;
        service.then(
            wire::CONSENT_AWAIT,
            Reply::Result(allow(answered, json!({"conversation": picks}))),
        );
        let settle = TurnOnSettlement {
            grants: &store,
            resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
                Lookup::Available(version.clone())
            }),
            choices: &MessagesReady,
            publish: &|_| panic!("nothing is granted"),
            catalog: None,
        };
        let answer = settle
            .await_filed(&mut session, &filed, PARK, pending())
            .await;
        assert_eq!(
            answer.denial_reply().unwrap()["detail"]["reason"],
            "not_offered",
            "{picks}"
        );
        assert!(store
            .snapshot(AGENT, &version.ability)
            .unwrap()
            .row
            .is_none());
    }
}
