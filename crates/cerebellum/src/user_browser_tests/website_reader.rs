use super::*;
use crate::agent_grants::{
    AgentGrant, AgentGrantStorage, AgentGrantStoreError, AgentGrantStoreState, AgentGrants,
    BrowserTarget, ClassificationUpgrade, GrantDemand, GrantHolder, GrantSubject,
    InMemoryAgentGrantStorage, LegacyGrantSource,
};
use crate::browser_standing_grants::ManualWallClock;
use crate::cingulate_client::desk::{
    AppliedWebsite, CardLifecycle, ConsentDesk, RegistryStore, UserBrowserGrant, WebsiteEffect,
    WebsiteScope,
};
use crate::website_access::WebsiteAccessOffer::{self, Browse, Edit, Full};

mod elapsed_only;
mod image_permission;

const MINUTE: u64 = 60_000;
pub(super) const T: u64 = 120 * MINUTE;
const SITE: &str = "allow_30m";
const ALWAYS: &str = "allow_origin_always";
const PUBLIC: &str = "allow_all_sites_30m";
const PUBLIC_ALWAYS: &str = "allow_all_sites_always";
pub(super) const ORIGIN: &str = "https://example.com";

pub(super) fn saved_card(
    id: &str,
    origin: &str,
    offer: WebsiteAccessOffer,
    ids: &[&str],
) -> RaisedCard {
    let terms = crate::permission_cards::website_subject::WebsiteGrantTerms {
        severity: offer.severity(),
        hazards: offer.hazards().iter().copied().collect(),
    };
    let grant_ids: Vec<String> = ids.iter().map(|id| (*id).into()).collect();
    let subject = crate::permission_cards::website_subject::encode(
        &subject::user_browser_site(origin),
        grant_ids.clone(),
        terms.clone(),
        true,
    )
    .unwrap();
    RaisedCard {
        elicitation_id: id.into(),
        session: this_session(),
        kind: CardKind::UserBrowserSite,
        subject,
        grant_ids,
        decline_id: SITE_DENY.into(),
        next_steps: Default::default(),
        applied: false,
        lifecycle: CardLifecycle {
            agent_id: Some("test-project".into()),
            deferred_use: true,
            user_browser_grant: Some(UserBrowserGrant {
                holder: GrantHolder::Head {
                    agent_id: "test-project".into(),
                },
                origin: origin.into(),
                severity: terms.severity,
                hazards: terms.hazards,
                first_insert_choices: Vec::new(),
            }),
            raised_at_ms: Some(T - 1),
            ..Default::default()
        },
    }
}

pub(super) fn answer(id: &str, choice: &str, time: Option<u64>) -> Value {
    let mut record = json!({"elicitation_id":id,"state":"answered","answered_choice_id":choice});
    if let Some(time) = time {
        record["answered_at_ms"] = json!(time);
    }
    record
}

/// A pre-offer card stored the requested actions in its subject and the
/// actual grant ceiling in the answer intent.
pub(super) fn legacy_card(
    id: &str,
    origin: &str,
    demand: Severity,
    hazards: BTreeSet<HazardClass>,
    ids: &[&str],
) -> RaisedCard {
    let mut card = saved_card(id, origin, Edit, ids);
    card.subject = crate::permission_cards::website_subject::chrome_demand(
        origin,
        demand,
        &hazards,
        &card.grant_ids,
        true,
    )
    .unwrap();
    let intent = card.lifecycle.user_browser_grant.as_mut().unwrap();
    intent.severity = Severity::new(
        crate::permission_cards::site_grant_tier(demand.tier),
        demand.credential,
        demand.financial,
    );
    intent.hazards = hazards;
    card
}

/// [`answer`] as accepted on this computer now: the record also reports the
/// suspend-inclusive clock that `store` reads, as the computer that raised the
/// card stamps it when the person's answer arrives.
pub(super) fn answer_accepted(
    store: &AgentGrants,
    id: &str,
    choice: &str,
    time: Option<u64>,
) -> Value {
    let mut record = answer(id, choice, time);
    record["answered_uptime_ms"] = json!(store.accepted_uptime_ms().unwrap());
    record
}

pub(super) fn recovered(store: &Arc<AgentGrants>, cards: &[RaisedCard]) -> Fixture {
    let fixture = Fixture::with_saved_cards(None, Some(store.clone()), true, cards);
    fixture.state.lock().unwrap().top_level_only = true;
    fixture
}

pub(super) async fn detach_offers(
    store: &Arc<AgentGrants>,
    cards: &[RaisedCard],
    script: Option<&Arc<ScriptedCingulate>>,
) -> Fixture {
    let existing: Vec<_> = cards
        .iter()
        .filter(|card| {
            card.kind != CardKind::UserBrowserSite
                || card.applied
                || card.lifecycle.user_browser_grant.is_none()
        })
        .cloned()
        .collect();
    let raising = Fixture::with_saved_cards(
        script.map(|script| Arc::new(script.clone()) as Arc<dyn CingulateOpener>),
        Some(store.clone()),
        true,
        &existing,
    );
    raising.state.lock().unwrap().top_level_only = true;
    raising.separate_head(2);
    let desk = &raising.planes.consent;
    for offered in cards
        .iter()
        .filter(|card| card.kind == CardKind::UserBrowserSite && !card.applied)
    {
        let Some(intent) = &offered.lifecycle.user_browser_grant else {
            continue;
        };
        let id = &offered.elicitation_id;
        let channel = if offered.session == this_session() {
            1
        } else {
            2
        };
        if let Some(script) = script {
            script
                .then(
                    wire::CONSENT_REQUEST,
                    Reply::Result(json!({"elicitation_id":id})),
                )
                .then(wire::CONSENT_DETACH, Reply::Result(detached(id)));
        } else {
            *raising.site.next_id.lock().unwrap() = Some(id.clone());
        }
        crate::computer_grants::tests::with_live(async {
            let facts = raising.planes.routes.get(channel, 1).unwrap();
            let live =
                crate::browser_consent::live(&facts, &raising.planes.routes, channel, 1).unwrap();
            assert_eq!(live.session(), &offered.session);
            let mut session = desk.session(&live).await.unwrap();
            let lock = desk.settlement_lock(live.session());
            let _settlement = lock.lock().await;
            let observation = desk
                .begin_website_raise(
                    live.session(),
                    &offered.subject,
                    &offered.grant_ids,
                    intent,
                    store,
                )
                .unwrap();
            // Recreate the saved choices, not today's menu. Some older cards
            // offered a single answer that a current menu never offers alone.
            let mut options = offered
                .grant_ids
                .iter()
                .map(|id| json!({"id": id, "label": id, "effect": "grant"}))
                .collect::<Vec<_>>();
            options.push(json!({"id": offered.decline_id, "label": "Deny", "effect": "decline"}));
            let body = json!({"params": {
                "kind": "consent", "target": {"kind": "site", "label": intent.origin},
                "scope": {"browser": "user", "origins": [&intent.origin],
                    "severity_tier": intent.severity.tier, "hazards": intent.hazards},
                "options": options, "default": offered.decline_id, "on_expiry": "deny"
            }});
            let request = crate::cingulate_client::card::GrantCardRequest::user_browser_site(
                &body,
                crate::user_browser::CONSENT_DEADLINE,
                None,
                None,
            )
            .unwrap();
            assert_eq!(request.grant_ids, offered.grant_ids);
            assert_eq!(request.decline_id, offered.decline_id);
            assert_eq!(request.next_steps, offered.next_steps);
            let request_id = session
                .raise_grant(request, &offered.subject, store, false)
                .await
                .unwrap();
            assert_eq!(&request_id, id);
            let registered = observation
                .register(&desk.raised(id).unwrap(), store)
                .unwrap();
            let Detach::Detached(reply) = session.detach(id).await.unwrap() else {
                panic!("the scripted card did not detach");
            };
            desk.record_website_detach(&registered, &reply).unwrap();
        })
        .await;
    }
    raising
}

pub(crate) fn saved_registry(fixture: &Fixture) -> Vec<RaisedCard> {
    FileRegistryStore::new(fixture.registry.join("registry.json"))
        .load()
        .unwrap()
}

pub(crate) fn require_connected_peers(fixture: &Fixture) {
    fixture
        .planes
        .user_browser
        .target()
        .strict_document_peers
        .store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The module was stopped, with an answer that nobody had read. Then the person removed a
/// site. The first call after the start comes before the queue with the removal was read.
#[tokio::test]
async fn a_removal_that_still_waits_beats_an_older_answer_that_a_call_reads_first() {
    let (store, clock) = store_at(T - 1);
    let site = AgentGrant {
        id: String::new(),
        holder: GrantHolder::Head {
            agent_id: "test-project".into(),
        },
        subject: GrantSubject::Domain("example.com".into()),
        browser_target: Some(BrowserTarget::UserBrowser),
        machine_uuid: "test-machine".into(),
        granted_at_ms: T - 1,
        expires_at_ms: None,
        card_ref: Some("el_site".into()),
        max_level: 2,
        hazards: vec![],
        team_id: None,
        designated_requirement: None,
    };
    let id = store.upsert(site, store.now_ms()).unwrap();
    let offer = saved_card("el_public", ORIGIN, Edit, &[ALWAYS, PUBLIC_ALWAYS]);
    let saved = persisted_after_detach(&store, &[offer]).await;
    clock.advance_ms(MINUTE);
    let answered = answer_accepted(&store, "el_public", PUBLIC_ALWAYS, Some(T));
    clock.advance_ms(MINUTE);
    let asked_ms = store.now_ms();

    let fixture = recovered(&store, &saved);
    store.revoke_drain.begin();
    clock.advance_ms(MINUTE);
    drain(&fixture, vec![answered.clone()]).await;
    let [only] = rows(&store).try_into().unwrap();
    assert_eq!(only.id, id);
    let card = fixture.planes.consent.raised("el_public").unwrap();
    assert!(!card.applied, "the answer stays for the next call");

    let removed =
        crate::permissions::revoke_without_device_check(&fixture.planes, &id, Some(asked_ms));
    removed.await.unwrap();
    crate::grant_revokes::tests::read_empty_queue(&store).await;
    drain(&fixture, vec![answered]).await;
    assert!(rows(&store).is_empty());
}

fn effect(fixture: &Fixture, id: &str) -> Option<WebsiteEffect> {
    let path = fixture.registry.join("registry.json");
    let live = fixture
        .planes
        .consent
        .raised(id)
        .unwrap()
        .lifecycle
        .website_effect;
    let saved = saved_registry(fixture)
        .into_iter()
        .find(|card| card.elicitation_id == id)
        .unwrap()
        .lifecycle
        .website_effect;
    let reopened = ConsentDesk::with_store(
        Arc::new(ScriptedCingulate::new()),
        Arc::new(FileRegistryStore::new(path)),
    )
    .raised(id)
    .unwrap()
    .lifecycle
    .website_effect;
    assert_eq!(saved, live, "saved bytes differ from the live desk");
    assert_eq!(
        reopened, live,
        "a re-opened desk differs from the live desk"
    );
    live
}

fn applied(
    scope: WebsiteScope,
    ceiling: u8,
    hazards: &[authorization::HazardClass],
    started_at_ms: u64,
    expires: Option<u64>,
) -> Option<WebsiteEffect> {
    Some(WebsiteEffect::Applied(AppliedWebsite {
        target: BrowserTarget::UserBrowser,
        scopes: vec![scope],
        ceiling,
        hazards: hazards.iter().copied().collect(),
        started_at_ms,
        expires_no_later_than_ms: expires,
    }))
}

#[tokio::test]
async fn only_the_new_reader_sees_the_intent_to_apply_a_detached_site_answer() {
    let (store, _) = store_at(T - 1);
    let card = saved_card(
        "el_compat",
        ORIGIN,
        WebsiteAccessOffer::Edit,
        &[SITE, ALWAYS],
    );
    let fixture = detach_offers(&store, &[card], None).await;
    let path = fixture.registry.join("registry.json");
    let file = FileRegistryStore::new(path.clone());
    let mut raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let [saved] = file.load().unwrap().try_into().unwrap();
    assert!(saved.lifecycle.user_browser_detached);
    let intent = saved.lifecycle.user_browser_grant.as_ref().unwrap();
    assert_eq!(intent.origin, ORIGIN);
    assert_eq!(intent.first_insert_choices.len(), 2);

    // Older builds look for user_browser_grant without checking which
    // sites the person saw next to the selected option.
    let lifecycle = &mut raw["cards"][0]["lifecycle"];
    assert!(lifecycle.get("user_browser_grant").is_none());
    let terms = lifecycle.get("website_intent").unwrap().clone();
    assert_eq!(terms, serde_json::to_value(intent).unwrap());

    // Either spelling alone is readable. Neither takes priority if both
    // are present, including when their contents are identical.
    lifecycle["user_browser_grant"] = terms;
    std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
    assert!(file.load().unwrap_err().contains("duplicate field"));
    raw["cards"][0]["lifecycle"]
        .as_object_mut()
        .unwrap()
        .remove("website_intent");
    std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(file.load().unwrap(), [saved]);
}

async fn persisted_after_detach(store: &Arc<AgentGrants>, cards: &[RaisedCard]) -> Vec<RaisedCard> {
    saved_registry(&detach_offers(store, cards, None).await)
}

fn rows(store: &AgentGrants) -> Vec<AgentGrant> {
    store.live_rows(None, store.now_ms()).unwrap()
}

pub(super) fn store_at(time: u64) -> (Arc<AgentGrants>, Arc<ManualWallClock>) {
    let clock = Arc::new(ManualWallClock::at(time));
    (
        Arc::new(
            AgentGrants::in_memory(Some("test-machine".into()))
                .with_clock(clock.clone())
                .with_test_website_clock(),
        ),
        clock,
    )
}

/// [`store_at`], also returning the elapsed clock its temporary website
/// leases run on. Only that clock ends them.
pub(super) fn timed_store_at(
    time: u64,
) -> (
    Arc<AgentGrants>,
    Arc<ManualWallClock>,
    Arc<crate::agent_grants::TestWebsiteClock>,
) {
    let clock = Arc::new(ManualWallClock::at(time));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into()))
            .with_clock(clock.clone())
            .with_fixture_clock(uptime.clone()),
    );
    (store, clock, uptime)
}

fn open_recovery_store(
    storage: &Arc<InMemoryAgentGrantStorage>,
    clock: &Arc<ManualWallClock>,
) -> Arc<AgentGrants> {
    struct Empty;
    impl LegacyGrantSource for Empty {
        fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
            Ok(AgentGrantStoreState::default())
        }
    }
    Arc::new(
        AgentGrants::open(storage.clone(), &Empty, Some("test-machine".into()))
            .with_clock(clock.clone())
            .with_test_website_clock(),
    )
}

pub(super) async fn drain(fixture: &Fixture, records: Vec<Value>) {
    fixture.site.answers.lock().unwrap().extend(records);
    crate::computer_grants_wire_tests::drain_call(&fixture.planes, 1, 1).await;
}

fn type_message(tab: &str, snapshot: &Value) -> Value {
    json!({"browser":"user","action":"type","tab":tab,"ref":reference(snapshot,"Message"),
        "text":"sample","clear_first":true})
}

#[tokio::test]
async fn held_browse_to_edit_approval_inserts_text_once_without_refreshing_the_card() {
    let (store, clock) = store_at(T + 2);
    let earlier = earlier_browse_receipt(&store).await;
    let [before] = rows(&store).try_into().unwrap();
    let fixture = recovered(&store, &earlier);
    let tab = fixture.claim(1).await;
    let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert!(cards.is_empty());
    let args = type_message(&tab, &snapshot);
    let (denied, _) = fixture.call(1, args.clone(), "deny").await;
    assert_eq!(denied["reason"], "consent_declined", "{denied}");
    assert!(fixture.state.lock().unwrap().inputs.is_empty());

    *fixture.site.clock.lock().unwrap() = Some(clock);
    let (allowed, cards) = fixture.call(1, args, SITE).await;
    assert_eq!(allowed["outcome"], "ok", "{allowed}");
    assert_eq!(allowed["input_dispatched"], true, "{allowed}");
    assert_eq!(cards.len(), 1);
    assert_eq!(text_posts(&fixture), 1);
    let [after] = rows(&store).try_into().unwrap();
    assert_eq!(after.id, before.id);
    assert_ne!(after.card_ref, before.card_ref);
    assert_eq!(after.expires_at_ms, Some(after.granted_at_ms + 30 * MINUTE));
    assert_eq!(
        effect(&fixture, after.card_ref.as_deref().unwrap()),
        applied(
            WebsiteScope::Origin(ORIGIN.into()),
            3,
            &[],
            T + 3,
            Some(T + 3 + 30 * MINUTE)
        ),
    );
}

