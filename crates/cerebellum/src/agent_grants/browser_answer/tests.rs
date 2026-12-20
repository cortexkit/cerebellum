use super::*;
use crate::agent_grants::{
    AgentGrantStorage, AgentGrantStoreState, BrowserTarget, GrantDemand, GrantHolder, GrantSubject,
    GrantUse, InMemoryAgentGrantStorage, LegacyGrantSource,
};
use crate::authorization::{
    HazardClass, Severity, COMPOSE, MUTATE_DURABLE, MUTATE_REVERSIBLE, OBSERVE,
};
use crate::browser_standing_grants::ManualWallClock;
use crate::permissions::RevokeOutcome;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

const MACHINE: &str = "test-machine";
const T: u64 = 10 * THIRTY_MINUTES_MS;
const SITE: &str = "https://example.com";
const OTHER: &str = "https://elsewhere.example";

#[derive(Default)]
struct CountedStorage {
    inner: InMemoryAgentGrantStorage,
    saves: AtomicUsize,
    fail_save: AtomicBool,
    suspend_on_save: std::sync::Mutex<Option<Arc<crate::agent_grants::TestWebsiteClock>>>,
    /// Advance this wall clock by 1 ms once, after the next successful save.
    advance_wall_on_save: std::sync::Mutex<Option<Arc<ManualWallClock>>>,
}

impl AgentGrantStorage for CountedStorage {
    fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
        self.inner.load()
    }

    fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
        self.saves.fetch_add(1, Ordering::Relaxed);
        if self.fail_save.load(Ordering::Relaxed) {
            return Err(AgentGrantStoreError::WriteFailed {
                detail: "test storage refused the write".into(),
            });
        }
        self.inner.save(state)?;
        if let Some(clock) = self.suspend_on_save.lock().unwrap().take() {
            clock.suspend_ms(1);
        }
        if let Some(clock) = self.advance_wall_on_save.lock().unwrap().take() {
            clock.advance_ms(1);
        }
        Ok(())
    }
}

fn open(storage: &Arc<CountedStorage>) -> AgentGrants {
    struct Empty;
    impl LegacyGrantSource for Empty {
        fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
            Ok(AgentGrantStoreState::default())
        }
    }
    AgentGrants::open(storage.clone(), &Empty, Some(MACHINE.into()))
        .with_clock(Arc::new(ManualWallClock::at(T)))
        .with_test_website_clock()
}

fn row(origin: &str, card: &str) -> AgentGrant {
    AgentGrant {
        id: String::new(),
        holder: GrantHolder::Head {
            agent_id: "head".into(),
        },
        subject: GrantSubject::Origin(origin.into()),
        browser_target: Some(BrowserTarget::UserBrowser),
        machine_uuid: MACHINE.into(),
        granted_at_ms: 0,
        expires_at_ms: None,
        card_ref: Some(card.into()),
        max_level: MUTATE_DURABLE,
        hazards: HazardClass::ALL.to_vec(),
        team_id: None,
        designated_requirement: None,
    }
}

fn prior(row: &AgentGrant, observed_at_ms: u64) -> BrowserAnswerAdmission<'_> {
    BrowserAnswerAdmission::Replace {
        previous: row,
        previous_answer_not_after_ms: observed_at_ms,
    }
}

