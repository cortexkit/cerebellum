use super::*;
use crate::agent_grants::{AgentGrant, AgentGrants, BrowserTarget, GrantHolder, GrantSubject};
use crate::browser_standing_grants::ManualWallClock;
use crate::cingulate_client::desk::{CardLifecycle, RegistryStore, UserBrowserGrant};
use crate::website_access::WebsiteAccessOffer;

const MINUTE: u64 = 60_000;
pub(super) const T: u64 = 120 * MINUTE;
const SITE: &str = "allow_30m";
const ALWAYS: &str = "allow_origin_always";
const PUBLIC: &str = "allow_all_sites_30m";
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

pub(super) fn recovered(store: &Arc<AgentGrants>, cards: &[RaisedCard]) -> Fixture {
    let fixture = Fixture::with_saved_cards(None, Some(store.clone()), true, cards);
    fixture.state.lock().unwrap().top_level_only = true;
    fixture
}

fn persisted_at_raise(store: &Arc<AgentGrants>, cards: &[RaisedCard]) -> Vec<RaisedCard> {
    let before_registration: Vec<_> = cards
        .iter()
        .cloned()
        .map(|mut card| {
            if card.kind == CardKind::UserBrowserSite && !card.applied {
                card.lifecycle.user_browser_grant = None;
            }
            card
        })
        .collect();
    let raising = recovered(store, &before_registration);
    let desk = &raising.planes.consent;
    for offered in cards
        .iter()
        .filter(|card| card.kind == CardKind::UserBrowserSite && !card.applied)
    {
        let Some(intent) = &offered.lifecycle.user_browser_grant else {
            continue;
        };
        let lock = desk.settlement_lock(&offered.session);
        let _session = lock.try_lock().unwrap();
        let observation = desk
            .begin_website_raise(
                &offered.session,
                &offered.subject,
                &offered.grant_ids,
                intent,
                store,
            )
            .unwrap();
        let remote_card = desk.raised(&offered.elicitation_id).unwrap();
        observation.register(&remote_card, store).unwrap();
    }
    FileRegistryStore::new(raising.registry.join("registry.json"))
        .load()
        .unwrap()
}

fn recovered_after_raise(store: &Arc<AgentGrants>, cards: &[RaisedCard]) -> Fixture {
    recovered(store, &persisted_at_raise(store, cards))
}

fn rows(store: &AgentGrants) -> Vec<AgentGrant> {
    store.live_rows(None, store.now_ms()).unwrap()
}

pub(super) fn store_at(time: u64) -> (Arc<AgentGrants>, Arc<ManualWallClock>) {
    let clock = Arc::new(ManualWallClock::at(time));
    (
        Arc::new(AgentGrants::in_memory(Some("test-machine".into())).with_clock(clock.clone())),
        clock,
    )
}

async fn drain(fixture: &Fixture, records: Vec<Value>) {
    fixture.site.answers.lock().unwrap().extend(records);
    crate::computer_grants::tests::drain_call(&fixture.planes, 1, 1).await;
}