#[tokio::test]
async fn an_in_call_decline_records_that_nothing_was_applied() {
    let (store, clock) = store_at(T);
    let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
    *fixture.site.clock.lock().unwrap() = Some(clock);
    let tab = fixture.claim(1).await;
    let (reply, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(reply["reason"], "consent_declined", "{reply}");
    assert_eq!(cards.len(), 1);
    assert!(rows(&store).is_empty());
    assert_eq!(
        effect(&fixture, "el_site_1"),
        Some(WebsiteEffect::NotApplied)
    );
}

#[tokio::test]
async fn a_drained_answer_records_its_effect_once_across_replay() {
    const PORT: &str = "https://example.com:8443";
    let settled_at = T + 2;
    let timed = Some(settled_at + 30 * MINUTE);
    let cases = [
        (
            ORIGIN,
            Full,
            SITE,
            false,
            applied(
                WebsiteScope::Origin(ORIGIN.into()),
                4,
                &authorization::HazardClass::ALL,
                settled_at,
                timed,
            ),
        ),
        (
            ORIGIN,
            Full,
            PUBLIC,
            false,
            applied(WebsiteScope::AllPublicSites, 3, &[], settled_at, timed),
        ),
        (
            ORIGIN,
            Full,
            PUBLIC_ALWAYS,
            false,
            applied(WebsiteScope::AllPublicSites, 3, &[], T, None),
        ),
        (
            ORIGIN,
            Edit,
            ALWAYS,
            false,
            applied(WebsiteScope::Domain("example.com".into()), 3, &[], T, None),
        ),
        (
            PORT,
            Browse,
            ALWAYS,
            false,
            applied(WebsiteScope::Origin(PORT.into()), 2, &[], T, None),
        ),
        (ORIGIN, Edit, SITE, true, Some(WebsiteEffect::NotApplied)),
        (
            ORIGIN,
            Edit,
            SITE_DENY,
            false,
            Some(WebsiteEffect::NotApplied),
        ),
    ];
    for (origin, offer, choice, late, expected) in cases {
        let clock = Arc::new(ManualWallClock::at(T + 2));
        let uptime = crate::agent_grants::TestWebsiteClock::new();
        let store = Arc::new(
            AgentGrants::in_memory(Some("test-machine".into()))
                .with_clock(clock.clone())
                .with_fixture_clock(uptime.clone()),
        );
        let granted = if choice == SITE_DENY { SITE } else { choice };
        let card = saved_card("el_receipt", origin, offer, &[granted]);
        let fixture = detach_offers(&store, &[card], None).await;
        assert_eq!(
            effect(&fixture, "el_receipt"),
            None,
            "a pending card has no effect"
        );
        let answer = answer_accepted(&store, "el_receipt", choice, Some(T));
        if late {
            // Answered in time but read after its 30 elapsed minutes ended.
            clock.advance_ms(31 * MINUTE);
            uptime.advance_ms(31 * MINUTE);
        }
        drain(&fixture, vec![answer.clone()]).await;
        let installed = rows(&store);
        if let Some(WebsiteEffect::Applied(want)) = &expected {
            let [row] = installed.as_slice() else {
                panic!("{choice}: {installed:?}")
            };
            assert_eq!(row.max_level, want.ceiling, "{choice}");
            assert_eq!(row.granted_at_ms, want.started_at_ms, "{choice}");
            assert_eq!(row.expires_at_ms, want.expires_no_later_than_ms, "{choice}");
        } else {
            assert!(installed.is_empty(), "{choice}: {installed:?}");
        }
        assert_eq!(
            effect(&fixture, "el_receipt"),
            expected,
            "{choice} late={late}"
        );

        let commands = fixture.state.lock().unwrap().commands.len();
        drain(&fixture, vec![answer]).await;
        assert_eq!(rows(&store), installed);
        assert_eq!(effect(&fixture, "el_receipt"), expected);
        assert_eq!(fixture.state.lock().unwrap().commands.len(), commands);
    }
}

#[tokio::test]
async fn public_browse_and_named_site_edit_remain_independent() {
    const OTHER: &str = "https://example.org";
    let clock = Arc::new(ManualWallClock::at(T + 2));
    let durable = Arc::new(InMemoryAgentGrantStorage::default());
    let store = open_recovery_store(&durable, &clock);
    let offer = saved_card(
        "el_public_browse",
        ORIGIN,
        WebsiteAccessOffer::Browse,
        &[PUBLIC],
    );
    let fixture = detach_offers(&store, &[offer], None).await;
    drain(
        &fixture,
        vec![answer_accepted(&store, "el_public_browse", PUBLIC, Some(T))],
    )
    .await;
    let [browse] = rows(&store).try_into().unwrap();
    assert_eq!(browse.max_level, authorization::COMPOSE);
    assert_eq!(browse.subject, GrantSubject::AllSites);
    fixture
        .planes
        .approvals
        .write()
        .unwrap()
        .user_browser_all_sites = true;
    {
        let mut features = fixture.site.features.lock().unwrap();
        features.option_group = true;
        features.card_picks = true;
    }
    *fixture.site.clock.lock().unwrap() = Some(clock);
    fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
    let tab = fixture.claim(1).await;
    let (page, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(page["outcome"], "ok", "{page}");
    assert!(
        cards.is_empty(),
        "the public Browse row funds the initial read"
    );
    assert!(fixture.state.lock().unwrap().inputs.is_empty());

    *fixture.site.next_id.lock().unwrap() = Some("el_named_edit".into());
    let (edited, cards) = fixture.call(1, type_message(&tab, &page), SITE).await;
    assert_eq!(edited["outcome"], "ok", "{edited}");
    assert_eq!(edited["input_dispatched"], true, "{edited}");
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["facts"][1], json!({"label":"Site","value":ORIGIN}));
    {
        let mut state = fixture.state.lock().unwrap();
        assert_eq!(state.inputs, CHECKED_TYPING);
        assert_eq!(state.typed_value, "sample");
        let edits = state
            .commands
            .iter()
            .flat_map(|plan| {
                plan["commands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(move |step| (plan, step))
            })
            .filter(|(_, step)| step["method"] == edit_text::METHOD)
            .collect::<Vec<_>>();
        let [(plan, step)] = edits[..] else {
            panic!("one edit: {edits:?}");
        };
        assert_eq!(plan["tab"], tab);
        assert_eq!(step["params"]["text"], "sample");
        let document = state.tabs.get_mut(&tab).unwrap();
        assert_eq!(document.url, format!("{ORIGIN}/"));
        document.url = format!("{OTHER}/");
        document.loader += 1;
        state.main_peer = Some("1.1.1.1");
    }

    let (page, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(page["outcome"], "ok", "{page}");
    assert!(cards.is_empty(), "the public Browse row still funds reads");
    let before_denial = fixture.state.lock().unwrap().commands.len();
    let (refused, cards) = fixture.call(1, type_message(&tab, &page), "deny").await;
    assert_eq!(refused["reason"], "consent_declined", "{refused}");
    assert_eq!(refused["input_dispatched"], false, "{refused}");
    assert_eq!(cards.len(), 1, "the other origin needs its own Edit grant");
    assert_eq!(cards[0]["facts"][1], json!({"label":"Site","value":OTHER}));
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.inputs, CHECKED_TYPING);
    assert!(!state.commands[before_denial..]
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .any(|step| step["method"]
            .as_str()
            .is_some_and(|method| method.starts_with("Input.") || method == "DOM.focus")));
    drop(state);

    // Both answers are temporary, so they stay only in memory.
    assert_eq!(durable.load().unwrap().unwrap().grants, Vec::new());
    let current = rows(&store);
    assert_eq!(current.len(), 2);
    assert!(current.contains(&browse), "the Browse row was not replaced");
    let edit = current.iter().find(|row| row.id != browse.id).unwrap();
    for (row, scope, level, card, granted) in [
        (
            &browse,
            GrantSubject::AllSites,
            authorization::COMPOSE,
            "el_public_browse",
            T + 2,
        ),
        (
            edit,
            GrantSubject::Origin(ORIGIN.into()),
            authorization::MUTATE_REVERSIBLE,
            "el_named_edit",
            T + 3,
        ),
    ] {
        assert_eq!(row.subject, scope);
        assert_eq!(row.max_level, level);
        assert!(row.hazards.is_empty());
        assert_eq!(row.card_ref.as_deref(), Some(card));
        assert_eq!(row.granted_at_ms, granted);
        assert_eq!(row.expires_at_ms, Some(granted + 30 * MINUTE));
        assert_eq!(
            row.holder,
            GrantHolder::Head {
                agent_id: "test-project".into()
            }
        );
        assert_eq!(row.browser_target, Some(BrowserTarget::UserBrowser));
        assert_eq!(row.machine_uuid, "test-machine");
        assert_eq!(row.team_id, None);
        assert_eq!(row.designated_requirement, None);
    }
}

#[tokio::test]
async fn choosing_a_different_duration_for_the_same_origin_upgrade_inserts_once() {
    const PORT_ORIGIN: &str = "https://example.com:8443";
    for (browse, edit) in [(SITE, ALWAYS), (ALWAYS, SITE)] {
        let (store, clock) = store_at(T + 2);
        let browse_offer = saved_card(
            "el_read",
            PORT_ORIGIN,
            WebsiteAccessOffer::Browse,
            &[browse],
        );
        let fixture = detach_offers(&store, &[browse_offer], None).await;
        drain(
            &fixture,
            vec![answer_accepted(&store, "el_read", browse, Some(T))],
        )
        .await;
        let old = rows(&store).pop().unwrap();
        assert_eq!(old.subject, GrantSubject::Origin(PORT_ORIGIN.into()));
        assert_eq!(old.expires_at_ms.is_some(), browse == SITE);
        let fixture = recovered(&store, &saved_registry(&fixture));
        fixture
            .state
            .lock()
            .unwrap()
            .tabs
            .get_mut("handed")
            .unwrap()
            .url = format!("{PORT_ORIGIN}/");
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
        assert!(cards.is_empty());

        *fixture.site.clock.lock().unwrap() = Some(clock);
        let (reply, cards) = fixture.call(1, type_message(&tab, &snapshot), edit).await;
        assert_eq!(reply["outcome"], "ok", "{browse} → {edit}: {reply}");
        assert_eq!(reply["input_dispatched"], true, "{reply}");
        assert_eq!(cards.len(), 1);
        assert_eq!(text_posts(&fixture), 1);
        let new = rows(&store).pop().unwrap();
        assert_eq!(new.id, old.id);
        assert_eq!(new.subject, old.subject);
        assert_eq!(
            new.expires_at_ms,
            (edit == SITE).then_some(new.granted_at_ms + 30 * MINUTE)
        );
    }
}

fn upgrade_args() -> Value {
    json!({"browser":"user","action":"open_grant","origins":[ORIGIN],
        "hazards":[],"severity_tier":3})
}

fn detached(id: &str) -> Value {
    json!({"elicitation_id":id,"state":"pending","detached":true})
}

// Go through the tool, not saved_card: it is the live request that must carry
// the scope binding and must not match an older service's open-card lookup.
async fn pending_site_request(store: &Arc<AgentGrants>, args: Value) -> RaisedCard {
    let script = ScriptedCingulate::new().accept_execution_reports();
    let fixture = Fixture::with_agent_grants(Some(Arc::new(script.clone())), Some(store.clone()));
    script
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":"el_join"})),
        )
        .then(
            wire::CONSENT_AWAIT,
            Reply::Result(json!({"elicitation_id":"el_join","state":"pending"})),
        )
        .then(wire::CONSENT_DETACH, Reply::Result(detached("el_join")));
    let reply = fixture.finish(fixture.start(1, args, "")).await;
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    let [card] = saved_registry(&fixture).try_into().unwrap();
    assert_eq!(card.elicitation_id, "el_join");
    assert_eq!(card.session, this_session());
    assert_eq!(card.grant_ids, [SITE, ALWAYS]);
    assert!(card.lifecycle.user_browser_detached && card.lifecycle.deferred_use && !card.applied);
    assert!(card.lifecycle.user_browser_grant.is_some());
    assert!(rows(store).is_empty());
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
    card
}

#[tokio::test]
async fn a_real_detached_chrome_offer_cannot_join_a_pre_binding_request() {
    let (store, _) = store_at(T - 1);
    let card = pending_site_request(&store, upgrade_args()).await;
    let old = format!("{}:demand=[3,[]]", subject::user_browser_site(ORIGIN));
    for presence in [false, true] {
        assert_ne!(
            card.subject,
            subject::with_device_check(old.clone(), presence)
        );
    }
}

#[tokio::test]
async fn a_real_detached_chrome_offer_proves_the_exact_scope_of_the_first_answer() {
    for changed in [false, true] {
        let (store, clock) = store_at(T - 1);
        let mut card = pending_site_request(&store, upgrade_args()).await;
        let domain = bound_always_scope(ORIGIN, Some("example.com"));
        assert!(card.subject.contains(&domain));
        assert_eq!(
            card.lifecycle
                .user_browser_grant
                .as_ref()
                .unwrap()
                .first_insert_choices,
            [SITE, ALWAYS]
        );
        if changed {
            card.subject = card
                .subject
                .replace(&domain, &bound_always_scope(ORIGIN, None));
        }
        clock.advance_ms(MINUTE);
        let fixture = recovered(&store, &[card]);
        drain(&fixture, vec![answer("el_join", ALWAYS, Some(T))]).await;
        assert!(fixture.state.lock().unwrap().inputs.is_empty());
        if changed {
            assert!(rows(&store).is_empty());
        } else {
            let [row] = rows(&store).try_into().unwrap();
            assert_eq!(row.subject, GrantSubject::Domain("example.com".into()));
            assert_eq!(row.card_ref.as_deref(), Some("el_join"));
            assert_eq!(row.max_level, 3);
            assert_eq!(row.expires_at_ms, None);
        }
    }
}

#[tokio::test]
async fn the_new_card_policy_cannot_reinterpret_a_pending_chrome_demand() {
    for choice in [SITE, ALWAYS] {
        let (store, clock) = store_at(T - 1);
        let mut old = saved_card("el_old", ORIGIN, WebsiteAccessOffer::Edit, &[SITE, ALWAYS]);
        let hazards = BTreeSet::from([HazardClass::CredentialFormSubmit]);
        let severity = Severity::new(3, true, false);
        old.subject = crate::permission_cards::website_subject::chrome_demand(
            ORIGIN,
            severity,
            &hazards,
            &old.grant_ids,
            true,
        )
        .unwrap();
        let intent = old.lifecycle.user_browser_grant.as_mut().unwrap();
        intent.severity = severity;
        intent.hazards = hazards.clone();
        let pending = persisted_after_detach(&store, &[old]).await;
        clock.advance_ms(MINUTE);
        let f = recovered(&store, &pending);
        f.planes.approvals.write().unwrap().website_access =
            crate::website_access::WebsiteAccessMode::FullSite;
        drain(&f, vec![answer_accepted(&store, "el_old", choice, Some(T))]).await;
        assert!(f.state.lock().unwrap().inputs.is_empty());
        if choice == SITE {
            assert!(rows(&store).is_empty());
        } else {
            let [row] = rows(&store).try_into().unwrap();
            assert_eq!(row.subject, GrantSubject::Domain("example.com".into()));
            assert_eq!(row.card_ref.as_deref(), Some("el_old"));
            assert_eq!(row.max_level, 3);
            assert_eq!(row.hazards, [HazardClass::CredentialFormSubmit]);
            assert_eq!(row.expires_at_ms, None);
        }
    }
}

async fn earlier_browse_receipt(store: &Arc<AgentGrants>) -> Vec<RaisedCard> {
    earlier_browse_receipt_for(store, ORIGIN).await
}

async fn earlier_browse_receipt_for(store: &Arc<AgentGrants>, origin: &str) -> Vec<RaisedCard> {
    let earlier = saved_card("el_read", origin, WebsiteAccessOffer::Browse, &[SITE]);
    let fixture = detach_offers(store, &[earlier], None).await;
    drain(
        &fixture,
        vec![answer_accepted(store, "el_read", SITE, Some(T))],
    )
    .await;
    let [row] = rows(store).try_into().unwrap();
    assert_eq!(row.max_level, 2);
    assert_eq!(row.card_ref.as_deref(), Some("el_read"));
    let saved = FileRegistryStore::new(fixture.registry.join("registry.json"))
        .load()
        .unwrap();
    assert!(saved[0].applied && saved[0].lifecycle.user_browser_grant.is_some());
    saved
}

fn fail_registry_saves(fixture: &Fixture) -> FileRegistryStore {
    let registry = fixture.registry.join("registry.json");
    let last_save = fixture.registry.join("before-failure.json");
    // Keep the last good bytes but make every save during cancellation fail
    // when it tries to rename a file over this directory.
    std::fs::rename(&registry, &last_save).unwrap();
    std::fs::create_dir(&registry).unwrap();
    assert!(FileRegistryStore::new(registry).save(&[]).is_err());
    FileRegistryStore::new(last_save)
}

async fn cancel_after_answer_wins_withdrawal(
    fixture: &Fixture,
    script: &Arc<ScriptedCingulate>,
    started: Started,
    upgrade: &Value,
) {
    let (withdrawing, withdrawal_started) = tokio::sync::oneshot::channel();
    let (settled, withdrawn) = tokio::sync::oneshot::channel();
    script.then(
        wire::CONSENT_WITHDRAW,
        Reply::Controlled {
            called: withdrawing,
            reply: withdrawn,
        },
    );
    fixture
        .planes
        .cancellations
        .get((1, 1, started.corr))
        .unwrap()
        .cancel();
    tokio::time::timeout(HANG_GUARD, withdrawal_started)
        .await
        .unwrap()
        .unwrap();
    // The person's answer beat withdrawal, so it remains in the answers feed.
    settled.send(upgrade.clone()).unwrap();
    let cancelled = fixture.finish(started).await;
    assert_eq!(cancelled["outcome"], "cancelled", "{cancelled}");
    assert_eq!(cancelled["input_dispatched"], false);
}

#[tokio::test]
async fn a_cancelled_site_upgrade_cannot_replay_after_failed_void_writes() {
    let (store, _) = store_at(T + 2);
    let earlier = earlier_browse_receipt(&store).await;
    let prior = rows(&store);
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    let fixture = Fixture::with_saved_cards(
        Some(Arc::new(script.clone())),
        Some(store.clone()),
        true,
        &earlier,
    );
    let upgrade = answer_accepted(&store, "el_upgrade", SITE, Some(T + 1));
    script
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":"el_upgrade"})),
        )
        .then(wire::CONSENT_AWAIT, Reply::Hang);
    let started = fixture.start(1, upgrade_args(), "");
    until(|| {
        script
            .methods()
            .iter()
            .any(|method| method == wire::CONSENT_AWAIT)
    })
    .await;
    fixture.planes.consent.save().unwrap();
    let last_save = fail_registry_saves(&fixture);
    cancel_after_answer_wins_withdrawal(&fixture, &script, started, &upgrade).await;
    assert_eq!(rows(&store), prior);

    let last_saved = last_save.load().unwrap();
    let restarted = recovered(&store, &last_saved);
    drain(
        &restarted,
        vec![answer_accepted(&store, "el_read", SITE, Some(T)), upgrade],
    )
    .await;
    assert_eq!(
        rows(&store),
        prior,
        "the cancelled answer changed the grant"
    );
    let tab = restarted.claim(1).await;
    let (snapshot, _) = restarted.snapshot(1, &tab, "deny").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    let (edit, cards) = restarted
        .call(1, type_message(&tab, &snapshot), "deny")
        .await;
    assert_eq!(edit["reason"], "consent_declined", "{edit}");
    assert_eq!(
        cards.len(),
        1,
        "the cancelled card must not block a new question"
    );
    assert!(restarted.state.lock().unwrap().inputs.is_empty());
    let held = last_saved
        .iter()
        .find(|card| card.elicitation_id == "el_upgrade")
        .unwrap();
    assert!(
        held.lifecycle.user_browser_grant.is_none(),
        "an older reader must also lack the grant intent"
    );
}