#[test]
fn a_store_without_the_service_clock_refuses_timed_website_answers() {
    let store =
        AgentGrants::in_memory(Some(MACHINE.into())).with_clock(Arc::new(ManualWallClock::at(T)));
    let observed = store.observe_website_time();
    let settled = store.observe_website_time();
    assert_eq!(settled.wall_ms, T);
    let deadline = observed.deadline(&settled, settled.arrival_ns(), T, settled.accepted_ms());
    assert!(deadline.is_none());

    let mut temporary = row(SITE, "el-temporary");
    temporary.expires_at_ms = Some(T + THIRTY_MINUTES_MS);
    assert_eq!(
        store.apply_browser_answer(
            vec![(temporary, BrowserAnswerAdmission::Insert)],
            Some(T),
            T,
            deadline.as_ref(),
        ),
        Ok(BrowserAnswerWrite::NotApplied)
    );
    assert!(store.live_rows(None, T).unwrap().is_empty());

    assert!(matches!(
        store.apply_browser_answer(
            vec![(row(SITE, "el-always"), BrowserAnswerAdmission::Insert)],
            Some(T),
            T,
            None,
        ),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    assert_eq!(
        store.live_rows(None, T).unwrap()[0].card_ref.as_deref(),
        Some("el-always")
    );
}

#[test]
fn attaching_a_new_clock_cannot_restore_an_existing_lease_or_reuse_an_old_sample() {
    let store = open(&Arc::new(CountedStorage::default()));
    let mut site = row(SITE, "el-before");
    site.expires_at_ms = Some(T + THIRTY_MINUTES_MS);
    let observed = store.observe_website_time();
    let deadline = observed
        .deadline(&observed, observed.arrival_ns(), T, observed.accepted_ms())
        .unwrap();
    assert!(matches!(
        store.apply_browser_answer(
            vec![(site.clone(), BrowserAnswerAdmission::Insert)],
            Some(T),
            T,
            Some(&deadline),
        ),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    assert_eq!(store.live_rows(None, T).unwrap().len(), 1);

    let store = store.with_test_website_clock();
    assert!(store.live_rows(None, T).unwrap().is_empty());
    let now = store.observe_website_time();
    assert!(observed
        .deadline(&now, now.arrival_ns(), T, now.accepted_ms())
        .is_none());
    site.subject = GrantSubject::Origin(OTHER.into());
    assert_eq!(
        store.apply_browser_answer(
            vec![(site, BrowserAnswerAdmission::Insert)],
            Some(T),
            T,
            Some(&deadline),
        ),
        Ok(BrowserAnswerWrite::NotApplied)
    );
}

#[test]
fn unrelated_authorizations_do_not_sample_the_website_clock() {
    use cerebellum_core::clock::{MonoInstant, MonotonicClock};

    #[derive(Default)]
    struct CountingClock(AtomicUsize);
    impl MonotonicClock for CountingClock {
        fn now(&self) -> MonoInstant {
            // One millisecond, so an answer accepted now has a positive reading.
            MonoInstant::from_nanos(1_000_000)
        }

        fn suspend_inclusive_now(&self) -> MonoInstant {
            self.0.fetch_add(1, Ordering::Relaxed);
            self.now()
        }
    }

    let clock = Arc::new(CountingClock::default());
    let store =
        Arc::new(open(&Arc::new(CountedStorage::default())).with_lease_clock(clock.clone()));
    let mut site = row(SITE, "el-site");
    site.expires_at_ms = Some(T + THIRTY_MINUTES_MS);
    let holder = site.holder.clone();
    let time = store.observe_website_time();
    let deadline = time
        .deadline(&time, time.arrival_ns(), T, time.accepted_ms())
        .unwrap();
    assert!(matches!(
        store.apply_browser_answer(
            vec![(site, BrowserAnswerAdmission::Insert)],
            Some(T),
            T,
            Some(&deadline),
        ),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    let mut takeover = row(OTHER, "el-takeover");
    takeover.subject = GrantSubject::WholeComputer;
    takeover.browser_target = None;
    store.upsert(takeover, T).unwrap();

    let before = clock.0.load(Ordering::Relaxed);
    assert!(store.live_rows(Some("other-agent"), T).unwrap().is_empty());
    assert!(store
        .authorize(&holder, GrantDemand::Takeover)
        .unwrap()
        .is_live());
    assert_eq!(clock.0.load(Ordering::Relaxed), before);
    assert_eq!(
        store.live_rows(Some(holder.agent_id()), T).unwrap().len(),
        2
    );
    assert!(clock.0.load(Ordering::Relaxed) > before);
}

#[test]
fn restart_drops_timed_website_rows_but_keeps_always_and_app_rows() {
    let storage = Arc::new(CountedStorage::default());
    let store = open(&storage);
    let mut temporary = row(SITE, "el-site");
    temporary.browser_target = Some(BrowserTarget::AgentProfile);
    temporary.expires_at_ms = Some(T + THIRTY_MINUTES_MS);
    let mut public = row(SITE, "el-public");
    public.subject = GrantSubject::AllSites;
    public.expires_at_ms = temporary.expires_at_ms;
    public.max_level = COMPOSE;
    public.hazards.clear();
    for candidate in [temporary, public] {
        let time = store.observe_website_time();
        let deadline = time
            .deadline(&time, time.arrival_ns(), T, time.accepted_ms())
            .unwrap();
        assert!(matches!(
            store.apply_browser_answer(
                vec![(candidate, BrowserAnswerAdmission::Insert)],
                Some(T),
                T,
                Some(&deadline)
            ),
            Ok(BrowserAnswerWrite::Applied(_)),
        ));
    }
    store.upsert(row(OTHER, "el-always"), T).unwrap();
    let mut app = row(OTHER, "el-app");
    app.subject = GrantSubject::App("com.example.Editor".into());
    app.browser_target = None;
    app.expires_at_ms = Some(T + THIRTY_MINUTES_MS);
    store.upsert(app, T).unwrap();
    assert_eq!(store.live_rows(None, T).unwrap().len(), 4);
    drop(store);

    let restarted = open(&storage);
    let rows = restarted.live_rows(None, T + 1).unwrap();
    assert_eq!(
        rows.len(),
        2,
        "temporary website permission survived restart"
    );
    assert!(rows
        .iter()
        .any(|row| row.card_ref.as_deref() == Some("el-always")));
    assert!(rows
        .iter()
        .any(|row| row.card_ref.as_deref() == Some("el-app")));
    assert_eq!(
        storage.saves.load(Ordering::Relaxed),
        4,
        "startup must not save"
    );
}

#[test]
fn a_fresh_answer_replaces_only_the_same_identity_without_extending_expiry() {
    let storage = Arc::new(CountedStorage::default());
    let clock = Arc::new(ManualWallClock::at(T));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = open(&storage)
        .with_clock(clock.clone())
        .with_lease_clock(uptime.clone());
    let mut domain = row(SITE, "el-domain");
    domain.subject = GrantSubject::Domain("example.com".into());
    let mut agent = row(SITE, "el-agent");
    agent.browser_target = Some(BrowserTarget::AgentProfile);
    let id = store.upsert(row(SITE, "el-full"), T).unwrap();
    store.upsert(domain, T).unwrap();
    store.upsert(agent, T).unwrap();
    let old = store
        .live_rows(None, T)
        .unwrap()
        .into_iter()
        .find(|row| row.id == id)
        .unwrap();
    let mut browse = row(SITE, "el-browse");
    browse.max_level = COMPOSE;
    browse.hazards.clear();
    let answered = T + 1;
    let expiry = answered + THIRTY_MINUTES_MS;
    browse.expires_at_ms = Some(expiry);
    let request = store.observe_website_time();
    uptime.advance_ms(answered - T);
    let accepted = store.accepted_uptime_ms();
    let delivered = answered + 29 * 60 * 1000;
    uptime.advance_ms(delivered - answered);
    clock.advance_ms(delivered - T);
    let delivery = store.observe_website_time();
    let deadline = request
        .deadline(&delivery, delivery.arrival_ns(), answered, accepted)
        .unwrap();
    assert_eq!(
        store.apply_browser_answer(
            vec![(browse.clone(), prior(&old, T))],
            Some(answered),
            delivered,
            Some(&deadline),
        ),
        Ok(BrowserAnswerWrite::Applied(vec![id.clone()])),
    );
    browse.id = id.clone();
    browse.granted_at_ms = delivered;
    let rows = store.live_rows(None, delivered).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows.iter().find(|row| row.id == id), Some(&browse));
    let edit = GrantDemand::Browser {
        target: BrowserTarget::UserBrowser,
        origin: SITE.into(),
        severity: Severity::new(3, false, false),
        hazards: Default::default(),
    };
    assert!(!edit.covers(&browse));
    drop(store);
    let remaining = open(&storage).live_rows(None, expiry).unwrap();
    assert_eq!(remaining.len(), 2);
    assert!(remaining.iter().all(|row| row.id != id));
}

#[test]
fn timestamped_revoke_removes_a_replacement_accepted_before_the_request() {
    check_replacement_revoke(T + 1, T + 4, T + 2, false, false);
}

#[test]
fn timestamped_revoke_removes_a_replacement_accepted_after_the_request_stamp() {
    // The answer's stamp is ahead of the revoke's, even though the row's
    // recorded start time (when it settled) is behind the revoke's stamp.
    check_replacement_revoke(T + 3, T + 1, T + 2, false, false);
}

#[test]
fn timestamped_revoke_removes_a_timed_replacement_after_wall_clock_setback() {
    check_replacement_revoke(T + 3, T + 4, T + 2, false, true);
}

#[test]
fn timestamped_revoke_removes_an_always_replacement_after_wall_clock_setback() {
    check_replacement_revoke(T + 3, T + 4, T + 2, true, true);
}

fn check_replacement_revoke(
    acceptance_wall: u64,
    settlement_wall: u64,
    revoke_stamp: u64,
    always: bool,
    set_wall_back_before_revoke: bool,
) {
    let wall = Arc::new(ManualWallClock::at(T));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = open(&Arc::new(CountedStorage::default()))
        .with_clock(wall.clone())
        .with_lease_clock(uptime.clone());
    let id = store.upsert(row(SITE, "el-old"), T).unwrap();
    let old = &store.live_rows(None, T).unwrap()[0];
    let request = store.observe_website_time();

    wall.set_ms_for_test(acceptance_wall);
    uptime.advance_ms(acceptance_wall - T);
    let accepted = store.observe_website_time();
    uptime.advance_ms(4 - (acceptance_wall - T));
    wall.set_ms_for_test(settlement_wall);
    let settled = store.observe_website_time();
    let deadline = (!always).then(|| {
        request
            .deadline(
                &settled,
                settled.arrival_ns(),
                accepted.wall_ms,
                accepted.accepted_ms(),
            )
            .unwrap()
    });
    let mut replacement = row(SITE, "el-replacement");
    replacement.expires_at_ms = deadline.as_ref().map(WebsiteDeadline::wall_ms);
    assert_eq!(
        store.apply_browser_answer(
            vec![(replacement, prior(old, T))],
            Some(accepted.wall_ms),
            settlement_wall,
            deadline.as_ref(),
        ),
        Ok(BrowserAnswerWrite::Applied(vec![id.clone()])),
    );
    let installed = store.live_rows(None, settlement_wall).unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(
        installed[0].granted_at_ms,
        if always {
            acceptance_wall
        } else {
            settlement_wall
        }
    );
    if set_wall_back_before_revoke {
        wall.set_ms_for_test(revoke_stamp);
        uptime.advance_ms(1);
    }
    let now = store.now_ms();
    assert_eq!(store.live_rows(None, now).unwrap(), installed);
    assert_eq!(
        store.revoke_with_stopping(&id, now, Some(revoke_stamp), |_| panic!(
            "website withdrawal is not whole-computer"
        )),
        Ok((RevokeOutcome::Revoked, false)),
    );
    assert!(store.live_rows(None, now).unwrap().is_empty());
}

#[test]
fn timestamped_revoke_removes_a_timed_grant_without_an_acceptance_wall_stamp() {
    let wall = Arc::new(ManualWallClock::at(T));
    let store = open(&Arc::new(CountedStorage::default())).with_clock(wall.clone());
    let raised = store.observe_website_time();
    wall.advance_ms(1);
    let settled = store.observe_website_time();
    let deadline = raised
        .deadline(
            &settled,
            settled.arrival_ns(),
            raised.wall_ms,
            settled.accepted_ms(),
        )
        .unwrap();
    let mut legacy = row(SITE, "el-legacy");
    legacy.granted_at_ms = deadline.granted_at_ms;
    legacy.expires_at_ms = Some(deadline.wall_ms());
    let BrowserAnswerWrite::Applied(ids) = store
        .insert_legacy_browser_answers(
            vec![legacy],
            raised.wall_ms,
            settled.wall_ms,
            Some(&deadline),
        )
        .unwrap()
    else {
        panic!("expected a timed legacy first insert");
    };
    // After a wall-clock setback, both the settlement label and the card's
    // raise time are later than the cutoff. Neither proves a new acceptance.
    wall.set_ms_for_test(T - 1);
    let requested = store.now_ms();
    assert_eq!(store.live_rows(None, requested).unwrap().len(), 1);
    assert_eq!(
        store.revoke_with_stopping(&ids[0], requested, Some(requested), |_| panic!(
            "website withdrawal is not whole-computer"
        )),
        Ok((RevokeOutcome::Revoked, false)),
    );
    assert!(store.live_rows(None, requested).unwrap().is_empty());
}

#[test]
fn older_equal_and_unordered_answers_never_write_including_after_restart() {
    let storage = Arc::new(CountedStorage::default());
    let store = open(&storage);
    let mut later = row(SITE, "el-later");
    later.max_level = COMPOSE;
    later.hazards.clear();
    assert!(matches!(
        store.apply_browser_answer(
            vec![(later.clone(), BrowserAnswerAdmission::Insert)],
            Some(T + 1),
            T + 1,
            None,
        ),
        Ok(BrowserAnswerWrite::Applied(_)),
    ));
    let current = &store.live_rows(None, T + 2).unwrap()[0];
    drop(store);

    let store = open(&storage);
    for answered in [Some(T), Some(T + 1), None, Some(T + 3)] {
        assert_eq!(
            store.apply_browser_answer(
                vec![(row(SITE, "el-unordered"), prior(current, T + 1))],
                answered,
                T + 2,
                None,
            ),
            Ok(BrowserAnswerWrite::NotApplied),
        );
    }
    assert_eq!(
        store.apply_browser_answer(
            vec![(later, BrowserAnswerAdmission::Unproven)],
            Some(T + 1),
            T + 2,
            None,
        ),
        Ok(BrowserAnswerWrite::AlreadyApplied),
    );
    assert_eq!(storage.saves.load(Ordering::Relaxed), 1);
    assert_eq!(
        store.live_rows(None, T + 2).unwrap(),
        std::slice::from_ref(current),
    );
}

#[test]
fn a_legacy_lower_bound_and_absence_are_not_admission_proof() {
    let storage = Arc::new(CountedStorage::default());
    let store = open(&storage);
    let mut legacy = row(SITE, "el-legacy");
    // When the consent service omitted the answer time, the legacy session
    // drain could bound a temporary grant's expiry from the card's raise time.
    legacy.granted_at_ms = T;
    legacy.expires_at_ms = Some(T + THIRTY_MINUTES_MS);
    let time = store.observe_website_time();
    let deadline = time
        .deadline(&time, time.arrival_ns(), T, time.accepted_ms())
        .unwrap();
    let BrowserAnswerWrite::Applied(ids) = store
        .insert_legacy_browser_answer(legacy, T + 10, Some(&deadline))
        .unwrap()
    else {
        panic!("expected a timed legacy first insert");
    };
    let id = &ids[0];
    let old = &store.live_rows(None, T + 10).unwrap()[0];
    for admission in [
        BrowserAnswerAdmission::Unproven,
        BrowserAnswerAdmission::Insert,
    ] {
        assert_eq!(
            store.apply_browser_answer(
                vec![(row(SITE, "el-stale"), admission)],
                Some(T + 1),
                T + 10,
                None,
            ),
            Ok(BrowserAnswerWrite::NotApplied),
        );
    }
    assert_eq!(storage.saves.load(Ordering::Relaxed), 1);

    assert!(store.revoke(id, T + 10).unwrap());
    for admission in [BrowserAnswerAdmission::Unproven, prior(old, T + 10)] {
        assert_eq!(
            store.apply_browser_answer(
                vec![(row(SITE, "el-legacy"), admission)],
                Some(T + 11),
                T + 11,
                None,
            ),
            Ok(BrowserAnswerWrite::NotApplied),
        );
    }
    assert_eq!(storage.saves.load(Ordering::Relaxed), 2);
    assert!(store.live_rows(None, T + 11).unwrap().is_empty());
}

#[test]
fn a_stale_snapshot_leaves_every_site_in_a_batch_unchanged() {
    let storage = Arc::new(CountedStorage::default());
    let store = open(&storage);
    store.upsert(row(SITE, "el-prior"), T).unwrap();
    let original = &store.live_rows(None, T).unwrap()[0];
    store.upsert(row(SITE, "el-current"), T + 1).unwrap();
    assert_eq!(
        store.apply_browser_answer(
            vec![
                (row(OTHER, "el-batch"), BrowserAnswerAdmission::Insert),
                (row(SITE, "el-batch"), prior(original, T)),
            ],
            Some(T + 2),
            T + 3,
            None,
        ),
        Ok(BrowserAnswerWrite::NotApplied),
    );
    let current = store.live_rows(None, T + 3).unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].card_ref.as_deref(), Some("el-current"));
    assert_eq!(storage.saves.load(Ordering::Relaxed), 2);
}

#[test]
fn multi_site_write_publishes_all_or_none_and_does_not_restore_a_partial_replay() {
    let storage = Arc::new(CountedStorage::default());
    let store = open(&storage);
    let batch = || {
        vec![
            (row(SITE, "el-batch"), BrowserAnswerAdmission::Insert),
            (row(OTHER, "el-batch"), BrowserAnswerAdmission::Insert),
        ]
    };
    storage.fail_save.store(true, Ordering::Relaxed);
    assert!(matches!(
        store.apply_browser_answer(batch(), Some(T), T, None),
        Err(AgentGrantStoreError::WriteFailed { .. }),
    ));
    assert!(store.live_rows(None, T).unwrap().is_empty());
    assert!(storage.load().unwrap().is_none());

    storage.fail_save.store(false, Ordering::Relaxed);
    let BrowserAnswerWrite::Applied(ids) = store
        .apply_browser_answer(batch(), Some(T), T, None)
        .unwrap()
    else {
        panic!("expected both sites to be recorded");
    };
    assert_eq!(ids.len(), 2);
    assert_eq!(storage.saves.load(Ordering::Relaxed), 2);
    assert!(store.revoke(&ids[0], T + 1).unwrap());
    assert_eq!(
        store.apply_browser_answer(batch(), Some(T), T + 1, None),
        Ok(BrowserAnswerWrite::NotApplied)
    );
    assert_eq!(storage.saves.load(Ordering::Relaxed), 3);
    let remaining = store.live_rows(None, T + 1).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, ids[1]);
}

#[test]
fn a_temporary_answer_cannot_write_after_expiry_or_extend_from_delivery() {
    let storage = Arc::new(CountedStorage::default());
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = open(&storage).with_lease_clock(uptime.clone());
    let mut temporary = row(SITE, "el-temp");
    let expiry = T + THIRTY_MINUTES_MS;
    let time = store.observe_website_time();
    let deadline = time
        .deadline(&time, time.arrival_ns(), T, time.accepted_ms())
        .unwrap();
    // A row label later than 30 minutes after the answer is refused.
    temporary.expires_at_ms = Some(expiry + 1);
    assert_eq!(
        store.apply_browser_answer(
            vec![(temporary.clone(), BrowserAnswerAdmission::Insert)],
            Some(T),
            T + 1,
            Some(&deadline),
        ),
        Ok(BrowserAnswerWrite::NotApplied),
    );
    // Delivery once the elapsed deadline has passed is refused, even though
    // the wall clock still reads the answer time.
    temporary.expires_at_ms = Some(expiry);
    uptime.advance_ms(THIRTY_MINUTES_MS);
    assert_eq!(
        store.apply_browser_answer(
            vec![(temporary.clone(), BrowserAnswerAdmission::Insert)],
            Some(T),
            T,
            Some(&deadline),
        ),
        Ok(BrowserAnswerWrite::NotApplied),
    );
    assert_eq!(storage.saves.load(Ordering::Relaxed), 0);
}

#[test]
fn a_temporary_answer_delivered_at_its_wall_expiry_still_writes_its_elapsed_lease() {
    let storage = Arc::new(CountedStorage::default());
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(open(&storage).with_lease_clock(uptime.clone()));
    let mut temporary = row(SITE, "el-temp");
    let expiry = T + THIRTY_MINUTES_MS;
    temporary.expires_at_ms = Some(expiry);
    let time = store.observe_website_time();
    let deadline = time
        .deadline(&time, time.arrival_ns(), T, time.accepted_ms())
        .unwrap();
    // The wall clock says the row's label has passed; the elapsed clock has
    // not moved, so the lease is written and usable.
    assert!(matches!(
        store.apply_browser_answer(
            vec![(temporary.clone(), BrowserAnswerAdmission::Insert)],
            Some(T),
            expiry,
            Some(&deadline),
        ),
        Ok(BrowserAnswerWrite::Applied(_)),
    ));
    let demand = GrantDemand::Browser {
        target: BrowserTarget::UserBrowser,
        origin: SITE.into(),
        severity: Severity::new(COMPOSE, false, false),
        hazards: Default::default(),
    };
    let used = store.authorize(&temporary.holder, demand.clone()).unwrap();
    // The lease ends 30 minutes after the acceptance reading, exclusive.
    uptime.advance_ms(THIRTY_MINUTES_MS - 1);
    assert!(used.is_live());
    uptime.advance_ms(1);
    assert!(!used.is_live());
    assert!(store.authorize(&temporary.holder, demand).is_none());
}

#[test]
fn failed_replacement_and_unrelated_save_leave_existing_website_deadlines_unchanged() {
    let storage = Arc::new(CountedStorage::default());
    let clock = Arc::new(ManualWallClock::at(T));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        open(&storage)
            .with_clock(clock.clone())
            .with_lease_clock(uptime.clone()),
    );
    let mut first = row(SITE, "el-first");
    first.expires_at_ms = Some(T + THIRTY_MINUTES_MS);
    let mut other = row(OTHER, "el-first");
    other.expires_at_ms = first.expires_at_ms;
    let observed = store.observe_website_time();
    let deadline = observed
        .deadline(&observed, observed.arrival_ns(), T, observed.accepted_ms())
        .unwrap();
    let BrowserAnswerWrite::Applied(ids) = store
        .apply_browser_answer(
            vec![
                (first.clone(), BrowserAnswerAdmission::Insert),
                (other, BrowserAnswerAdmission::Insert),
            ],
            Some(T),
            T,
            Some(&deadline),
        )
        .unwrap()
    else {
        panic!("expected initial batch");
    };
    let demand = |origin: &str| GrantDemand::Browser {
        target: BrowserTarget::UserBrowser,
        origin: origin.into(),
        severity: Severity::new(COMPOSE, false, false),
        hazards: Default::default(),
    };
    let selected = store.authorize(&first.holder, demand(SITE)).unwrap();
    let untouched = store.authorize(&first.holder, demand(OTHER)).unwrap();
    let observed = store.observe_website_time();
    uptime.suspend_ms(THIRTY_MINUTES_MS - 1);
    clock.advance_ms(1);
    let settled = store.observe_website_time();
    // This answer was accepted 1 ms after the request, so 30 minutes from
    // then leaves 2 ms of elapsed time at settlement. Its wall expiry is
    // that much after the settlement's wall time.
    let newer = observed
        .deadline(
            &settled,
            settled.arrival_ns(),
            T + 1,
            observed.accepted_ms().map(|ms| ms + 1),
        )
        .unwrap();
    assert_eq!(newer.wall_ms, T + 3);
    first.card_ref = Some("el-failed".into());
    first.expires_at_ms = Some(newer.wall_ms);
    storage.fail_save.store(true, Ordering::Relaxed);
    assert!(matches!(
        store.apply_browser_answer(
            vec![(first.clone(), prior(selected.row(), T))],
            Some(T + 1),
            T + 1,
            Some(&newer),
        ),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert!(selected.is_live() && untouched.is_live());
    // Neither the first timed answer nor the failed one reached the file.
    assert_eq!(storage.load().unwrap().unwrap().grants, Vec::new());
    assert_eq!(
        store
            .browser_answer_row(&first.holder, &first.subject, BrowserTarget::UserBrowser)
            .unwrap()
            .as_ref(),
        Some(selected.row())
    );

    storage.fail_save.store(false, Ordering::Relaxed);
    let mut unrelated = row("https://third.example", "el-always");
    unrelated.browser_target = Some(BrowserTarget::AgentProfile);
    store.upsert(unrelated, T + 1).unwrap();
    assert!(selected.is_live() && untouched.is_live());
    uptime.suspend_ms(1);
    assert!(!selected.is_live() && !untouched.is_live());
    assert!(store.authorize(&first.holder, demand(SITE)).is_none());
    assert!(store.authorize(&first.holder, demand(OTHER)).is_none());
    let [always] = store.live_rows(None, T + 1).unwrap().try_into().unwrap();
    assert_eq!(always.card_ref.as_deref(), Some("el-always"));
    let persisted = storage.load().unwrap().unwrap();
    assert!(
        ids.iter()
            .all(|id| persisted.grants.iter().all(|row| row.id != *id)),
        "timed rows are never saved"
    );
    for origin in [SITE, OTHER] {
        let kept = store
            .browser_answer_row(
                &first.holder,
                &GrantSubject::Origin(origin.into()),
                BrowserTarget::UserBrowser,
            )
            .unwrap()
            .expect("inert rows are still exact ordering evidence in this process");
        assert!(ids.contains(&kept.id));
    }
}

#[test]
fn a_replacement_keeps_the_revocation_id_but_not_the_retained_timed_use() {
    let storage = Arc::new(CountedStorage::default());
    let wall = Arc::new(ManualWallClock::at(T));
    let store = Arc::new(open(&storage).with_clock(wall.clone()));
    let mut candidate = row(SITE, "el-first");
    candidate.expires_at_ms = Some(T + THIRTY_MINUTES_MS);
    let requested = store.observe_website_time();
    let deadline = requested
        .deadline(
            &requested,
            requested.arrival_ns(),
            T,
            requested.accepted_ms(),
        )
        .unwrap();
    assert!(matches!(
        store.apply_browser_answer(
            vec![(candidate.clone(), BrowserAnswerAdmission::Insert)],
            Some(T),
            T,
            Some(&deadline),
        ),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    let demand = GrantDemand::Browser {
        target: BrowserTarget::UserBrowser,
        origin: SITE.into(),
        severity: Severity::new(COMPOSE, false, false),
        hazards: Default::default(),
    };
    let before = store.authorize(&candidate.holder, demand.clone()).unwrap();
    wall.advance_ms(1);
    let settled = store.observe_website_time();
    let deadline = requested
        .deadline(&settled, settled.arrival_ns(), T + 1, settled.accepted_ms())
        .unwrap();
    candidate.card_ref = Some("el-second".into());
    candidate.expires_at_ms = Some(T + 1 + THIRTY_MINUTES_MS);
    assert_eq!(
        store.apply_browser_answer(
            vec![(candidate.clone(), prior(before.row(), T))],
            Some(T + 1),
            T + 1,
            Some(&deadline),
        ),
        Ok(BrowserAnswerWrite::Applied(vec![before.row().id.clone()]))
    );
    assert!(!before.is_live());
    let after = store.authorize(&candidate.holder, demand).unwrap();
    assert!(after.is_live());
    assert!(store.revoke(&after.row().id, T + 1).unwrap());
    assert!(!after.is_live());
}

fn browser_demand(tier: u8) -> GrantDemand {
    GrantDemand::Browser {
        target: BrowserTarget::UserBrowser,
        origin: SITE.into(),
        severity: Severity::new(tier, false, false),
        hazards: Default::default(),
    }
}

fn apply_edit_answer(
    store: &AgentGrants,
    previous: &AgentGrant,
    card: &str,
    timed: bool,
    waiting: &[Weak<ClassificationUpgrade>],
) -> BrowserAnswerWrite {
    let mut edit = previous.clone();
    edit.card_ref = Some(card.into());
    edit.max_level = MUTATE_REVERSIBLE;
    edit.hazards.clear();
    let now = store.now_ms();
    let time = store.observe_website_time();
    let deadline = timed.then(|| {
        time.deadline(&time, time.arrival_ns(), now, time.accepted_ms())
            .unwrap()
    });
    edit.expires_at_ms = deadline.as_ref().map(|deadline| deadline.wall_ms);
    store
        .apply_browser_answer_with_classification(
            vec![(edit, prior(previous, now - 1))],
            Some(now),
            now,
            deadline.as_ref(),
            waiting,
        )
        .unwrap()
}

fn seed_browse(store: &Arc<AgentGrants>, timed: bool, hazards: Vec<HazardClass>) -> GrantUse {
    let mut browse = row(SITE, "el_browse");
    browse.max_level = COMPOSE;
    browse.hazards = hazards;
    let now = store.now_ms();
    let time = store.observe_website_time();
    let deadline = timed.then(|| {
        time.deadline(&time, time.arrival_ns(), now, time.accepted_ms())
            .unwrap()
    });
    browse.expires_at_ms = deadline.as_ref().map(|deadline| deadline.wall_ms);
    assert!(matches!(
        store.apply_browser_answer(
            vec![(browse.clone(), BrowserAnswerAdmission::Insert)],
            Some(now),
            now,
            deadline.as_ref(),
        ),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    store
        .authorize(&browse.holder, browser_demand(OBSERVE))
        .unwrap()
}

#[test]
fn only_armed_classification_follows_one_exact_timed_or_permanent_replacement() {
    use crate::agent_grants::{ClassificationUse, WebsiteReleaseUse};
    for (old_timed, new_timed) in [(true, true), (true, false), (false, true)] {
        let storage = Arc::new(CountedStorage::default());
        let wall = Arc::new(ManualWallClock::at(T));
        let store = Arc::new(open(&storage).with_clock(wall.clone()));
        let old = seed_browse(&store, old_timed, vec![]);
        let read = ClassificationUse::new(&old).unwrap();
        let late = ClassificationUse::new(&old).unwrap();
        let pending = ClassificationUpgrade::arm(
            &read,
            &store,
            "el_edit",
            browser_demand(MUTATE_REVERSIBLE),
            crate::CancelHandle::pending(),
        )
        .unwrap();
        wall.advance_ms(1);
        assert_eq!(
            apply_edit_answer(
                &store,
                old.row(),
                "el_edit",
                new_timed,
                &[Arc::downgrade(&pending)]
            ),
            BrowserAnswerWrite::Applied(vec![old.row().id.clone()])
        );
        assert!(read.is_live());
        let release = [old.website_release_use(Some(&read)).unwrap()];
        assert!(WebsiteReleaseUse::all_live(&release));
        assert!(
            !old.is_live(),
            "the original grant does not follow the handoff"
        );
        assert!(
            !late.is_live(),
            "the other caller did not arm before settlement"
        );
        assert!(ClassificationUpgrade::arm(
            &late,
            &store,
            "el_edit",
            browser_demand(MUTATE_REVERSIBLE),
            crate::CancelHandle::pending(),
        )
        .is_none());
        let used = store
            .authorize(&old.row().holder, browser_demand(MUTATE_REVERSIBLE))
            .unwrap();
        assert_eq!(used.row().card_ref.as_deref(), Some("el_edit"));
        assert_eq!(
            used.row().expires_at_ms,
            new_timed.then_some(T + 1 + THIRTY_MINUTES_MS)
        );

        wall.advance_ms(1);
        if new_timed {
            assert_eq!(
                apply_edit_answer(
                    &store,
                    used.row(),
                    "el_later",
                    true,
                    &[Arc::downgrade(&pending)]
                ),
                BrowserAnswerWrite::Applied(vec![old.row().id.clone()])
            );
        } else {
            // Even rewriting identical permanent bytes replaces the issuance.
            assert_eq!(
                store.upsert(used.row().clone(), store.now_ms()).unwrap(),
                old.row().id
            );
        }
        assert!(!read.is_live(), "a handoff cannot follow a later rewrite");
        assert!(!WebsiteReleaseUse::all_live(&release));
    }
}

#[test]
fn release_evidence_does_not_acquire_a_witness_after_row_selection() {
    use crate::agent_grants::{ClassificationUse, WebsiteReleaseUse};
    let storage = Arc::new(CountedStorage::default());
    let store = Arc::new(open(&storage));
    let old = seed_browse(&store, false, vec![]);
    assert_eq!(
        store.upsert(old.row().clone(), store.now_ms()).unwrap(),
        old.row().id
    );
    let reader = ClassificationUse::new(&old).unwrap();
    let proof = [old.website_release_use(Some(&reader)).unwrap()];
    assert!(!WebsiteReleaseUse::all_live(&proof));
}

#[test]
fn classification_transferred_from_always_expires_with_the_timed_successor() {
    use crate::agent_grants::{ClassificationUse, TestWebsiteClock};

    for wall_elapses in [true, false] {
        let storage = Arc::new(CountedStorage::default());
        let wall = Arc::new(ManualWallClock::at(T));
        let uptime = TestWebsiteClock::new();
        let store = Arc::new(
            open(&storage)
                .with_clock(wall.clone())
                .with_lease_clock(uptime.clone()),
        );
        let old = seed_browse(&store, false, vec![]);
        assert_eq!(old.row().expires_at_ms, None);
        let read = ClassificationUse::new(&old).unwrap();
        let pending = ClassificationUpgrade::arm(
            &read,
            &store,
            "el_edit",
            browser_demand(MUTATE_REVERSIBLE),
            crate::CancelHandle::pending(),
        )
        .unwrap();
        wall.advance_ms(1);
        assert_eq!(
            apply_edit_answer(
                &store,
                old.row(),
                "el_edit",
                true,
                &[Arc::downgrade(&pending)]
            ),
            BrowserAnswerWrite::Applied(vec![old.row().id.clone()])
        );
        let edit = store
            .authorize(&old.row().holder, browser_demand(MUTATE_REVERSIBLE))
            .unwrap();
        assert_eq!(edit.row().expires_at_ms, Some(T + 1 + THIRTY_MINUTES_MS));
        assert!(!old.is_live(), "the permanent predecessor was replaced");

        // Exercise each clock independently. Only the elapsed clock ends the
        // timed successor and the classification that follows it; wall time
        // passing the row's label changes nothing.
        let elapse = |ms| {
            if wall_elapses {
                wall.advance_ms(ms);
            } else {
                uptime.suspend_ms(ms);
            }
        };
        elapse(THIRTY_MINUTES_MS - 1);
        assert!(
            read.is_live(),
            "the classification still follows it just before expiry"
        );
        assert!(
            edit.is_live(),
            "the timed successor has one millisecond left"
        );
        elapse(1);
        if wall_elapses {
            assert!(read.is_live(), "wall time cannot end the classification");
            assert!(edit.is_live(), "wall time cannot end the timed successor");
            uptime.suspend_ms(THIRTY_MINUTES_MS);
        }
        assert!(
            !read.is_live(),
            "the classification cannot outlive the timed successor"
        );
        assert!(!edit.is_live(), "the timed successor reached its deadline");
    }
}

#[test]
fn a_same_id_answer_that_drops_form_permission_does_not_carry_classification() {
    use crate::agent_grants::ClassificationUse;
    let storage = Arc::new(CountedStorage::default());
    let wall = Arc::new(ManualWallClock::at(T));
    let store = Arc::new(open(&storage).with_clock(wall.clone()));
    let old = seed_browse(&store, true, vec![HazardClass::CredentialFormSubmit]);
    let read = ClassificationUse::new(&old).unwrap();
    let pending = ClassificationUpgrade::arm(
        &read,
        &store,
        "el_edit",
        browser_demand(MUTATE_REVERSIBLE),
        crate::CancelHandle::pending(),
    )
    .unwrap();
    wall.advance_ms(1);
    assert_eq!(
        apply_edit_answer(
            &store,
            old.row(),
            "el_edit",
            true,
            &[Arc::downgrade(&pending)]
        ),
        BrowserAnswerWrite::Applied(vec![old.row().id.clone()])
    );
    assert!(store
        .authorize(&old.row().holder, browser_demand(MUTATE_REVERSIBLE))
        .is_some());
    assert!(
        !read.is_live(),
        "the replacement narrowed the old form permission"
    );
}

#[test]
fn a_predecessor_that_expires_during_the_durable_save_cannot_hand_off() {
    use crate::agent_grants::{ClassificationUse, TestWebsiteClock};
    let storage = Arc::new(CountedStorage::default());
    let wall = Arc::new(ManualWallClock::at(T));
    let uptime = TestWebsiteClock::new();
    let store = Arc::new(
        open(&storage)
            .with_clock(wall.clone())
            .with_lease_clock(uptime.clone()),
    );
    let old = seed_browse(&store, true, vec![]);
    let read = ClassificationUse::new(&old).unwrap();
    wall.advance_ms(1);
    uptime.suspend_ms(THIRTY_MINUTES_MS - 1);
    let pending = ClassificationUpgrade::arm(
        &read,
        &store,
        "el_edit",
        browser_demand(MUTATE_REVERSIBLE),
        crate::CancelHandle::pending(),
    )
    .unwrap();
    assert!(read.is_live());

    *storage.suspend_on_save.lock().unwrap() = Some(uptime);
    assert_eq!(
        apply_edit_answer(
            &store,
            old.row(),
            "el_edit",
            true,
            &[Arc::downgrade(&pending)]
        ),
        BrowserAnswerWrite::Applied(vec![old.row().id.clone()])
    );
    assert!(store
        .authorize(&old.row().holder, browser_demand(MUTATE_REVERSIBLE))
        .is_some());
    assert!(
        !read.is_live(),
        "the predecessor's suspend-inclusive deadline elapsed before publication"
    );
}

/// A timed answer can pass its deadline while its durable save runs, after the
/// check before the save. The write still happened, replacing the permanent
/// row before it, but the new rows must never authorize anything.
#[test]
fn a_timed_answer_that_expires_during_its_save_is_written_but_never_live() {
    use crate::agent_grants::TestWebsiteClock;
    // (timed answer, the wall clock elapses rather than suspend time, the
    // last millisecond passes during the save)
    for (timed, wall_elapses, crosses) in [
        (true, true, true),
        (true, false, true),
        (true, true, false),
        (true, false, false),
        (false, true, true),
        (false, false, true),
    ] {
        let case = format!("timed={timed} wall={wall_elapses} crosses={crosses}");
        let storage = Arc::new(CountedStorage::default());
        let wall = Arc::new(ManualWallClock::at(T));
        let uptime = TestWebsiteClock::new();
        let store = Arc::new(
            open(&storage)
                .with_clock(wall.clone())
                .with_lease_clock(uptime.clone()),
        );
        let old = seed_browse(&store, false, vec![]);
        assert_eq!(storage.load().unwrap().unwrap().grants.len(), 1);
        wall.advance_ms(1);
        let start = store.now_ms();
        let time = store.observe_website_time();
        let deadline = timed.then(|| {
            time.deadline(&time, time.arrival_ns(), start, time.accepted_ms())
                .unwrap()
        });
        let mut edit = old.row().clone();
        edit.card_ref = Some("el_edit".into());
        edit.max_level = MUTATE_REVERSIBLE;
        edit.expires_at_ms = deadline.as_ref().map(|deadline| deadline.wall_ms);

        // One millisecond of the 30 minutes is left when the save begins.
        if wall_elapses {
            wall.advance_ms(THIRTY_MINUTES_MS - 1);
        } else {
            uptime.suspend_ms(THIRTY_MINUTES_MS - 1);
        }
        if crosses {
            if wall_elapses {
                *storage.advance_wall_on_save.lock().unwrap() = Some(wall.clone());
            } else {
                *storage.suspend_on_save.lock().unwrap() = Some(uptime.clone());
            }
        }
        let saves = storage.saves.load(Ordering::Relaxed);
        let result = store
            .apply_browser_answer(
                vec![(edit.clone(), prior(old.row(), start - 1))],
                Some(start),
                store.now_ms(),
                deadline.as_ref(),
            )
            .unwrap();
        assert_eq!(storage.saves.load(Ordering::Relaxed), saves + 1, "{case}");
        // The permanent predecessor is replaced either way, in memory and on
        // disk, and never comes back. A use taken from the old permanent row
        // stays live across a permanent replacement of the same row id, so
        // that check applies only to a timed replacement.
        if timed {
            assert!(!old.is_live(), "{case}");
        }
        let durable = storage.load().unwrap().unwrap().grants;
        assert!(
            durable
                .iter()
                .all(|row| row.card_ref.as_deref() != Some("el_browse")),
            "{case}: {durable:?}"
        );
        let stored = store
            .browser_answer_row(&edit.holder, &edit.subject, BrowserTarget::UserBrowser)
            .unwrap()
            .unwrap();
        assert_eq!(stored.card_ref.as_deref(), Some("el_edit"), "{case}");
        let used = store.authorize(&edit.holder, browser_demand(OBSERVE));
        // Only the elapsed clock crossing the deadline during the save ends
        // the new rows; the wall clock crossing the row's label does not.
        if timed && crosses && !wall_elapses {
            assert_eq!(result, BrowserAnswerWrite::ExpiredDuringSave, "{case}");
            assert!(used.is_none(), "{case}: the expired rows authorized input");
        } else {
            assert_eq!(
                result,
                BrowserAnswerWrite::Applied(vec![old.row().id.clone()]),
                "{case}"
            );
            let used = used.expect("the written row is live");
            assert_eq!(used.row().card_ref.as_deref(), Some("el_edit"), "{case}");
        }

        // The same answer again writes nothing.
        let replay = store
            .apply_browser_answer(
                vec![(edit.clone(), prior(old.row(), start - 1))],
                Some(start),
                store.now_ms(),
                deadline.as_ref(),
            )
            .unwrap();
        assert!(
            matches!(
                replay,
                BrowserAnswerWrite::AlreadyApplied | BrowserAnswerWrite::NotApplied
            ),
            "{case}: {replay:?}"
        );
        assert_eq!(storage.saves.load(Ordering::Relaxed), saves + 1, "{case}");
    }
}

#[tokio::test]
async fn revocation_after_publish_before_the_watcher_rearms_closes_the_commit_gate() {
    check_revocation_after_publish(true).await;
}

#[tokio::test]
async fn classification_alone_blocks_commit_when_its_published_successor_is_revoked() {
    check_revocation_after_publish(false).await;
}

async fn check_revocation_after_publish(track_edit: bool) {
    use crate::grant_enforcement::{self, commit_current};
    let storage = Arc::new(CountedStorage::default());
    let wall = Arc::new(ManualWallClock::at(T));
    let store = Arc::new(open(&storage).with_clock(wall.clone()));
    let old = seed_browse(&store, true, vec![]);
    let cancel = crate::CancelHandle::pending();
    grant_enforcement::scope(cancel.clone(), async {
        let read = grant_enforcement::track_classification(&old).unwrap();
        // Let the watcher get to the old issuance first.
        tokio::task::yield_now().await;
        let pending = ClassificationUpgrade::arm(
            &read,
            &store,
            "el_edit",
            browser_demand(MUTATE_REVERSIBLE),
            cancel.clone(),
        )
        .unwrap();
        wall.advance_ms(1);
        assert!(matches!(
            apply_edit_answer(
                &store,
                old.row(),
                "el_edit",
                true,
                &[Arc::downgrade(&pending)]
            ),
            BrowserAnswerWrite::Applied(_)
        ));
        if track_edit {
            let edit = store
                .authorize(&old.row().holder, browser_demand(MUTATE_REVERSIBLE))
                .unwrap();
            grant_enforcement::track(&edit);
        }
        assert!(commit_current());
        // No await since publication: the watcher cannot have re-armed yet.
        assert!(store.revoke(&old.row().id, store.now_ms()).unwrap());
        assert!(!cancel.is_cancelled());
        assert!(!read.is_live());
        assert!(!commit_current());
        tokio::time::timeout(std::time::Duration::from_secs(2), cancel.cancelled())
            .await
            .unwrap();
    })
    .await;
}