fn type_message(tab: &str, snapshot: &Value) -> Value {
    json!({"browser":"user","action":"type","tab":tab,"ref":reference(snapshot,"Message"),
        "text":"sample","clear_first":true})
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
        let fixture = recovered_after_raise(&store, &[card]);
        fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
        drain(&fixture, vec![answer("el_writer", choice, Some(T))]).await;
        let granted = rows(&store);
        assert_eq!(granted.len(), 1, "{level:?} {choice}");
        assert_eq!(granted[0].max_level, max_level);
        assert_eq!(granted[0].subject, subject);
        assert_eq!(granted[0].expires_at_ms, Some(T + 30 * MINUTE));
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
            assert_eq!(
                fixture.state.lock().unwrap().inputs,
                ["DOM.focus", "Input.insertText"]
            );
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
        let (store, _) = store_at(T + 1);
        let card = saved_card(
            "el_writer",
            ORIGIN,
            WebsiteAccessOffer::Full,
            &[SITE, PUBLIC],
        );
        let mut card = persisted_at_raise(&store, &[card]).pop().unwrap();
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
        drain(&fixture, vec![answer(recorded_id, SITE, time)]).await;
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
async fn rollback_a_recovered_answer_keeps_only_the_time_left_on_the_card() {
    for delay in [29, 31] {
        let (store, clock) = store_at(T + delay * MINUTE);
        let card = saved_card("el_writer", ORIGIN, WebsiteAccessOffer::Edit, &[SITE]);
        let fixture = recovered_after_raise(&store, &[card]);
        drain(&fixture, vec![answer("el_writer", SITE, Some(T))]).await;
        let tab = fixture.claim(1).await;
        if delay == 29 {
            assert_eq!(rows(&store)[0].granted_at_ms, T);
            assert_eq!(rows(&store)[0].expires_at_ms, Some(T + 30 * MINUTE));
            let (snapshot, _) = fixture.snapshot(1, &tab, "deny").await;
            assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
            assert_eq!(
                fixture
                    .call(1, type_message(&tab, &snapshot), "deny")
                    .await
                    .0["outcome"],
                "ok"
            );
            clock.advance_ms(MINUTE);
        }
        let count = fixture.state.lock().unwrap().inputs.len();
        let (expired, _) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(expired["reason"], "consent_declined", "{expired}");
        assert!(rows(&store).is_empty());
        assert_eq!(fixture.state.lock().unwrap().inputs.len(), count);
    }
}

#[tokio::test]
async fn restart_cannot_prove_a_legacy_card_was_first_after_a_revocation_with_no_receipt() {
    let (store, clock) = store_at(T + 2);
    let old_id = super::agent_enforcement::seed_level(
        &store,
        BrowserTarget::UserBrowser,
        GrantSubject::Domain("example.com".into()),
        3,
    );
    assert!(store.revoke(&old_id, store.now_ms()).unwrap());
    let mut pending = saved_card(
        "el_legacy_always",
        ORIGIN,
        WebsiteAccessOffer::Edit,
        &[SITE, ALWAYS],
    );
    let legacy_subject = format!("{}:demand=[1,[]]", subject::user_browser_site(ORIGIN));
    pending.subject = legacy_subject.clone();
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
    let (snapshot, cards) = fixture.snapshot(1, &tab, ALWAYS).await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert_eq!(cards.len(), 1);
    assert_eq!(rows(&store)[0].max_level, 3);
    let (typed, _) = fixture.call(1, type_message(&tab, &snapshot), "deny").await;
    assert_eq!(typed["outcome"], "ok", "{typed}");
    assert_eq!(
        fixture.state.lock().unwrap().inputs,
        ["DOM.focus", "Input.insertText"]
    );
}

#[tokio::test]
async fn restart_uses_only_the_choices_proven_to_be_first_when_the_offer_was_registered() {
    for selected in [ALWAYS, SITE] {
        let (store, clock) = store_at(T - 1);
        let prior = super::agent_enforcement::seed_level(
            &store,
            BrowserTarget::UserBrowser,
            GrantSubject::Domain("example.com".into()),
            3,
        );
        let mut offer = saved_card(
            "el_writer",
            ORIGIN,
            WebsiteAccessOffer::Full,
            &[SITE, ALWAYS],
        );
        // The raising caller cannot attest to absence: only the desk can.
        offer
            .lifecycle
            .user_browser_grant
            .as_mut()
            .unwrap()
            .first_insert_choices = vec![ALWAYS.into()];
        let registered = persisted_at_raise(&store, &[offer]);
        let intent = registered[0].lifecycle.user_browser_grant.as_ref().unwrap();
        assert_eq!(intent.first_insert_choices, [SITE]);
        assert!(store.revoke(&prior, store.now_ms()).unwrap());
        clock.advance_ms(29 * MINUTE + 1);
        let fixture = recovered(&store, &registered);
        drain(&fixture, vec![answer("el_writer", selected, Some(T))]).await;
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
            assert_eq!(granted[0].subject, GrantSubject::Origin(ORIGIN.into()));
            assert_eq!(granted[0].granted_at_ms, T);
            assert_eq!(granted[0].expires_at_ms, Some(T + 30 * MINUTE));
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
            let (expired, _) = fixture.snapshot(1, &tab, "deny").await;
            assert_eq!(expired["reason"], "consent_declined", "{expired}");
            assert!(rows(&store).is_empty());
        }
        assert_eq!(
            fixture.state.lock().unwrap().inputs,
            ["DOM.focus", "Input.insertText"]
        );
    }
}