#[tokio::test]
async fn detach_and_rejoin_change_only_the_durable_custody_of_the_site_offer() {
    const PORT_ORIGIN: &str = "https://example.com:8443";
    let args = || {
        json!({"browser":"user","action":"open_grant","origins":[PORT_ORIGIN],
        "hazards":[],"severity_tier":3})
    };
    for (detach_id, join, fail_handoff, should_upgrade) in [
        ("el_upgrade", false, false, true),
        ("el_other", false, false, false),
        ("el_upgrade", true, false, false),
        ("el_upgrade", true, true, true),
    ] {
        let (store, clock) = store_at(T + 2);
        let earlier = earlier_browse_receipt_for(&store, PORT_ORIGIN).await;
        let script = ScriptedCingulate::new().accept_execution_reports();
        let fixture = Fixture::with_saved_cards(
            Some(Arc::new(script.clone())),
            Some(store.clone()),
            true,
            &earlier,
        );
        script
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":"el_upgrade"})),
            )
            .then(
                wire::CONSENT_AWAIT,
                Reply::Result(json!({"elicitation_id":"el_upgrade","state":"pending"})),
            )
            .then(wire::CONSENT_DETACH, Reply::Result(detached(detach_id)));
        let pending = fixture.finish(fixture.start(1, args(), "")).await;
        assert_eq!(pending["outcome"], "consent_pending", "{pending}");
        let mut registry = FileRegistryStore::new(fixture.registry.join("registry.json"));
        let saved = registry.load().unwrap();
        let offered = saved
            .iter()
            .find(|card| card.elicitation_id == "el_upgrade")
            .unwrap();
        assert_eq!(
            offered.lifecycle.user_browser_detached,
            detach_id == "el_upgrade"
        );
        assert_eq!(
            offered.lifecycle.user_browser_grant.is_some(),
            detach_id == "el_upgrade"
        );

        clock.advance_ms(1);
        let upgrade = answer("el_upgrade", ALWAYS, Some(T + 3));
        if join {
            script
                .then(
                    wire::CONSENT_ANSWERS,
                    Reply::Result(json!({"records":[],"cursor":0})),
                )
                .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":0})));
            if fail_handoff {
                registry = fail_registry_saves(&fixture);
                let reply = fixture.finish(fixture.start(1, args(), "")).await;
                assert_eq!(reply["reason"], "grant_storage_unavailable", "{reply}");
                assert_eq!(
                    script
                        .methods()
                        .iter()
                        .filter(|method| *method == wire::CONSENT_AWAIT)
                        .count(),
                    1
                );
            } else {
                script.then(wire::CONSENT_AWAIT, Reply::Hang);
                let started = fixture.start(1, args(), "");
                until(|| {
                    script
                        .methods()
                        .iter()
                        .filter(|method| *method == wire::CONSENT_AWAIT)
                        .count()
                        == 2
                })
                .await;
                registry = fail_registry_saves(&fixture);
                cancel_after_answer_wins_withdrawal(&fixture, &script, started, &upgrade).await;
            }
        }

        let restarted = recovered(&store, &registry.load().unwrap());
        let prior = rows(&store);
        drain(
            &restarted,
            vec![answer_accepted(&store, "el_read", SITE, Some(T)), upgrade],
        )
        .await;
        let after = rows(&store);
        if should_upgrade {
            let [upgrade] = after.as_slice() else {
                panic!("unexpected grants: {after:?}");
            };
            assert_eq!(upgrade.id, prior[0].id);
            assert_eq!(upgrade.card_ref.as_deref(), Some("el_upgrade"));
            assert_eq!(upgrade.max_level, 3);
            assert_eq!(upgrade.granted_at_ms, T + 3);
            assert_eq!(upgrade.expires_at_ms, None);
        } else {
            assert_eq!(after, prior);
        }
        assert!(restarted.state.lock().unwrap().inputs.is_empty());
    }
}

fn start_site_holder(
    fixture: &Fixture,
    corr: u64,
) -> (CancelHandle, tokio::task::JoinHandle<Result<Value, Value>>) {
    let planes = fixture.planes.clone();
    let request = (1, 1, corr);
    let registration = planes.cancellations.register(request);
    let cancel = registration.handle().clone();
    // The browser queue keeps the conversation's lane occupied until the
    // tool returns. Call serve_inner directly so both calls reach site
    // authorization with the same live route and session at the same time.
    let task = tokio::spawn(crate::computer_grants::tests::with_live(async move {
        let _registration = registration;
        let facts = planes.routes.get(1, 1).unwrap();
        let (writer, _replies) = mpsc::channel(1);
        let cancellation = |request| planes.cancellations.get(request);
        serve_inner(
            &planes.chrome_services(&cancellation),
            &facts,
            &writer,
            request,
            Route {
                channel: 1,
                epoch: 1,
            },
            "open_grant",
            &upgrade_args(),
        )
        .await
    }));
    (cancel, task)
}

fn control_site_wait(
    script: &Arc<ScriptedCingulate>,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<Value>,
) {
    let (called, waiting) = tokio::sync::oneshot::channel();
    let (answer, reply) = tokio::sync::oneshot::channel();
    script.then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    (waiting, answer)
}

fn website_demand(tier: u8) -> GrantDemand {
    GrantDemand::Browser {
        target: BrowserTarget::UserBrowser,
        origin: ORIGIN.into(),
        severity: Severity::new(tier, false, false),
        hazards: BTreeSet::new(),
    }
}

fn start_classification_holder(
    fixture: &Fixture,
    corr: u64,
) -> tokio::task::JoinHandle<crate::agent_grants::GrantUse> {
    use super::super::agent_enforcement::SiteUse;
    let planes = fixture.planes.clone();
    let registration = planes.cancellations.register((1, 1, corr));
    tokio::spawn(crate::computer_grants::tests::with_live(async move {
        let facts = planes.routes.get(1, 1).unwrap();
        let route = Route {
            channel: 1,
            epoch: 1,
        };
        let cancellation = |request| planes.cancellations.get(request);
        let services = planes.chrome_services(&cancellation);
        let context = Context {
            waited_for_revoke_drain: Default::default(),
            planes: &services,
            facts: &facts,
            route,
            inbound: route,
            cancel: registration.handle().clone(),
            connection: planes.user_browser.connected_epoch().unwrap(),
            action: "type",
            key: None,
        };
        // The browser queue serializes input calls. Exercise the consent seam
        // directly so both calls can hold the card before either sees its answer.
        crate::grant_enforcement::scope(registration.handle().clone(), async {
            let read = context
                .authorize_site(
                    ORIGIN,
                    Severity::new(authorization::OBSERVE, false, false),
                    BTreeSet::new(),
                    PeerScope::Eligible,
                    SiteUse::Classification,
                )
                .await
                .unwrap();
            let edit = context
                .authorize_site(
                    ORIGIN,
                    Severity::new(3, false, false),
                    BTreeSet::new(),
                    PeerScope::Eligible,
                    SiteUse::Upgrade(read.classification.as_ref()),
                )
                .await
                .unwrap();
            assert!(crate::grant_enforcement::commit_current());
            edit.authorizing_row.unwrap()
        })
        .await
    }))
}

#[tokio::test]
async fn both_classifying_holders_can_use_the_same_answer_but_the_live_drain_cannot_take_it() {
    tokio::time::timeout(HANG_GUARD, async {
        const ID: &str = "el_shared_edit";
        let (store, clock) = store_at(T + 2);
        let earlier = earlier_browse_receipt(&store).await;
        let previous = rows(&store);
        let script = ScriptedCingulate::new().advertise_answer_uptime();
        let fixture = Fixture::with_saved_cards(
            Some(Arc::new(script.clone())),
            Some(store.clone()),
            true,
            &earlier,
        );
        script.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":ID})),
        );
        let (first_waiting, first_answer) = control_site_wait(&script);
        let (second_waiting, second_answer) = control_site_wait(&script);
        let first = start_classification_holder(&fixture, 100);
        first_waiting.await.unwrap();
        let second = start_classification_holder(&fixture, 101);
        second_waiting.await.unwrap();
        let desk = &fixture.planes.consent;
        let card = desk.raised(ID).unwrap();
        clock.advance_ms(1);
        let answer = answer_accepted(&store, ID, SITE, Some(T + 3));
        let record = Record::parse(answer.clone())
            .unwrap()
            .received_at(store.arrival_uptime_ns());
        // Background answer processing must defer to the two waiting calls.
        // The old permission remains live until a waiting call applies the answer.
        assert!(SiteCardEffects {
            holders: Arc::clone(&fixture.planes.user_browser_cards),
            agent_grants: Arc::downgrade(fixture.planes.management.agent_grants()),
            desk: Arc::downgrade(desk),
        }
        .apply(
            &card,
            &record,
            &Ending::Granted {
                choice_id: SITE.into()
            }
        )
        .is_err());
        assert_eq!(rows(&store), previous);
        assert!(fixture.state.lock().unwrap().inputs.is_empty());

        first_answer.send(answer.clone()).unwrap();
        let first = first.await.unwrap();
        assert_eq!(first.row().card_ref.as_deref(), Some(ID));
        let published = rows(&store);
        assert_eq!(published[0].card_ref.as_deref(), Some(ID));

        second_answer.send(answer).unwrap();
        let second = second.await.unwrap();
        assert_eq!(first, second);
        assert!(fixture.state.lock().unwrap().inputs.is_empty());
        assert_eq!(
            rows(&store),
            published,
            "the second holder must not rewrite the grant"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_settled_desk_offer_refuses_a_late_classification_waiter_with_a_live_read() {
    tokio::time::timeout(HANG_GUARD, async {
        const ID: &str = "el_edit_before_late_join";
        let (store, clock) = store_at(T);
        let browse = saved_card(
            "el_domain_read",
            ORIGIN,
            WebsiteAccessOffer::Browse,
            &[ALWAYS],
        );
        let earlier = detach_offers(&store, &[browse], None).await;
        clock.advance_ms(2);
        drain(&earlier, vec![answer("el_domain_read", ALWAYS, Some(T))]).await;
        let [old] = rows(&store).try_into().unwrap();
        assert_eq!(old.subject, GrantSubject::Domain("example.com".into()));
        let selected = store
            .authorize(&old.holder, website_demand(authorization::OBSERVE))
            .unwrap();
        let early = crate::grant_enforcement::track_classification(&selected).unwrap();
        let late = crate::grant_enforcement::track_classification(&selected).unwrap();
        let action = website_demand(authorization::MUTATE_REVERSIBLE);

        let script = ScriptedCingulate::new().advertise_answer_uptime();
        let fixture = Fixture::with_saved_cards(
            Some(Arc::new(script.clone())),
            Some(store.clone()),
            true,
            &saved_registry(&earlier),
        );
        script.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":ID})),
        );
        let (waiting, approval) = control_site_wait(&script);
        let (_cancel, held) = start_site_holder(&fixture, 100);
        waiting.await.unwrap();
        let desk = &fixture.planes.consent;
        let card = desk.raised(ID).unwrap();
        let lock = desk.settlement_lock(&card.session);
        let pending = {
            let _settlement = lock.lock().await;
            desk.hold_website_classification(
                &card,
                &store,
                &early,
                action.clone(),
                CancelHandle::pending(),
            )
            .expect("the pending card accepts a waiter using the observed Domain row")
        };

        clock.advance_ms(1);
        approval
            .send(answer_accepted(&store, ID, SITE, Some(T + 3)))
            .unwrap();
        assert!(held.await.unwrap().is_ok());
        assert!(desk.raised(ID).unwrap().applied);
        assert!(rows(&store).contains(&old));
        assert!(early.is_live());
        assert!(late.is_live());
        let cancel = CancelHandle::pending();
        let _settlement = lock.lock().await;
        assert!(desk
            .open_website_offer(&card.session, &card.subject)
            .is_none());
        assert!(desk
            .hold_website_classification(&card, &store, &late, action.clone(), cancel.clone())
            .is_none());
        assert!(
            ClassificationUpgrade::can_arm_for_test(&late, &store, ID, action, cancel),
            "the desk must refuse the settled card even when the store can still arm this read"
        );
        drop(pending);
    })
    .await
    .unwrap();
}

fn text_posts(fixture: &Fixture) -> usize {
    fixture
        .state
        .lock()
        .unwrap()
        .inputs
        .iter()
        .filter(|method| *method == edit_text::METHOD)
        .count()
}

#[tokio::test]
async fn held_input_does_not_post_if_the_old_grant_is_lost_before_the_answer() {
    for change in [
        "external replacement",
        "revocation",
        "expiry",
        "lost consent reply",
    ] {
        tokio::time::timeout(HANG_GUARD, async {
            const ID: &str = "el_interrupted_edit";
            let (store, clock, uptime) = timed_store_at(T + 2);
            let earlier = earlier_browse_receipt(&store).await;
            let old = rows(&store).pop().unwrap();
            let script = ScriptedCingulate::new()
                .accept_execution_reports()
                .advertise_answer_uptime();
            let fixture = Fixture::with_saved_cards(
                Some(Arc::new(script.clone())),
                Some(store.clone()),
                true,
                &earlier,
            );
            let tab = fixture.claim(1).await;
            let (snapshot, _) = fixture.snapshot(1, &tab, "deny").await;
            assert_eq!(snapshot["outcome"], "ok", "{change}: {snapshot}");
            script.then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":ID})),
            );
            let (waiting, approval) = control_site_wait(&script);
            script.then(
                wire::CONSENT_WITHDRAW,
                Reply::Result(json!({"elicitation_id":ID,"state":"withdrawn"})),
            );
            let held = fixture.start(1, type_message(&tab, &snapshot), "");
            waiting.await.unwrap();
            match change {
                "external replacement" => {
                    // This is a new timed issuance for the very same row ID.
                    let replacement = crate::isolated_grants_tests::approve_website(
                        &store,
                        &old.holder,
                        BrowserTarget::UserBrowser,
                        GrantSubject::Origin(ORIGIN.into()),
                        3,
                        Some(&clock),
                    )
                    .await;
                    assert_eq!(replacement.id, old.id);
                    assert_ne!(replacement.card_ref, old.card_ref);
                }
                "revocation" => assert!(store.revoke(&old.id, store.now_ms()).unwrap()),
                // The old lease's 30 elapsed minutes end while the card waits.
                "expiry" => uptime.advance_ms(30 * MINUTE),
                "lost consent reply" => {}
                _ => unreachable!(),
            }
            clock.advance_ms(1);
            let response = if change == "lost consent reply" {
                // The route returned no usable consent record; neither the
                // desk nor the grant store has restarted.
                Value::Null
            } else {
                answer_accepted(&store, ID, SITE, Some(store.now_ms()))
            };
            approval.send(response).unwrap();
            let reply = fixture.finish(held).await;
            assert_ne!(reply["outcome"], "ok", "{change}: {reply}");
            assert_eq!(reply["input_dispatched"], false, "{change}: {reply}");
            assert!(fixture.state.lock().unwrap().inputs.is_empty(), "{change}");
            if change == "lost consent reply" {
                assert_eq!(rows(&store), vec![old]);
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn restarting_while_an_upgrade_is_held_does_not_apply_its_delayed_approval() {
    const ID: &str = "el_held_edit_at_restart";
    let clock = Arc::new(ManualWallClock::at(T + 2));
    let durable = Arc::new(InMemoryAgentGrantStorage::default());
    let store = open_recovery_store(&durable, &clock);
    let earlier = earlier_browse_receipt(&store).await;
    let before = durable.load().unwrap().unwrap();
    let script = ScriptedCingulate::new();
    let fixture = Fixture::with_saved_cards(
        Some(Arc::new(script.clone())),
        Some(store.clone()),
        true,
        &earlier,
    );
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    script.then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":ID})),
    );
    let (waiting, approval) = control_site_wait(&script);
    let held = fixture.start(1, type_message(&tab, &snapshot), "");
    tokio::time::timeout(HANG_GUARD, waiting)
        .await
        .unwrap()
        .unwrap();
    assert!(fixture.planes.user_browser_cards.holds(ID));
    let desk = &fixture.planes.consent;
    let current = desk.raised(ID).unwrap();
    assert!(current.grant_ids.iter().any(|id| id == SITE));
    assert!(current.lifecycle.user_browser_grant.is_some());
    desk.save().unwrap();
    let saved = saved_registry(&fixture);
    let recorded = saved.iter().find(|card| card.elicitation_id == ID).unwrap();
    assert!(!recorded.applied);
    assert!(!recorded.lifecycle.user_browser_detached);
    assert!(recorded.lifecycle.user_browser_grant.is_none());

    // Drop the waiting call without a detach or withdrawal, as a stopped
    // service would. Reopen from the bytes saved while it was waiting.
    held.task.abort();
    assert!(held.task.await.unwrap_err().is_cancelled());
    assert!(approval.is_closed());
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
    drop(fixture);
    drop(store);

    let store = open_recovery_store(&durable, &clock);
    let restarted = recovered(&store, &saved);
    assert_eq!(restarted.planes.consent.raised(ID).as_ref(), Some(recorded));
    clock.advance_ms(1);
    drain(
        &restarted,
        vec![answer_accepted(&store, ID, SITE, Some(T + 3))],
    )
    .await;
    assert!(
        restarted.site.answers.lock().unwrap().is_empty(),
        "the restarted desk must consume the delayed answer"
    );
    assert_eq!(durable.load().unwrap().unwrap(), before);
    assert!(
        rows(&store).is_empty(),
        "neither the old Browse lease nor the delayed Edit answer grants access"
    );
    assert!(restarted.state.lock().unwrap().inputs.is_empty());

    let tab = restarted.claim(1).await;
    let (refused, cards) = restarted.snapshot(1, &tab, "deny").await;
    assert_eq!(refused["reason"], "consent_declined", "{refused}");
    assert_eq!(cards.len(), 1, "a fresh read must ask again");

    // Give the new input call only Browse so it can classify before asking for Edit.
    super::agent_enforcement::approve_level(
        &store,
        BrowserTarget::UserBrowser,
        GrantSubject::Origin(ORIGIN.into()),
        authorization::COMPOSE,
    )
    .await;
    let (snapshot, cards) = restarted.snapshot(1, &tab, "deny").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert!(cards.is_empty());
    let (refused, cards) = restarted
        .call(1, type_message(&tab, &snapshot), "deny")
        .await;
    assert_eq!(refused["reason"], "consent_declined", "{refused}");
    assert_eq!(refused["input_dispatched"], false, "{refused}");
    assert_eq!(cards.len(), 1, "a fresh edit must ask again");
    assert!(restarted.state.lock().unwrap().inputs.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn restarting_after_publishing_a_timed_successor_before_watcher_rearm_leaves_no_authority() {
    tokio::time::timeout(HANG_GUARD, async {
        const ID: &str = "el_published_edit_at_restart";
        let clock = Arc::new(ManualWallClock::at(T + 2));
        let durable = Arc::new(InMemoryAgentGrantStorage::default());
        let store = open_recovery_store(&durable, &clock);
        let earlier = earlier_browse_receipt(&store).await;
        let [old] = rows(&store).try_into().unwrap();
        let script = ScriptedCingulate::new();
        let fixture = Fixture::with_saved_cards(
            Some(Arc::new(script.clone())),
            Some(store.clone()),
            true,
            &earlier,
        );
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
        assert!(cards.is_empty());
        script.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":ID})),
        );
        let (waiting, approval) = control_site_wait(&script);
        let frame = tool_frame(1, 100, type_message(&tab, &snapshot));
        let registration = fixture.planes.cancellations.register((1, 1, 100));
        let (writer, _replies) = mpsc::channel(16);
        let arrival = crate::browser_queue::arrive(&frame, &fixture.planes);
        let mut held = Box::pin(crate::computer_grants::tests::with_live(async {
            let _registration = registration;
            crate::browser_queue::scope(
                arrival,
                crate::handle_route_request(frame, &writer, &fixture.planes),
            )
            .await
        }));
        tokio::select! {
            _ = &mut held => panic!("the input call finished before waiting for approval"),
            entered = waiting => entered.unwrap(),
        }
        assert!(fixture.planes.user_browser_cards.holds(ID));

        let desk = &fixture.planes.consent;
        let card = desk.raised(ID).unwrap();
        let published = {
            let lock = desk.settlement_lock(&card.session);
            let _settlement = lock.lock().await;
            let selected = store
                .authorize(&old.holder, website_demand(authorization::OBSERVE))
                .unwrap();
            let read = crate::grant_enforcement::track_classification(&selected).unwrap();
            let _pending = desk
                .hold_website_classification(
                    &card,
                    &store,
                    &read,
                    website_demand(authorization::MUTATE_REVERSIBLE),
                    CancelHandle::pending(),
                )
                .unwrap();
            clock.advance_ms(1);
            let record = Record::parse(answer_accepted(&store, ID, SITE, Some(T + 3)))
                .unwrap()
                .received_at(store.arrival_uptime_ns());
            assert!(desk.settle_website(&card, &record, &store, false).unwrap());
            assert!(read.is_live(), "the desk published a working handoff");
            assert!(!selected.is_live(), "the timed predecessor was replaced");
            drop(held);
            assert!(approval.is_closed());
            let [successor] = rows(&store).try_into().unwrap();
            assert_eq!(successor.id, old.id);
            assert_eq!(successor.card_ref.as_deref(), Some(ID));
            assert_eq!(successor.max_level, authorization::MUTATE_REVERSIBLE);
            assert_eq!(successor.granted_at_ms, T + 3);
            assert_eq!(successor.expires_at_ms, Some(T + 3 + 30 * MINUTE));
            assert_eq!(
                durable.load().unwrap().unwrap().grants,
                Vec::new(),
                "the timed successor replaced the durable Browse row in memory only"
            );
            successor
        };
        let saved = saved_registry(&fixture);
        let receipt = saved.iter().find(|row| row.elicitation_id == ID).unwrap();
        assert!(receipt.applied && receipt.lifecycle.answered);
        assert_eq!(receipt.lifecycle.answer_choice.as_deref(), Some(SITE));
        assert!(fixture.state.lock().unwrap().inputs.is_empty());
        drop(fixture);
        drop(store);

        let restart_clock = Arc::new(ManualWallClock::at(T + 4));
        let store = open_recovery_store(&durable, &restart_clock);
        let restarted = recovered(&store, &saved);
        assert_eq!(restarted.planes.consent.raised(ID).as_ref(), Some(receipt));
        // Nothing on disk records the timed answer, so no reader of the file,
        // even one that checks only the wall clock, can grant it again.
        assert_eq!(durable.load().unwrap().unwrap().grants, Vec::new());
        assert!(
            published
                .expires_at_ms
                .is_some_and(|end| store.now_ms() < end),
            "the answer's own wall-clock lifetime has not ended"
        );
        assert_eq!(
            store
                .browser_answer_row(
                    &published.holder,
                    &published.subject,
                    BrowserTarget::UserBrowser
                )
                .unwrap(),
            None
        );
        assert!(rows(&store).is_empty());
        for tier in [authorization::OBSERVE, authorization::MUTATE_REVERSIBLE] {
            assert!(store
                .authorize(&published.holder, website_demand(tier))
                .is_none());
        }
        let tab = restarted.claim(1).await;
        let (refused, cards) = restarted.snapshot(1, &tab, "deny").await;
        assert_eq!(refused["reason"], "consent_declined", "{refused}");
        assert_eq!(cards.len(), 1, "the published row cannot fund a new read");
        assert!(restarted.state.lock().unwrap().inputs.is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn revoking_the_approved_successor_before_dispatch_stops_all_input() {
    let (store, clock) = store_at(T + 2);
    let earlier = earlier_browse_receipt(&store).await;
    let old = rows(&store).pop().unwrap();
    let fixture = recovered(&store, &earlier);
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    *fixture.site.clock.lock().unwrap() = Some(clock);
    let observed = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    fixture.state.lock().unwrap().pause_flattened_reply = Some(PauseFlattenedReply {
        until: 2,
        observed: observed.clone(),
        resume: resume.clone(),
    });
    let held = fixture.start_arbitrated(type_message(&tab, &snapshot));
    tokio::time::timeout(HANG_GUARD, observed.notified())
        .await
        .unwrap();
    let successor = rows(&store).pop().unwrap();
    assert_eq!(successor.id, old.id);
    assert_ne!(successor.card_ref, old.card_ref);
    assert!(store.revoke(&successor.id, store.now_ms()).unwrap());
    resume.notify_one();
    let reply = fixture.finish(held).await;
    assert_ne!(reply["outcome"], "ok", "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
}

/// The fourth read of the page's elements is the last check before the text goes
/// out, after the field got the focus.
#[tokio::test]
async fn revoking_the_approval_during_the_last_check_stops_the_text() {
    let (store, clock) = store_at(T + 2);
    let earlier = earlier_browse_receipt(&store).await;
    let fixture = recovered(&store, &earlier);
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "deny").await;
    *fixture.site.clock.lock().unwrap() = Some(clock);
    let observed = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    fixture.state.lock().unwrap().pause_flattened_reply = Some(PauseFlattenedReply {
        until: 4,
        observed: observed.clone(),
        resume: resume.clone(),
    });
    let held = fixture.start_arbitrated(type_message(&tab, &snapshot));
    tokio::time::timeout(HANG_GUARD, observed.notified())
        .await
        .unwrap();
    assert_eq!(fixture.state.lock().unwrap().inputs, ["DOM.focus"]);
    let approval = rows(&store).pop().unwrap();
    assert!(store.revoke(&approval.id, store.now_ms()).unwrap());
    resume.notify_one();
    let reply = fixture.finish(held).await;
    assert_ne!(reply["outcome"], "ok", "{reply}");
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.inputs, ["DOM.focus"], "{reply}");
    assert!(!state.commands.iter().any(edit_text::needed));
}

#[tokio::test]
async fn only_the_last_site_holder_can_save_detach_proof() {
    const ID: &str = "el_shared_site";
    for cancel_last in [false, true] {
        tokio::time::timeout(HANG_GUARD, async {
            let (store, _) = store_at(T);
            let script = ScriptedCingulate::new().advertise_answer_uptime();
            let fixture =
                Fixture::with_agent_grants(Some(Arc::new(script.clone())), Some(store.clone()));
            let desk = &fixture.planes.consent;
            let registry = FileRegistryStore::new(fixture.registry.join("registry.json"));
            script.then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":ID})),
            );
            let (first_waiting, first_answer) = control_site_wait(&script);
            let (last_waiting, last_answer) = control_site_wait(&script);
            let (_, first) = start_site_holder(&fixture, 10);
            first_waiting.await.unwrap();
            let (cancel, last) = start_site_holder(&fixture, 11);
            last_waiting.await.unwrap();
            assert_eq!(
                fixture.planes.user_browser_cards.0.lock().unwrap().get(ID),
                Some(&2)
            );
            let registered = desk.raised(ID).unwrap();
            assert!(registered.lifecycle.user_browser_grant.is_some());

            let pending = json!({"elicitation_id":ID,"state":"pending"});
            let first_detach = detached(ID);
            script.then(wire::CONSENT_DETACH, Reply::Result(first_detach.clone()));
            first_answer.send(pending.clone()).unwrap();
            let reply = first
                .await
                .unwrap()
                .expect_err("detachment does not authorize the call");
            assert_eq!(reply["outcome"], "consent_pending", "{reply}");
            assert_eq!(reply["ask_id"], ID);
            assert!(fixture.planes.user_browser_cards.holds(ID));
            assert_eq!(desk.raised(ID), Some(registered.clone()));
            let [held] = registry.load().unwrap().try_into().unwrap();
            assert_eq!(held.elicitation_id, ID);
            assert!(!held.lifecycle.user_browser_detached);
            assert!(held.lifecycle.user_browser_grant.is_none());

            let final_method = if cancel_last {
                let last_save = fail_registry_saves(&fixture);
                script.then(
                    wire::CONSENT_WITHDRAW,
                    Reply::Result(answer_accepted(&store, ID, SITE, Some(T))),
                );
                cancel.cancel();
                let reply = last
                    .await
                    .unwrap()
                    .expect_err("cancellation does not authorize the call");
                assert_eq!(reply["outcome"], "cancelled", "{reply}");
                assert_eq!(reply["input_dispatched"], false);
                assert_eq!(last_save.load().unwrap(), [held]);

                // Restore writes before replaying the old detach reply. Its
                // rejection must come from the voided offer, not an I/O error.
                std::fs::remove_dir(registry.path()).unwrap();
                std::fs::rename(last_save.path(), registry.path()).unwrap();
                let lock = desk.settlement_lock(&registered.session);
                let _settlement = lock.lock().await;
                let stale = Record::parse(first_detach).unwrap();
                assert_eq!(
                    desk.record_website_detach(&registered, &stale).unwrap_err(),
                    "the pending site offer changed"
                );
                desk.save().unwrap();
                wire::CONSENT_WITHDRAW
            } else {
                script.then(wire::CONSENT_DETACH, Reply::Result(detached(ID)));
                last_answer.send(pending).unwrap();
                let reply = last
                    .await
                    .unwrap()
                    .expect_err("detachment does not authorize the call");
                assert_eq!(reply["outcome"], "consent_pending", "{reply}");
                assert_eq!(reply["ask_id"], ID);
                wire::CONSENT_DETACH
            };
            assert!(!fixture.planes.user_browser_cards.holds(ID));
            assert_eq!(
                script.methods(),
                [
                    wire::CONSENT_REQUEST,
                    wire::CONSENT_AWAIT,
                    wire::CONSENT_AWAIT,
                    wire::CONSENT_DETACH,
                    final_method
                ]
            );
            let mut expected = registered;
            if cancel_last {
                expected.lifecycle.deferred_use = false;
                expected.lifecycle.user_browser_grant = None;
                expected.lifecycle.taken_back = true;
            } else {
                expected.lifecycle.user_browser_detached = true;
            }
            let saved = registry.load().unwrap();
            assert_eq!(saved, [expected.clone()]);
            let reopened = recovered(&store, &saved);
            assert_eq!(
                reopened
                    .planes
                    .consent
                    .open_card_for(&expected.session, &expected.subject),
                (!cancel_last).then_some(expected)
            );
            assert!(rows(&store).is_empty());
        })
        .await
        .expect("both holders reach the scripted consent steps");
    }
}

#[tokio::test]
async fn old_pending_site_intent_cannot_block_a_new_question_or_survive_an_unrelated_save() {
    let (store, _) = store_at(T + 2);
    let mut cards = earlier_browse_receipt(&store).await;
    let mut old = saved_card("el_old", ORIGIN, WebsiteAccessOffer::Edit, &[SITE]);
    old.subject = format!("{}:demand=[3,[]]", subject::user_browser_site(ORIGIN));
    let mut unrelated = old.clone();
    unrelated.kind = CardKind::AppControl;
    unrelated.elicitation_id = "el_unrelated".into();
    unrelated.session.scope_ref = "other-head".into();
    unrelated.lifecycle.user_browser_grant = None;
    cards.extend([old.clone(), unrelated.clone()]);
    let restarted = recovered(&store, &cards);
    let desk = &restarted.planes.consent;
    assert!(desk.open_card_for(&old.session, &old.subject).is_none());

    desk.save().unwrap();
    let stored = FileRegistryStore::new(restarted.registry.join("registry.json"))
        .load()
        .unwrap();
    assert!(stored.contains(&unrelated));
    assert!(
        stored.contains(&cards[0]),
        "the consumed receipt must be preserved"
    );
    let sanitized = stored
        .iter()
        .find(|card| card.elicitation_id == old.elicitation_id)
        .unwrap();
    assert!(sanitized.lifecycle.user_browser_grant.is_none());
    assert!(!sanitized.lifecycle.user_browser_detached);

    let restarted = recovered(&store, &stored);
    let (reply, new_cards) = restarted.call(1, upgrade_args(), "deny").await;
    assert_eq!(reply["reason"], "consent_declined", "{reply}");
    assert_eq!(new_cards.len(), 1, "the old card still has no answer");
    let prior = rows(&store);
    drain(
        &restarted,
        vec![
            answer_accepted(&store, "el_read", SITE, Some(T)),
            answer_accepted(&store, "el_old", SITE, Some(T + 1)),
        ],
    )
    .await;
    assert_eq!(rows(&store), prior);
    assert!(restarted.state.lock().unwrap().inputs.is_empty());
}

pub(super) struct PauseFlattenedReply {
    until: usize,
    observed: Arc<tokio::sync::Notify>,
    resume: Arc<tokio::sync::Notify>,
}

impl PauseFlattenedReply {
    pub(super) fn on_plan(
        &mut self,
        command: &Value,
    ) -> Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)> {
        if self.until > 0
            && command["commands"].as_array().is_some_and(|steps| {
                steps
                    .iter()
                    .any(|step| step["method"] == "DOM.getFlattenedDocument")
            })
        {
            self.until -= 1;
            if self.until == 0 {
                return Some((self.observed.clone(), self.resume.clone()));
            }
        }
        None
    }
}

#[tokio::test]
async fn rollback_writer_browse_does_not_authorize_typing_but_mixed_public_edit_does() {
    for (level, choice, max_level, subject, types) in [
        (
            WebsiteAccessOffer::Browse,
            SITE,
            2,
            GrantSubject::Origin(ORIGIN.into()),
            false,
        ),
        (
            WebsiteAccessOffer::Browse,
            PUBLIC,
            2,
            GrantSubject::AllSites,
            false,
        ),
        (
            WebsiteAccessOffer::Full,
            PUBLIC,
            3,
            GrantSubject::AllSites,
            true,
        ),
        (
            WebsiteAccessOffer::Full,
            SITE,
            4,
            GrantSubject::Origin(ORIGIN.into()),
            true,
        ),
    ] {
        let (store, _) = store_at(T + 1);
        let card = saved_card("el_writer", ORIGIN, level, &[PUBLIC, SITE]);
        let fixture = detach_offers(&store, &[card], None).await;
        fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
        drain(
            &fixture,
            vec![answer_accepted(&store, "el_writer", choice, Some(T))],
        )
        .await;
        let granted = rows(&store);
        assert_eq!(granted.len(), 1, "{level:?} {choice}");
        assert_eq!(granted[0].max_level, max_level);
        assert_eq!(granted[0].subject, subject);
        assert_eq!(granted[0].expires_at_ms, Some(T + 1 + 30 * MINUTE));
        if max_level == 4 {
            assert_eq!(granted[0].hazards, HazardClass::ALL);
        } else {
            assert!(granted[0].hazards.is_empty());
        }
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
        assert!(cards.is_empty());
        let (reply, cards) = fixture.call(1, type_message(&tab, &snapshot), "deny").await;
        if types {
            assert_eq!(reply["outcome"], "ok", "{reply}");
            assert!(cards.is_empty());
            assert_eq!(fixture.state.lock().unwrap().inputs, CHECKED_TYPING);
        } else {
            assert_eq!(reply["reason"], "consent_declined", "{reply}");
            assert_eq!(cards.len(), 1);
            assert!(fixture.state.lock().unwrap().inputs.is_empty());
        }
        assert_eq!(rows(&store), granted);
    }
}

#[tokio::test]
async fn rollback_rejects_mismatched_offer_id_record_id_and_missing_recovery_state() {
    for case in [
        "choices",
        "wrong ID",
        "no intent",
        "no first-insert evidence",
        "no answer time",
        "no card",
    ] {
        let (store, _) = store_at(T);
        let card = saved_card(
            "el_writer",
            ORIGIN,
            WebsiteAccessOffer::Full,
            &[SITE, ALWAYS],
        );
        let mut card = persisted_after_detach(&store, &[card]).await.pop().unwrap();
        let mut recorded_id = "el_writer";
        let mut time = Some(T);
        match case {
            "choices" => card.grant_ids.swap(0, 1),
            "wrong ID" => recorded_id = "el_other",
            "no intent" => card.lifecycle.user_browser_grant = None,
            "no first-insert evidence" => card
                .lifecycle
                .user_browser_grant
                .as_mut()
                .unwrap()
                .first_insert_choices
                .clear(),
            "no answer time" => time = None,
            "no card" => {}
            _ => unreachable!(),
        }
        let fixture = recovered(
            &store,
            if case == "no card" {
                &[]
            } else {
                std::slice::from_ref(&card)
            },
        );
        drain(&fixture, vec![answer(recorded_id, ALWAYS, time)]).await;
        let tab = fixture.claim(1).await;
        let (reply, _) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(reply["reason"], "consent_declined", "{case}: {reply}");
        assert!(rows(&store).is_empty(), "{case}");
        let state = fixture.state.lock().unwrap();
        assert!(
            state.inputs.is_empty() && state.captures.is_empty(),
            "{case}"
        );
    }
}

#[tokio::test]
async fn same_service_detached_answer_keeps_only_the_time_left_on_the_card() {
    for (delay, wall_advances) in [(29, true), (29, false), (30, true), (30, false)] {
        let clock = Arc::new(ManualWallClock::at(T - 1));
        let uptime = crate::agent_grants::TestWebsiteClock::new();
        let store = Arc::new(
            AgentGrants::in_memory(Some("test-machine".into()))
                .with_clock(clock.clone())
                .with_fixture_clock(uptime.clone()),
        );
        let card = saved_card("el_writer", ORIGIN, WebsiteAccessOffer::Edit, &[SITE]);
        let fixture = detach_offers(&store, &[card], None).await;
        // The person answers 1 ms after the request, at wall time T.
        let mut approved = answer("el_writer", SITE, Some(T));
        approved["answered_uptime_ms"] = json!(uptime.now_ms() + 1);
        clock.advance_ms(if wall_advances { 1 + delay * MINUTE } else { 1 });
        uptime.suspend_ms(1 + delay * MINUTE);
        drain(&fixture, vec![approved]).await;
        let tab = fixture.claim(1).await;
        if delay == 29 {
            // A wall clock that stood still while the computer slept can't
            // show more than the elapsed minute that is left.
            let settled_at = if wall_advances { T + 29 * MINUTE } else { T };
            assert_eq!(rows(&store)[0].granted_at_ms, settled_at);
            assert_eq!(rows(&store)[0].expires_at_ms, Some(settled_at + MINUTE));
            let (snapshot, _) = fixture.snapshot(1, &tab, "deny").await;
            assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
            assert_eq!(
                fixture
                    .call(1, type_message(&tab, &snapshot), "deny")
                    .await
                    .0["outcome"],
                "ok"
            );
            uptime.suspend_ms(MINUTE);
        }
        let count = fixture.state.lock().unwrap().inputs.len();
        let (expired, _) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(expired["reason"], "consent_declined", "{expired}");
        assert!(rows(&store).is_empty());
        assert_eq!(fixture.state.lock().unwrap().inputs.len(), count);
    }
}

#[tokio::test]
async fn fresh_desk_and_store_drop_timed_approvals_and_late_answers_but_keep_always() {
    for choice in [SITE, PUBLIC] {
        let clock = Arc::new(ManualWallClock::at(T - 1));
        let storage = Arc::new(InMemoryAgentGrantStorage::default());
        let store = open_recovery_store(&storage, &clock);
        let timed = saved_card("el_timed", ORIGIN, WebsiteAccessOffer::Edit, &[choice]);
        let late = saved_card("el_late", ORIGIN, WebsiteAccessOffer::Edit, &[choice]);
        let always = saved_card(
            "el_always",
            "https://example.net",
            WebsiteAccessOffer::Edit,
            &[ALWAYS],
        );
        let old = detach_offers(&store, &[timed, late.clone(), always], None).await;
        clock.advance_ms(2);
        drain(
            &old,
            vec![answer_accepted(&store, "el_timed", choice, Some(T))],
        )
        .await;
        let [issued] = rows(&store).try_into().unwrap();
        old.planes
            .user_browser
            .disconnect_for_policy_test(old.epoch);
        let (_epoch, _commands) = old.planes.user_browser.connect_for_policy_test();
        assert_eq!(
            rows(&store),
            [issued],
            "a Chrome reconnect must not end the service lease"
        );
        let saved = saved_registry(&old);
        drop(old);
        drop(store);

        let store = open_recovery_store(&storage, &clock);
        let restarted = recovered(&store, &saved);
        let desk = &restarted.planes.consent;
        assert!(
            desk.raised("el_late")
                .unwrap()
                .lifecycle
                .user_browser_detached
        );
        assert!(desk
            .open_website_offer(&late.session, &late.subject)
            .is_none());
        assert!(rows(&store).is_empty());
        let tab = restarted.claim(1).await;
        *restarted.site.next_id.lock().unwrap() = Some("el_late".into());
        let (reused, cards) = restarted.snapshot(1, &tab, SITE).await;
        assert_ne!(reused["outcome"], "ok", "{reused}");
        assert_eq!(cards.len(), 1, "the restored offer was not joined");
        assert!(rows(&store).is_empty());
        drain(
            &restarted,
            vec![
                answer_accepted(&store, "el_late", choice, Some(T + 1)),
                answer("el_always", ALWAYS, Some(T + 1)),
            ],
        )
        .await;
        let [always] = rows(&store).try_into().unwrap();
        assert_eq!(always.card_ref.as_deref(), Some("el_always"));
        assert_eq!(always.expires_at_ms, None);
        let receipt = desk.raised("el_always").unwrap();
        assert!(receipt.applied && receipt.lifecycle.user_browser_grant.is_some());
        // All three cards were answered. Only the late answer to the timed
        // offer never took effect. Losing a lease does not rewrite its history.
        use crate::cingulate_client::desk::WebsiteEffect;
        let saved = saved_registry(&restarted);
        let effect = |id: &str| {
            let card = saved.iter().find(|card| card.elicitation_id == id).unwrap();
            assert!(card.applied && card.lifecycle.answered, "{id}");
            card.lifecycle.website_effect.clone()
        };
        for id in ["el_timed", "el_always"] {
            assert!(
                matches!(effect(id), Some(WebsiteEffect::Applied(_))),
                "{id}"
            );
        }
        assert_eq!(effect("el_late"), Some(WebsiteEffect::NotApplied));
        let (refused, cards) = restarted.snapshot(1, &tab, "deny").await;
        assert_eq!(refused["reason"], "consent_declined", "{refused}");
        assert_eq!(cards.len(), 1);
        assert!(restarted.state.lock().unwrap().inputs.is_empty());
        *restarted.site.clock.lock().unwrap() = Some(clock.clone());
        let (approved, cards) = restarted.snapshot(1, &tab, SITE).await;
        assert_eq!(approved["outcome"], "ok", "{approved}");
        assert_eq!(cards.len(), 1);
    }
}

#[tokio::test]
async fn held_and_fresh_input_refuse_after_timed_clock_discontinuity_or_suspend() {
    // Only the elapsed clock can end the lease. The two wall-clock causes are
    // controls: the same held input still posts after them.
    for cause in [
        "wall rollback",
        "uptime rollback",
        "suspend",
        "observed wall expiry",
        "zero",
    ] {
        let clock = Arc::new(ManualWallClock::at(T - 1));
        let uptime = crate::agent_grants::TestWebsiteClock::new();
        uptime.set_ms(MINUTE);
        let store = Arc::new(
            AgentGrants::in_memory(Some("test-machine".into()))
                .with_clock(clock.clone())
                .with_fixture_clock(uptime.clone()),
        );
        let fixture = detach_offers(
            &store,
            &[saved_card(
                "el_held",
                ORIGIN,
                WebsiteAccessOffer::Edit,
                &[SITE],
            )],
            None,
        )
        .await;
        clock.advance_ms(2);
        drain(
            &fixture,
            vec![answer_accepted(&store, "el_held", SITE, Some(T))],
        )
        .await;
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(snapshot["outcome"], "ok", "{cause}: {snapshot}");
        assert!(cards.is_empty());
        let observed = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        fixture.state.lock().unwrap().pause_flattened_reply = Some(PauseFlattenedReply {
            until: 2,
            observed: observed.clone(),
            resume: resume.clone(),
        });
        let held = fixture.start_arbitrated(type_message(&tab, &snapshot));
        tokio::time::timeout(HANG_GUARD, observed.notified())
            .await
            .unwrap();
        match cause {
            "wall rollback" => clock.set_ms_for_test(T - 1),
            "uptime rollback" => uptime.set_ms(MINUTE - 1),
            "suspend" => uptime.suspend_ms(30 * MINUTE),
            "observed wall expiry" => clock.set_ms_for_test(T + 30 * MINUTE),
            "zero" => uptime.set_ms(0),
            _ => unreachable!(),
        }
        resume.notify_one();
        let held = fixture.finish(held).await;
        if matches!(cause, "wall rollback" | "observed wall expiry") {
            // Wall time is not part of the lease: the held input posts and a
            // fresh read still needs no card.
            assert_eq!(held["outcome"], "ok", "{cause}: {held}");
            assert_eq!(held["input_dispatched"], true, "{cause}: {held}");
            assert_eq!(rows(&store).len(), 1, "{cause}");
            let (fresh, cards) = fixture.snapshot(1, &tab, "deny").await;
            assert_eq!(fresh["outcome"], "ok", "{cause}: {fresh}");
            assert!(cards.is_empty(), "{cause}");
            continue;
        }
        assert_ne!(held["outcome"], "ok", "{cause}: {held}");
        assert_eq!(held["input_dispatched"], false, "{cause}: {held}");
        assert!(rows(&store).is_empty(), "{cause}");

        // Restore readings that would be inside the original expiry if the
        // retained row could be revived by either clock.
        clock.set_ms_for_test(T + 2);
        uptime.set_ms(MINUTE + 2);
        let (fresh, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(fresh["reason"], "consent_declined", "{cause}: {fresh}");
        assert_eq!(cards.len(), 1);
        assert!(fixture.state.lock().unwrap().inputs.is_empty(), "{cause}");
        assert!(rows(&store).is_empty(), "{cause}");
    }
}

#[tokio::test]
async fn navigation_policy_drops_expired_public_authority_but_keeps_an_always_site() {
    let clock = Arc::new(ManualWallClock::at(T - 1));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into()))
            .with_clock(clock.clone())
            .with_fixture_clock(uptime.clone()),
    );
    let public = saved_card("el_public", ORIGIN, WebsiteAccessOffer::Edit, &[PUBLIC]);
    let permanent = saved_card("el_site", ORIGIN, WebsiteAccessOffer::Edit, &[ALWAYS]);
    let fixture = detach_offers(&store, &[public, permanent], None).await;
    fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
    clock.advance_ms(1);
    drain(
        &fixture,
        vec![
            answer_accepted(&store, "el_public", PUBLIC, Some(T)),
            answer("el_site", ALWAYS, Some(T)),
        ],
    )
    .await;
    let tab = fixture.claim(1).await;
    for (path, public_allowed) in [("before", true), ("after", false)] {
        let (reply, cards) = fixture
            .call(
                1,
                json!({
                    "browser":"user", "action":"navigate", "tab":tab,
                    "url":format!("{ORIGIN}/{path}"), "intent":"read the fixture page",
                    "severity":{"tier":1,"credential":false,"financial":false}
                }),
                "deny",
            )
            .await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert!(cards.is_empty());
        let mut state = fixture.state.lock().unwrap();
        let policy = &state
            .commands
            .iter()
            .find(|plan| {
                plan["commands"]
                    .as_array()
                    .is_some_and(|steps| steps.iter().any(|step| step["method"] == "Page.navigate"))
            })
            .unwrap()["navigation_guard"];
        assert_eq!(policy.get("public_sites").is_some(), public_allowed);
        assert_eq!(policy["load"]["domains"], json!(["example.com"]));
        assert_eq!(policy["load"]["public_sites"] == true, public_allowed);
        state.commands.clear();
        uptime.suspend_ms(30 * MINUTE);
    }
}

#[tokio::test]
async fn restart_cannot_prove_a_legacy_card_was_first_after_a_revocation_with_no_receipt() {
    let (store, clock, _, old_id) =
        crate::agent_grants::browser_files::PreviousDomain::BeforeRevocation.open();
    assert_eq!(store.now_ms(), T + 2);
    assert!(store.revoke(&old_id, store.now_ms()).unwrap());
    let mut pending = saved_card(
        "el_legacy_always",
        ORIGIN,
        WebsiteAccessOffer::Edit,
        &[SITE, ALWAYS],
    );
    let legacy_subject = format!("{}:demand=[1,[]]", subject::user_browser_site(ORIGIN));
    pending.subject = legacy_subject.clone();
    // Even a confirmed detach cannot establish that the site's grant row was
    // absent when the card was raised.
    pending.lifecycle.user_browser_detached = true;
    let fixture = recovered(&store, &[pending]);
    drain(&fixture, vec![answer("el_legacy_always", ALWAYS, Some(T))]).await;
    assert!(fixture
        .planes
        .consent
        .open_card_for(&this_session(), &legacy_subject)
        .is_none());
    let tab = fixture.claim(1).await;
    let (refused, _) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(refused["reason"], "consent_declined", "{refused}");
    assert!(rows(&store).is_empty());
    assert!(fixture.state.lock().unwrap().inputs.is_empty());

    *fixture.site.clock.lock().unwrap() = Some(clock);
    // The supported new answer must cover the typing used as the control.
    fixture.planes.approvals.write().unwrap().website_access =
        crate::website_access::WebsiteAccessMode::FullSite;
    let (snapshot, cards) = fixture.snapshot(1, &tab, ALWAYS).await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert_eq!(cards.len(), 1);
    assert_eq!(rows(&store)[0].max_level, 4);
    let (typed, _) = fixture.call(1, type_message(&tab, &snapshot), "deny").await;
    assert_eq!(typed["outcome"], "ok", "{typed}");
    assert_eq!(fixture.state.lock().unwrap().inputs, CHECKED_TYPING);
}

#[tokio::test]
async fn restart_uses_only_the_choices_proven_to_be_first_when_the_offer_was_registered() {
    for selected in [ALWAYS, PUBLIC_ALWAYS] {
        let (store, clock, uptime, prior) =
            crate::agent_grants::browser_files::PreviousDomain::BeforeRegistration.open();
        assert_eq!(store.now_ms(), T - 1);
        let mut offer = saved_card(
            "el_writer",
            ORIGIN,
            WebsiteAccessOffer::Full,
            &[ALWAYS, PUBLIC_ALWAYS],
        );
        // The raising caller cannot attest to absence: only the desk can.
        offer
            .lifecycle
            .user_browser_grant
            .as_mut()
            .unwrap()
            .first_insert_choices = vec![ALWAYS.into()];
        let registered = persisted_after_detach(&store, &[offer]).await;
        let intent = registered[0].lifecycle.user_browser_grant.as_ref().unwrap();
        assert_eq!(intent.first_insert_choices, [PUBLIC_ALWAYS]);
        assert!(store.revoke(&prior, store.now_ms()).unwrap());
        // An answer counts only if both clocks say that it came after the removal.
        clock.advance_ms(1);
        uptime.advance_ms(1);
        let answer = answer_accepted(&store, "el_writer", selected, Some(T));
        clock.advance_ms(29 * MINUTE);
        let fixture = recovered(&store, &registered);
        fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
        drain(&fixture, vec![answer]).await;
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
        if selected == ALWAYS {
            assert!(rows(&store).is_empty());
            assert!(fixture
                .planes
                .consent
                .open_card_for(&registered[0].session, &registered[0].subject)
                .is_none());
            assert_eq!(snapshot["reason"], "consent_declined", "{snapshot}");
            assert_eq!(cards.len(), 1);
            {
                let state = fixture.state.lock().unwrap();
                assert!(state.inputs.is_empty() && state.captures.is_empty());
            }
            *fixture.site.clock.lock().unwrap() = Some(clock.clone());
            fixture.planes.approvals.write().unwrap().website_access =
                crate::website_access::WebsiteAccessMode::FullSite;
            let (fresh, cards) = fixture.snapshot(1, &tab, ALWAYS).await;
            assert_eq!(fresh["outcome"], "ok", "{fresh}");
            assert_eq!(cards.len(), 1);
            assert_eq!(
                rows(&store)[0].subject,
                GrantSubject::Domain("example.com".into())
            );
            assert_eq!(
                fixture.call(1, type_message(&tab, &fresh), "deny").await.0["outcome"],
                "ok"
            );
        } else {
            let granted = rows(&store);
            assert_eq!(granted.len(), 1);
            assert_eq!(granted[0].subject, GrantSubject::AllSites);
            assert_eq!(granted[0].granted_at_ms, T);
            assert_eq!(granted[0].expires_at_ms, None);
            assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
            assert!(cards.is_empty());
            assert_eq!(
                fixture
                    .call(1, type_message(&tab, &snapshot), "deny")
                    .await
                    .0["outcome"],
                "ok"
            );
            clock.advance_ms(MINUTE);
            let (still_live, _) = fixture.snapshot(1, &tab, "deny").await;
            assert_eq!(still_live["outcome"], "ok", "{still_live}");
            assert_eq!(rows(&store), granted);
        }
        assert_eq!(fixture.state.lock().unwrap().inputs, CHECKED_TYPING);
    }
}

#[tokio::test]
async fn newer_receipt_blocks_earlier_always_after_revoke_prune_and_restart() {
    const PORT_ORIGIN: &str = "https://example.com:8443";
    for remove in ["no removal", "revoke", "expire and prune"] {
        let (store, clock, uptime) = timed_store_at(T);
        let mut older = saved_card("el_older", PORT_ORIGIN, WebsiteAccessOffer::Full, &[ALWAYS]);
        older.session.scope_ref = "other-head".into();
        let newer = saved_card("el_newer", PORT_ORIGIN, WebsiteAccessOffer::Browse, &[SITE]);
        let mut initial = vec![older, newer];
        for n in 0..40 {
            let mut unrelated = saved_card(
                &format!("el_finished_{n}"),
                "https://example.org",
                WebsiteAccessOffer::Browse,
                &[SITE],
            );
            unrelated.kind = CardKind::AppControl;
            unrelated.session.scope_ref = "unrelated".into();
            unrelated.applied = true;
            unrelated.lifecycle = CardLifecycle {
                raised_at_ms: Some(T + n),
                acked: true,
                reported: true,
                ..Default::default()
            };
            initial.push(unrelated);
        }
        let before = detach_offers(&store, &initial, None).await;
        clock.advance_ms(2);
        drain(
            &before,
            vec![answer_accepted(&store, "el_newer", SITE, Some(T + 1))],
        )
        .await;
        let newest = rows(&store).pop().unwrap();
        assert_eq!(newest.max_level, 2);
        match remove {
            "no removal" => {}
            "revoke" => assert!(store.revoke(&newest.id, store.now_ms()).unwrap()),
            "expire and prune" => {
                // The elapsed lease ends; an unrelated write follows. Wall
                // time no longer prunes the dead row, which stays in memory
                // only as ordering evidence and grants nothing.
                clock.advance_ms(31 * MINUTE);
                uptime.advance_ms(31 * MINUTE);
                super::agent_enforcement::approve_level(
                    &store,
                    BrowserTarget::UserBrowser,
                    GrantSubject::Origin("https://example.org".into()),
                    2,
                )
                .await;
                assert!(rows(&store).iter().all(|row| row.id != newest.id));
            }
            _ => unreachable!(),
        }
        before
            .planes
            .consent
            .forget_session(&this_session())
            .unwrap();
        before.planes.consent.forget(&["el_newer".into()]);
        let registry = FileRegistryStore::new(before.registry.join("registry.json"));
        let saved = registry.load().unwrap();
        assert!(saved
            .iter()
            .any(|card| card.elicitation_id == "el_newer" && card.applied));
        let kept_unrelated = saved
            .iter()
            .filter(|card| card.elicitation_id.starts_with("el_finished_"))
            .count();
        assert_eq!(kept_unrelated, 32);
        let restarted = recovered(&store, &saved);
        restarted.separate_head(2);
        let prior = rows(&store);
        restarted
            .site
            .answers
            .lock()
            .unwrap()
            .push(answer("el_older", ALWAYS, Some(T)));
        crate::computer_grants_wire_tests::drain_call(&restarted.planes, 2, 1).await;
        assert_eq!(rows(&store), prior, "{remove}");
        let tab = restarted.claim(2).await;
        restarted
            .state
            .lock()
            .unwrap()
            .tabs
            .get_mut(&tab)
            .unwrap()
            .url = PORT_ORIGIN.into();
        let (read, _) = restarted.snapshot(2, &tab, "deny").await;
        if remove == "no removal" {
            assert_eq!(read["outcome"], "ok", "{read}");
            let (edit, _) = restarted.call(2, type_message(&tab, &read), "deny").await;
            assert_eq!(edit["reason"], "consent_declined", "{edit}");
        } else {
            assert_eq!(read["reason"], "consent_declined", "{read}");
        }
        assert!(
            restarted.state.lock().unwrap().inputs.is_empty(),
            "{remove}"
        );
        if remove == "revoke" {
            // A new human answer after observing the absence is not a replay.
            *restarted.site.clock.lock().unwrap() = Some(clock.clone());
            let (fresh, cards) = restarted
                .call(
                    2,
                    json!({"browser":"user","action":"open_grant",
                "origins":[PORT_ORIGIN],"hazards":[],"severity_tier":3}),
                    SITE,
                )
                .await;
            assert_eq!(fresh["outcome"], "ok", "{fresh}");
            assert_eq!(cards.len(), 1);
            let [row] = rows(&store).try_into().unwrap();
            assert_ne!(row.id, newest.id);
            assert_eq!(row.max_level, 3);
        }
    }
}

#[tokio::test]
async fn only_a_strictly_later_answer_in_the_same_walk_replaces_a_recovered_row() {
    const PORT_ORIGIN: &str = "https://example.com:8443";
    for (time, second_walk, duplicate, expected) in [
        (T + 1, false, false, 2),
        (T, false, false, 4),
        (T + 1, true, false, 4),
        (T + 1, false, true, 4),
    ] {
        let (store, clock) = store_at(T);
        let old = saved_card("el_old", PORT_ORIGIN, WebsiteAccessOffer::Full, &[ALWAYS]);
        let new = saved_card("el_next", PORT_ORIGIN, WebsiteAccessOffer::Browse, &[SITE]);
        let unrelated = saved_card(
            "el_other",
            "https://example.org",
            WebsiteAccessOffer::Edit,
            &[SITE],
        );
        let fixture = detach_offers(&store, &[old, new, unrelated], None).await;
        clock.advance_ms(2);
        let first = answer("el_old", ALWAYS, Some(T));
        let second = answer_accepted(&store, "el_next", SITE, Some(time));
        let mut next = vec![
            second.clone(),
            answer_accepted(&store, "el_other", SITE, Some(time)),
        ];
        if second_walk {
            drain(&fixture, vec![first]).await;
        } else {
            next.insert(0, first);
        }
        if duplicate {
            next.push(second);
        }
        drain(&fixture, next).await;
        let granted = rows(&store);
        assert_eq!(granted.len(), 2);
        let row = granted
            .iter()
            .find(|row| row.subject == GrantSubject::Origin(PORT_ORIGIN.into()))
            .unwrap();
        assert_eq!(row.max_level, expected, "{time} {second_walk} {duplicate}");
        assert_eq!(
            row.expires_at_ms,
            (expected == 2).then_some(T + 2 + 30 * MINUTE)
        );
        assert_eq!(
            row.card_ref.as_deref(),
            Some(if expected == 2 { "el_next" } else { "el_old" })
        );
    }
}

#[tokio::test]
async fn pagination_keeps_order_only_until_the_end_of_the_same_answers_walk() {
    const PORT_ORIGIN: &str = "https://example.com:8443";
    for duplicate in [false, true] {
        let (store, clock) = store_at(T);
        let old = saved_card("el_old", PORT_ORIGIN, WebsiteAccessOffer::Full, &[ALWAYS]);
        let next = saved_card("el_next", PORT_ORIGIN, WebsiteAccessOffer::Browse, &[SITE]);
        let script = ScriptedCingulate::new()
            .accept_execution_reports()
            .advertise_answer_uptime();
        let fixture = detach_offers(&store, &[old, next], Some(&script)).await;
        clock.advance_ms(2);
        let old_answer = answer("el_old", ALWAYS, Some(T));
        let next_answer = answer_accepted(&store, "el_next", SITE, Some(T + 1));
        script
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[old_answer],"cursor":1,"continuation":1})),
            )
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[next_answer],"cursor":2,
                "continuation":if duplicate { Some(2) } else { None }})),
            );
        if duplicate {
            script.then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[next_answer],"cursor":3})),
            );
        }
        script.then(wire::CONSENT_ACK, Reply::Result(json!({"ok":true})));
        crate::computer_grants_wire_tests::drain_call(&fixture.planes, 1, 1).await;
        let [row] = rows(&store).try_into().unwrap();
        assert_eq!(row.max_level, if duplicate { 4 } else { 2 });
        assert_eq!(
            script
                .methods()
                .iter()
                .filter(|method| *method == wire::CONSENT_ANSWERS)
                .count(),
            if duplicate { 3 } else { 2 }
        );
    }
}