#[tokio::test]
async fn newer_receipt_blocks_earlier_always_after_revoke_prune_and_restart() {
    const PORT_ORIGIN: &str = "https://example.com:8443";
    for remove in ["no removal", "revoke", "expire and prune"] {
        let (store, clock) = store_at(T + 2);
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
        let before = recovered_after_raise(&store, &initial);
        drain(&before, vec![answer("el_newer", SITE, Some(T + 1))]).await;
        let newest = rows(&store).pop().unwrap();
        assert_eq!(newest.max_level, 2);
        match remove {
            "no removal" => {}
            "revoke" => assert!(store.revoke(&newest.id, store.now_ms()).unwrap()),
            "expire and prune" => {
                clock.advance_ms(31 * MINUTE);
                super::agent_enforcement::seed_level(
                    &store,
                    BrowserTarget::UserBrowser,
                    GrantSubject::Origin("https://example.org".into()),
                    2,
                );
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
        crate::computer_grants::tests::drain_call(&restarted.planes, 2, 1).await;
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
        let (store, _) = store_at(T + 2);
        let old = saved_card("el_old", PORT_ORIGIN, WebsiteAccessOffer::Full, &[ALWAYS]);
        let new = saved_card("el_next", PORT_ORIGIN, WebsiteAccessOffer::Browse, &[SITE]);
        let unrelated = saved_card(
            "el_other",
            "https://example.org",
            WebsiteAccessOffer::Edit,
            &[SITE],
        );
        let fixture = recovered_after_raise(&store, &[old, new, unrelated]);
        let first = answer("el_old", ALWAYS, Some(T));
        let second = answer("el_next", SITE, Some(time));
        let mut next = vec![second.clone(), answer("el_other", SITE, Some(time))];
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
            (expected == 2).then_some(T + 1 + 30 * MINUTE)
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
        let (store, _) = store_at(T + 2);
        let old = saved_card("el_old", PORT_ORIGIN, WebsiteAccessOffer::Full, &[ALWAYS]);
        let next = saved_card("el_next", PORT_ORIGIN, WebsiteAccessOffer::Browse, &[SITE]);
        let script = ScriptedCingulate::new().accept_execution_reports();
        let fixture = Fixture::with_saved_cards(
            Some(Arc::new(script.clone())),
            Some(store.clone()),
            true,
            &persisted_at_raise(&store, &[old, next]),
        );
        let old_answer = answer("el_old", ALWAYS, Some(T));
        let next_answer = answer("el_next", SITE, Some(T + 1));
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
        crate::computer_grants::tests::drain_call(&fixture.planes, 1, 1).await;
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
        let (store, clock) = store_at(T + 2);
        let old = saved_card("el_full", PORT_ORIGIN, WebsiteAccessOffer::Full, &[ALWAYS]);
        let next = saved_card("el_next", PORT_ORIGIN, level, &[SITE]);
        let fixture = recovered_after_raise(&store, &[old, next]);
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
            vec![approved_full, answer("el_next", SITE, Some(T + 1))],
        )
        .await;
        let current = rows(&store).pop().unwrap();
        assert_eq!(current.id, previous.id);
        assert_eq!(current.max_level, level.severity().tier);
        assert_eq!(current.expires_at_ms, Some(T + 1 + 30 * MINUTE));
        if pass_expiry {
            clock.advance_ms(30 * MINUTE);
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
    let fixture = recovered_after_raise(&store, &[newer, raising_card.clone()]);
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
    drain(&fixture, vec![answer("el_newer", SITE, Some(T + 1))]).await;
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
            .with_clock(Arc::new(ManualWallClock::at(T + 1))),
    );
    let card = saved_card("el_writer", ORIGIN, WebsiteAccessOffer::Full, &[SITE]);
    let first = recovered_after_raise(&store, &[card]);
    let approved = answer("el_writer", SITE, Some(T));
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