#[tokio::test]
async fn a_held_edit_revalidates_the_replaced_row_ceiling_and_expiry_before_dispatch() {
    const PORT_ORIGIN: &str = "https://example.com:8443";
    for (level, pass_expiry) in [
        (WebsiteAccessOffer::Browse, false),
        (WebsiteAccessOffer::Edit, true),
    ] {
        let (store, clock, uptime) = timed_store_at(T);
        let old = saved_card("el_full", PORT_ORIGIN, WebsiteAccessOffer::Full, &[ALWAYS]);
        let next = saved_card("el_next", PORT_ORIGIN, level, &[SITE]);
        let fixture = detach_offers(&store, &[old, next], None).await;
        clock.advance_ms(2);
        let approved_full = answer("el_full", ALWAYS, Some(T));
        drain(&fixture, vec![approved_full.clone()]).await;
        let previous = rows(&store).pop().unwrap();
        assert_eq!(previous.max_level, 4);
        assert_eq!(previous.expires_at_ms, None);
        let tab = fixture.claim(1).await;
        fixture
            .state
            .lock()
            .unwrap()
            .tabs
            .get_mut(&tab)
            .unwrap()
            .url = PORT_ORIGIN.into();
        let (snapshot, _) = fixture.snapshot(1, &tab, "deny").await;
        let observed = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        fixture.state.lock().unwrap().pause_flattened_reply = Some(PauseFlattenedReply {
            until: 2, // The first capture classifies; the second rechecks before CDP input.
            observed: observed.clone(),
            resume: resume.clone(),
        });
        let held = fixture.start_arbitrated(type_message(&tab, &snapshot));
        tokio::time::timeout(HANG_GUARD, observed.notified())
            .await
            .unwrap();
        drain(
            &fixture,
            vec![
                approved_full,
                answer_accepted(&store, "el_next", SITE, Some(T + 1)),
            ],
        )
        .await;
        let current = rows(&store).pop().unwrap();
        assert_eq!(current.id, previous.id);
        assert_eq!(current.max_level, level.severity().tier);
        assert_eq!(current.expires_at_ms, Some(T + 2 + 30 * MINUTE));
        if pass_expiry {
            clock.advance_ms(30 * MINUTE);
            uptime.advance_ms(30 * MINUTE);
        }
        resume.notify_one();
        let reply = fixture.finish(held).await;
        assert_ne!(reply["outcome"], "ok", "{reply}");
        assert_eq!(reply["input_dispatched"], false, "{reply}");
        assert!(fixture.state.lock().unwrap().inputs.is_empty());
        let (after, _) = fixture.snapshot(1, &tab, "deny").await;
        if pass_expiry {
            assert_eq!(after["reason"], "consent_declined", "{after}");
        } else {
            assert_eq!(after["outcome"], "ok", "{after}");
        }
    }
}

#[tokio::test]
async fn a_request_cannot_attach_a_stale_offer_after_settlement_during_raise() {
    let (store, _) = store_at(T + 2);
    let newer = saved_card("el_newer", ORIGIN, WebsiteAccessOffer::Browse, &[SITE]);
    let mut raising_card = saved_card("el_in_flight", ORIGIN, WebsiteAccessOffer::Full, &[SITE]);
    raising_card.session.scope_ref = "other-head".into();
    let intent = raising_card.lifecycle.user_browser_grant.take().unwrap();
    let fixture = detach_offers(&store, &[newer, raising_card.clone()], None).await;
    let desk = &fixture.planes.consent;
    let raising = desk
        .begin_website_raise(
            &raising_card.session,
            &raising_card.subject,
            &raising_card.grant_ids,
            &intent,
            &store,
        )
        .unwrap();
    drain(
        &fixture,
        vec![answer_accepted(&store, "el_newer", SITE, Some(T + 1))],
    )
    .await;
    assert!(raising.register(&raising_card, &store).is_err());
    let cannot_join = desk.open_card_for(&raising_card.session, &raising_card.subject);
    assert!(cannot_join.is_none());
    assert!(desk
        .raised("el_in_flight")
        .unwrap()
        .lifecycle
        .user_browser_grant
        .is_none());
    assert_eq!(rows(&store)[0].max_level, 2);
}

#[tokio::test]
async fn a_failed_row_write_leaves_a_consumed_receipt_and_replay_cannot_dispatch() {
    use crate::agent_grants::{
        AgentGrantStorage, AgentGrantStoreError, AgentGrantStoreState, InMemoryAgentGrantStorage,
        LegacyGrantSource,
    };

    #[derive(Default)]
    struct FailFirstWrite {
        tried: std::sync::atomic::AtomicBool,
        storage: InMemoryAgentGrantStorage,
    }
    impl LegacyGrantSource for FailFirstWrite {
        fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
            Ok(AgentGrantStoreState::default())
        }
    }
    impl AgentGrantStorage for FailFirstWrite {
        fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
            self.storage.load()
        }
        fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
            if !self.tried.swap(true, Ordering::SeqCst) {
                return Err(AgentGrantStoreError::WriteFailed {
                    detail: "test storage refused the row".into(),
                });
            }
            self.storage.save(state)
        }
    }
    let storage = Arc::new(FailFirstWrite::default());
    let store = Arc::new(
        AgentGrants::open(storage.clone(), &*storage, Some("test-machine".into()))
            .with_clock(Arc::new(ManualWallClock::at(T + 1)))
            .with_test_website_clock(),
    );
    let card = saved_card("el_writer", ORIGIN, WebsiteAccessOffer::Full, &[SITE]);
    let first = detach_offers(&store, &[card], None).await;
    let approved = answer_accepted(&store, "el_writer", SITE, Some(T));
    drain(&first, vec![approved.clone()]).await;
    assert!(storage.tried.load(Ordering::SeqCst));
    assert!(rows(&store).is_empty());
    let saved = FileRegistryStore::new(first.registry.join("registry.json"))
        .load()
        .unwrap();
    let consumed = saved
        .iter()
        .find(|card| card.elicitation_id == "el_writer")
        .unwrap();
    assert!(consumed.applied && consumed.lifecycle.ack_owed);
    assert_eq!(consumed.lifecycle.settled_at_ms, Some(T));
    assert_eq!(consumed.lifecycle.answer_choice.as_deref(), Some(SITE));
    assert_eq!(
        consumed.lifecycle.website_effect,
        Some(WebsiteEffect::NotApplied)
    );
    let restarted = recovered(&store, &saved);
    drain(&restarted, vec![approved]).await;
    assert!(
        restarted
            .planes
            .consent
            .raised("el_writer")
            .unwrap()
            .lifecycle
            .acked
    );
    assert!(
        rows(&store).is_empty(),
        "replay retried a failed grant write"
    );
    let tab = restarted.claim(1).await;
    let (reply, _) = restarted.snapshot(1, &tab, "deny").await;
    assert_eq!(reply["reason"], "consent_declined", "{reply}");
    assert!(restarted.state.lock().unwrap().inputs.is_empty());
}

/// A grant store that lets 1 ms pass on a wall clock and an elapsed clock
/// during one write.
struct SlowSave(
    InMemoryAgentGrantStorage,
    std::sync::Mutex<Option<Arc<ManualWallClock>>>,
    std::sync::Mutex<Option<Arc<crate::agent_grants::TestWebsiteClock>>>,
);

impl AgentGrantStorage for SlowSave {
    fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
        self.0.load()
    }

    fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
        self.0.save(state)?;
        if let Some(clock) = self.1.lock().unwrap().take() {
            clock.advance_ms(1);
        }
        if let Some(clock) = self.2.lock().unwrap().take() {
            clock.advance_ms(1);
        }
        Ok(())
    }
}

impl LegacyGrantSource for SlowSave {
    fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
        Ok(AgentGrantStoreState::default())
    }
}

#[tokio::test]
async fn an_answer_that_expires_while_its_row_is_written_records_not_applied() {
    let clock = Arc::new(ManualWallClock::at(T + 2));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let storage = Arc::new(SlowSave(
        Default::default(),
        Default::default(),
        Default::default(),
    ));
    let store = Arc::new(
        AgentGrants::open(
            storage.clone(),
            storage.as_ref(),
            Some("test-machine".into()),
        )
        .with_clock(clock.clone())
        .with_fixture_clock(uptime.clone()),
    );
    let card = saved_card("el_late", ORIGIN, WebsiteAccessOffer::Edit, &[SITE, ALWAYS]);
    let fixture = detach_offers(&store, &[card], None).await;
    // Accepted now. One elapsed millisecond of its 30 minutes is left when
    // the write begins, and the write uses it up; the wall clock moves too.
    let answer = answer_accepted(&store, "el_late", SITE, Some(T));
    clock.advance_ms(T + 30 * MINUTE - 1 - store.now_ms());
    uptime.advance_ms(30 * MINUTE - 1);
    *storage.1.lock().unwrap() = Some(clock.clone());
    *storage.2.lock().unwrap() = Some(uptime.clone());
    drain(&fixture, vec![answer.clone()]).await;
    assert_eq!(store.now_ms(), T + 30 * MINUTE, "the write ran");
    assert!(rows(&store).is_empty());
    // The written row remains only as ordering evidence for later answers.
    let holder = GrantHolder::Head {
        agent_id: "test-project".into(),
    };
    let written = store
        .browser_answer_row(
            &holder,
            &GrantSubject::Origin(ORIGIN.into()),
            BrowserTarget::UserBrowser,
        )
        .unwrap()
        .unwrap();
    assert_eq!(written.card_ref.as_deref(), Some("el_late"));
    assert!(fixture.planes.consent.raised("el_late").unwrap().applied);
    assert_eq!(effect(&fixture, "el_late"), Some(WebsiteEffect::NotApplied));

    let commands = fixture.state.lock().unwrap().commands.len();
    drain(&fixture, vec![answer]).await;
    assert_eq!(effect(&fixture, "el_late"), Some(WebsiteEffect::NotApplied));
    assert_eq!(
        store
            .browser_answer_row(
                &holder,
                &GrantSubject::Origin(ORIGIN.into()),
                BrowserTarget::UserBrowser
            )
            .unwrap(),
        Some(written)
    );
    assert_eq!(fixture.state.lock().unwrap().commands.len(), commands);

    let tab = fixture.claim(1).await;
    let (reply, _) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(reply["reason"], "consent_declined", "{reply}");
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
}

#[tokio::test]
async fn always_on_a_trailing_dot_host_covers_the_page_that_asked() {
    for (origin, saved) in [
        (
            "https://shop.example.com.",
            GrantSubject::Origin("https://shop.example.com.".into()),
        ),
        (
            "https://shop.example.com",
            GrantSubject::Domain("example.com".into()),
        ),
    ] {
        let (store, _) = store_at(T);
        let offer = saved_card("el_always", origin, WebsiteAccessOffer::Browse, &[ALWAYS]);
        let fixture = detach_offers(&store, &[offer], None).await;
        drain(&fixture, vec![answer("el_always", ALWAYS, Some(T))]).await;
        let [row] = rows(&store).try_into().unwrap();
        assert_eq!(row.subject, saved, "{origin}");
        assert_eq!(row.expires_at_ms, None);
        fixture
            .state
            .lock()
            .unwrap()
            .tabs
            .get_mut("handed")
            .unwrap()
            .url = format!("{origin}/");
        let tab = fixture.claim(1).await;
        // The page that produced the card is covered without asking again.
        let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(snapshot["outcome"], "ok", "{origin}: {snapshot}");
        assert!(cards.is_empty(), "{origin}");
    }
}

/// The digest a service bound for the named Always choice on `origin` when
/// its rules gave that origin `domain` (`None`: the exact origin).
fn bound_always_scope(origin: &str, domain: Option<&str>) -> String {
    crate::permission_cards::website_subject::choice_scope_for(
        crate::website_grants::BrowserGrantChoice::OriginAlways,
        &[(origin, domain)],
    )
}

fn assert_saved_effect(fixture: &Fixture, id: &str, granted: bool) {
    use crate::cingulate_client::desk::WebsiteEffect;
    let card = saved_registry(fixture)
        .into_iter()
        .find(|card| card.elicitation_id == id)
        .unwrap();
    assert!(card.applied && card.lifecycle.answered, "{id}");
    match (granted, card.lifecycle.website_effect) {
        (true, Some(WebsiteEffect::Applied(_))) | (false, Some(WebsiteEffect::NotApplied)) => {}
        (_, effect) => panic!("{id}: granted={granted}, saved effect={effect:?}"),
    }
}

#[tokio::test]
async fn a_restored_always_offer_cannot_save_a_scope_its_card_did_not_show() {
    for (changed, selected) in [(false, ALWAYS), (true, ALWAYS), (true, PUBLIC_ALWAYS)] {
        let case = format!("changed={changed} {selected}");
        let (store, clock) = store_at(T - 1);
        let offer = saved_card(
            "el_old",
            ORIGIN,
            WebsiteAccessOffer::Edit,
            &[ALWAYS, PUBLIC_ALWAYS],
        );
        let mut registered = persisted_after_detach(&store, &[offer]).await;
        let intent = registered[0].lifecycle.user_browser_grant.as_ref().unwrap();
        // A genuine absence proof for both permanent choices.
        assert_eq!(intent.first_insert_choices, [ALWAYS, PUBLIC_ALWAYS]);
        if changed {
            // The card was raised by a service whose rules scoped the named
            // Always choice to the exact origin; today's rules would save the
            // whole registrable domain instead.
            let today = bound_always_scope(ORIGIN, Some("example.com"));
            let shown = registered[0]
                .subject
                .replace(&today, &bound_always_scope(ORIGIN, None));
            assert_ne!(shown, registered[0].subject);
            registered[0].subject = shown;
        }
        clock.advance_ms(MINUTE);
        let fixture = recovered(&store, &registered);
        fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
        drain(
            &fixture,
            vec![answer_accepted(&store, "el_old", selected, Some(T))],
        )
        .await;
        assert_saved_effect(&fixture, "el_old", !(changed && selected == ALWAYS));
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
        if changed && selected == ALWAYS {
            assert!(rows(&store).is_empty(), "{case}");
            assert!(
                fixture
                    .planes
                    .consent
                    .raised("el_old")
                    .is_none_or(|card| !card.applied
                        || card.lifecycle.user_browser_grant.is_none()),
                "{case}: an unproved answer must not become a receipt"
            );
            assert_eq!(snapshot["reason"], "consent_declined", "{snapshot}");
            assert_eq!(cards.len(), 1);
            {
                let state = fixture.state.lock().unwrap();
                assert!(state.inputs.is_empty() && state.captures.is_empty());
            }
            // A fresh request asks again, and only its own answer grants.
            *fixture.site.clock.lock().unwrap() = Some(clock.clone());
            let (fresh, cards) = fixture.snapshot(1, &tab, ALWAYS).await;
            assert_eq!(fresh["outcome"], "ok", "{fresh}");
            assert_eq!(cards.len(), 1);
            let [row] = rows(&store).try_into().unwrap();
            assert_eq!(row.subject, GrantSubject::Domain("example.com".into()));
            assert_ne!(row.card_ref.as_deref(), Some("el_old"));
        } else {
            let [row] = rows(&store).try_into().unwrap();
            assert_eq!(row.card_ref.as_deref(), Some("el_old"), "{case}");
            assert_eq!(row.granted_at_ms, T);
            assert_eq!(row.expires_at_ms, None);
            assert_eq!(
                row.subject,
                if selected == ALWAYS {
                    GrantSubject::Domain("example.com".into())
                } else {
                    GrantSubject::AllSites
                },
                "{case}"
            );
            assert_eq!(snapshot["outcome"], "ok", "{case}: {snapshot}");
            assert!(cards.is_empty(), "{case}");
        }
    }
}

#[tokio::test]
async fn a_consumed_answer_from_an_earlier_scope_rule_still_blocks_a_stale_first_insert() {
    const DOTTED: &str = "https://www.example.com.";
    for consumed in [false, true] {
        let (store, clock) = store_at(T - 1);
        let stale = saved_card("el_stale", ORIGIN, WebsiteAccessOffer::Edit, &[ALWAYS]);
        let mut registry = persisted_after_detach(&store, &[stale]).await;
        let intent = registered_intent(&registry, "el_stale");
        assert_eq!(intent.first_insert_choices, [ALWAYS]);
        if consumed {
            // A later answer, consumed by a service that still gave the
            // trailing-dot host the dotless domain. Its row is gone, but the
            // answer proves the domain was approved after the stale card.
            let mut answered =
                saved_card("el_consumed", DOTTED, WebsiteAccessOffer::Edit, &[ALWAYS]);
            let today = bound_always_scope(DOTTED, None);
            let shown = answered
                .subject
                .replace(&today, &bound_always_scope(DOTTED, Some("example.com")));
            assert_ne!(shown, answered.subject);
            answered.subject = shown;
            answered.applied = true;
            answered.lifecycle.answered = true;
            answered.lifecycle.answer_choice = Some(ALWAYS.into());
            answered.lifecycle.settled_at_ms = Some(T + 1);
            answered.lifecycle.raised_at_ms = Some(T);
            answered.lifecycle.deferred_use = false;
            registry.push(answered);
        }
        clock.advance_ms(MINUTE);
        let fixture = recovered(&store, &registry);
        drain(&fixture, vec![answer("el_stale", ALWAYS, Some(T))]).await;
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
        if consumed {
            assert!(rows(&store).is_empty());
            assert_eq!(snapshot["reason"], "consent_declined", "{snapshot}");
            assert_eq!(cards.len(), 1);
            assert!(fixture.state.lock().unwrap().inputs.is_empty());
        } else {
            let [row] = rows(&store).try_into().unwrap();
            assert_eq!(row.subject, GrantSubject::Domain("example.com".into()));
            assert_eq!(row.card_ref.as_deref(), Some("el_stale"));
            assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
            assert!(cards.is_empty());
        }
    }
}

fn registered_intent(cards: &[RaisedCard], id: &str) -> UserBrowserGrant {
    cards
        .iter()
        .find(|card| card.elicitation_id == id)
        .and_then(|card| card.lifecycle.user_browser_grant.clone())
        .unwrap()
}

/// After a restart, one answers walk delivers an earlier Always answer and
/// then a later Always answer for the same scope, so the later one finds the
/// earlier one's exact row and receipt and the walk proves their order. A
/// later card from before choices were bound to their scopes (a bare or
/// `:demand=` subject) never recorded which site its named Always choice
/// showed: it must not replace the earlier permission, and the next request
/// asks again. A bound card and the fixed-scope public choice still replace.
#[tokio::test]
async fn an_older_chrome_card_cannot_replace_a_named_always_permission_after_restart() {
    let bare = subject::user_browser_site(ORIGIN);
    let demand = format!("{bare}:demand=[3,[]]");
    for (form, older, selected) in [
        ("bare", Some(&bare), ALWAYS),
        ("demand", Some(&demand), ALWAYS),
        ("bound", None, ALWAYS),
        ("bare public", Some(&bare), PUBLIC_ALWAYS),
        ("demand public", Some(&demand), PUBLIC_ALWAYS),
    ] {
        let (store, clock) = store_at(T - 1);
        let earlier = saved_card(
            "el_earlier",
            ORIGIN,
            WebsiteAccessOffer::Browse,
            &[selected],
        );
        let mut later = saved_card("el_later", ORIGIN, WebsiteAccessOffer::Edit, &[selected]);
        if let Some(older) = older {
            later.subject = older.clone();
        }
        let pending = persisted_after_detach(&store, &[earlier, later.clone()]).await;
        clock.advance_ms(MINUTE);
        let fixture = recovered(&store, &pending);
        fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
        drain(
            &fixture,
            vec![
                answer_accepted(&store, "el_earlier", selected, Some(T)),
                answer_accepted(&store, "el_later", selected, Some(T + 1)),
            ],
        )
        .await;
        let refused = older.is_some() && selected == ALWAYS;
        let granted = rows(&store);
        let [row] = granted.clone().try_into().unwrap();
        assert_eq!(
            row.subject,
            if selected == ALWAYS {
                GrantSubject::Domain("example.com".into())
            } else {
                GrantSubject::AllSites
            },
            "{form}"
        );
        assert!(fixture.state.lock().unwrap().inputs.is_empty(), "{form}");
        let desk = &fixture.planes.consent;
        assert!(desk.open_card_for(&later.session, &later.subject).is_none());
        assert_saved_effect(&fixture, "el_later", !refused);
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(snapshot["outcome"], "ok", "{form}: {snapshot}");
        assert!(cards.is_empty(), "{form}");
        let args = type_message(&tab, &snapshot);
        if refused {
            assert_eq!(row.card_ref.as_deref(), Some("el_earlier"), "{form}");
            assert_eq!(row.max_level, 2, "{form}");
            assert!(
                desk.raised("el_earlier")
                    .is_some_and(|card| card.applied && card.lifecycle.user_browser_grant.is_some()),
                "{form}: the earlier receipt must be preserved"
            );
            assert!(
                desk.raised("el_later").is_none_or(
                    |card| !card.applied || card.lifecycle.user_browser_grant.is_none()
                ),
                "{form}: an unbound answer must not become a receipt"
            );
            let (held, cards) = fixture.call(1, args.clone(), "deny").await;
            assert_eq!(held["reason"], "consent_declined", "{form}: {held}");
            assert_eq!(cards.len(), 1, "{form}: the next request asks again");
            assert!(fixture.state.lock().unwrap().inputs.is_empty(), "{form}");
            assert_eq!(rows(&store), granted, "{form}");

            // A fresh request's own answer replaces the earlier permission.
            *fixture.site.clock.lock().unwrap() = Some(clock.clone());
            let (fresh, cards) = fixture.call(1, args, ALWAYS).await;
            assert_eq!(fresh["outcome"], "ok", "{form}: {fresh}");
            assert_eq!(cards.len(), 1, "{form}");
            let [row] = rows(&store).try_into().unwrap();
            assert_eq!(row.subject, GrantSubject::Domain("example.com".into()));
            assert!(row.max_level >= 3, "{form}");
            assert!(
                !matches!(row.card_ref.as_deref(), Some("el_earlier" | "el_later")),
                "{form}"
            );
        } else {
            assert_eq!(row.card_ref.as_deref(), Some("el_later"), "{form}");
            assert_eq!(row.max_level, 3, "{form}");
            let (typed, cards) = fixture.call(1, args, "deny").await;
            assert_eq!(typed["outcome"], "ok", "{form}: {typed}");
            assert!(cards.is_empty(), "{form}");
        }
        assert_eq!(
            fixture.state.lock().unwrap().inputs,
            CHECKED_TYPING,
            "{form}"
        );
    }
}

/// A store whose wall clock reads `T` and whose suspend-inclusive clock reads
/// one minute after boot, with both clocks kept for the test to advance.
fn elapsed_store() -> (
    Arc<AgentGrants>,
    Arc<ManualWallClock>,
    Arc<crate::agent_grants::TestWebsiteClock>,
) {
    let clock = Arc::new(ManualWallClock::at(T));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    uptime.set_ms(MINUTE);
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into()))
            .with_clock(clock.clone())
            .with_fixture_clock(uptime.clone()),
    );
    (store, clock, uptime)
}

fn screenshots(fixture: &Fixture) -> usize {
    fixture
        .state
        .lock()
        .unwrap()
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .filter(|step| step["method"] == "Page.captureScreenshot")
        .count()
}

/// A 30-minute answer ends 30 elapsed minutes after this computer accepted
/// it, whatever its wall stamp says, and its row never shows a later expiry
/// than the settlement's wall time plus the elapsed time left. Times are in
/// minutes after the request, on the suspend-inclusive clock (`elapsed`) and
/// the wall clock (`wall`).
#[tokio::test]
async fn a_timed_chrome_answer_ends_thirty_elapsed_minutes_after_it_was_accepted() {
    // (case, accepted elapsed, wall stamp, settled elapsed, settled wall,
    //  expiry elapsed, expiry wall)
    let cases = [
        // The wall clock ran fast when the answer was stamped and was right
        // again by the time the answer arrived.
        ("fast wall stamp", 10, 25, 26, 26, 40, 40),
        // Waiting for the person is not charged to the window.
        ("long wait before the answer", 20, 20, 21, 21, 50, 50),
        ("delayed delivery", 10, 10, 26, 26, 40, 40),
        // The wall clock did not count 16 minutes of sleep before delivery.
        ("suspend before delivery", 10, 10, 26, 10, 40, 24),
        // The wall clock read 15 minutes ahead at the request and was set
        // back after the answer.
        ("wall corrected back", 10, 10, 26, 11, 40, 25),
    ];
    for (case, accepted, stamped, settled_elapsed, settled_wall, end_elapsed, end_wall) in cases {
        for choice in [SITE, PUBLIC] {
            let case = format!("{case}, {choice}");
            let (store, clock, uptime) = elapsed_store();
            let card = saved_card("el_timed", ORIGIN, WebsiteAccessOffer::Edit, &[choice]);
            let fixture = detach_offers(&store, &[card], None).await;
            fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
            let mut approved = answer("el_timed", choice, Some(T + stamped * MINUTE));
            approved["answered_uptime_ms"] = json!(MINUTE + accepted * MINUTE);
            uptime.advance_ms(settled_elapsed * MINUTE);
            clock.advance_ms(settled_wall * MINUTE);
            drain(&fixture, vec![approved]).await;
            let [row] = rows(&store).try_into().unwrap();
            assert_eq!(row.granted_at_ms, T + settled_wall * MINUTE, "{case}");
            assert_eq!(row.expires_at_ms, Some(T + end_wall * MINUTE), "{case}");
            let Some(WebsiteEffect::Applied(effect)) = effect(&fixture, "el_timed") else {
                panic!("{case}: no applied effect");
            };
            assert_eq!(
                effect.expires_no_later_than_ms,
                Some(T + end_wall * MINUTE),
                "{case}"
            );

            // Both clocks advance together from here. One millisecond before
            // the end, reading and typing still work.
            let tab = fixture.claim(1).await;
            let left = (end_elapsed - settled_elapsed) * MINUTE;
            assert_eq!(left, (end_wall - settled_wall) * MINUTE, "{case}");
            uptime.advance_ms(left - 1);
            clock.advance_ms(left - 1);
            let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
            assert_eq!(snapshot["outcome"], "ok", "{case}: {snapshot}");
            assert!(cards.is_empty(), "{case}");
            let typed = fixture
                .call(1, type_message(&tab, &snapshot), "deny")
                .await
                .0;
            assert_eq!(typed["outcome"], "ok", "{case}: {typed}");
            assert_eq!(rows(&store).len(), 1, "{case}");

            // At the end nothing more reaches the page.
            uptime.advance_ms(1);
            clock.advance_ms(1);
            let shots = screenshots(&fixture);
            let (inputs, captures) = {
                let state = fixture.state.lock().unwrap();
                (state.inputs.len(), state.captures.len())
            };
            let (refused, _) = fixture.snapshot(1, &tab, "deny").await;
            assert_eq!(refused["reason"], "consent_declined", "{case}: {refused}");
            let (shot, _) = fixture
                .call(
                    1,
                    json!({"browser":"user","action":"screenshot","tab":tab}),
                    "deny",
                )
                .await;
            assert_ne!(shot["outcome"], "ok", "{case}: {shot}");
            let (typed, _) = fixture.call(1, type_message(&tab, &snapshot), "deny").await;
            assert_ne!(typed["outcome"], "ok", "{case}: {typed}");
            assert_eq!(typed["input_dispatched"], false, "{case}: {typed}");
            let state = fixture.state.lock().unwrap();
            assert_eq!(state.inputs.len(), inputs, "{case}");
            assert_eq!(state.captures.len(), captures, "{case}");
            drop(state);
            assert_eq!(screenshots(&fixture), shots, "{case}");
            assert!(rows(&store).is_empty(), "{case}");
        }
    }
}

/// Only a positive reading taken between the request and the settlement, at
/// the reading's own millisecond precision, can start a 30-minute window.
/// Without one the answer grants nothing, takes no action, records that it
/// was not applied, and the next request asks again.
#[tokio::test]
async fn a_timed_chrome_answer_without_usable_elapsed_evidence_grants_nothing() {
    // The request reads one minute after boot and the settlement 13 minutes.
    let cases = [
        ("missing", None, false),
        ("text", Some(json!("660000")), false),
        ("negative", Some(json!(-1)), false),
        ("fraction", Some(json!(660_000.5)), false),
        ("zero", Some(json!(0)), false),
        ("before the request", Some(json!(MINUTE - 1)), false),
        ("after the settlement", Some(json!(13 * MINUTE + 1)), false),
        ("overflowing", Some(json!(u64::MAX)), false),
        (
            "overflowing in nanoseconds",
            Some(json!(u64::MAX / 1_000_000)),
            false,
        ),
        ("the request's own millisecond", Some(json!(MINUTE)), true),
        (
            "the settlement's own millisecond",
            Some(json!(13 * MINUTE)),
            true,
        ),
        ("accepted between", Some(json!(11 * MINUTE)), true),
    ];
    for (case, reading, granted) in cases {
        let (store, clock, uptime) = elapsed_store();
        let card = saved_card("el_timed", ORIGIN, WebsiteAccessOffer::Edit, &[SITE]);
        let fixture = detach_offers(&store, &[card], None).await;
        let mut approved = answer("el_timed", SITE, Some(T + 10 * MINUTE));
        if let Some(reading) = reading {
            approved["answered_uptime_ms"] = reading;
        }
        uptime.advance_ms(12 * MINUTE);
        clock.advance_ms(12 * MINUTE);
        drain(&fixture, vec![approved]).await;
        let tab = fixture.claim(1).await;
        let (reply, cards) = fixture.snapshot(1, &tab, "deny").await;
        if granted {
            assert_eq!(reply["outcome"], "ok", "{case}: {reply}");
            assert!(cards.is_empty(), "{case}");
            assert_eq!(rows(&store).len(), 1, "{case}");
            continue;
        }
        assert!(rows(&store).is_empty(), "{case}");
        assert_eq!(
            effect(&fixture, "el_timed"),
            Some(WebsiteEffect::NotApplied),
            "{case}"
        );
        // The refused read raised a new card: the next request asks again.
        assert_eq!(reply["reason"], "consent_declined", "{case}: {reply}");
        assert_eq!(cards.len(), 1, "{case}");
        let state = fixture.state.lock().unwrap();
        assert!(
            state.inputs.is_empty() && state.captures.is_empty(),
            "{case}"
        );
    }
}

/// The elapsed reading is reported in whole milliseconds rounded down, and
/// the elapsed time left is rounded down onto the row's wall label, so
/// neither can lengthen the window. With the request read 0.4 ms past a
/// millisecond, the label shows 1 ms before 30 minutes after the answer; the
/// permission itself ends exactly 30 elapsed minutes after the reported
/// acceptance, and nothing more is read from that moment. The wall label
/// passing does not end it sooner.
#[tokio::test]
async fn a_fractional_millisecond_reading_ends_the_chrome_window_at_its_floor() {
    let (store, clock, uptime) = elapsed_store();
    uptime.advance_ns(400_000);
    let card = saved_card("el_timed", ORIGIN, WebsiteAccessOffer::Edit, &[SITE]);
    let fixture = detach_offers(&store, &[card], None).await;
    // Accepted 10 minutes after the request, at 11 minutes and 0.4 ms after
    // boot, which the record reports as 11 minutes.
    let mut approved = answer("el_timed", SITE, Some(T + 10 * MINUTE));
    approved["answered_uptime_ms"] = json!(11 * MINUTE);
    uptime.advance_ms(12 * MINUTE);
    clock.advance_ms(12 * MINUTE);
    drain(&fixture, vec![approved]).await;
    let [row] = rows(&store).try_into().unwrap();
    assert_eq!(row.expires_at_ms, Some(T + 40 * MINUTE - 1));
    let tab = fixture.claim(1).await;
    // The wall clock now reads the label; 1 ns is left on the elapsed clock.
    uptime.advance_ms(28 * MINUTE - 1);
    uptime.advance_ns(599_999);
    clock.advance_ms(28 * MINUTE - 1);
    let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert!(cards.is_empty());
    let captures = fixture.state.lock().unwrap().captures.len();
    uptime.advance_ns(1);
    let (refused, _) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(refused["reason"], "consent_declined", "{refused}");
    assert_eq!(fixture.state.lock().unwrap().captures.len(), captures);
    assert!(rows(&store).is_empty());
}
