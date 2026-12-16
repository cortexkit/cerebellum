use super::*;
use crate::agent_grants::{
    AgentGrantStorage, AgentGrantStoreState, BrowserTarget, GrantDemand, GrantHolder, GrantSubject,
    InMemoryAgentGrantStorage, LegacyGrantSource,
};
use crate::authorization::{HazardClass, Severity, COMPOSE, MUTATE_DURABLE};
use crate::browser_standing_grants::ManualWallClock;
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
        self.inner.save(state)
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
    let deadline = observed.deadline(&settled, T);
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
    let deadline = observed.deadline(&observed, T).unwrap();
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
    assert!(observed.deadline(&now, T).is_none());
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
            MonoInstant::from_nanos(1)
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
    let deadline = time.deadline(&time, T).unwrap();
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
        let deadline = time.deadline(&time, T).unwrap();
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
    let store = open(&storage).with_clock(clock.clone());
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
    let delivered = answered + 29 * 60 * 1000;
    clock.advance_ms(delivered - T);
    let deadline = request
        .deadline(&store.observe_website_time(), answered)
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
    browse.granted_at_ms = answered;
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
    let deadline = time.deadline(&time, T).unwrap();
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
    let store = open(&storage);
    let mut temporary = row(SITE, "el-temp");
    let expiry = T + THIRTY_MINUTES_MS;
    let time = store.observe_website_time();
    let deadline = time.deadline(&time, T).unwrap();
    for (expires, delivered) in [(expiry, expiry), (expiry + 1, T + 1)] {
        temporary.expires_at_ms = Some(expires);
        assert_eq!(
            store.apply_browser_answer(
                vec![(temporary.clone(), BrowserAnswerAdmission::Insert)],
                Some(T),
                delivered,
                Some(&deadline),
            ),
            Ok(BrowserAnswerWrite::NotApplied),
        );
    }
    assert_eq!(storage.saves.load(Ordering::Relaxed), 0);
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
    let deadline = observed.deadline(&observed, T).unwrap();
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
    let newer = observed
        .deadline(&store.observe_website_time(), T + 1)
        .unwrap();
    first.card_ref = Some("el-failed".into());
    first.expires_at_ms = Some(T + 1 + THIRTY_MINUTES_MS);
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
    assert_eq!(storage.load().unwrap().unwrap().grants[0], *selected.row());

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
            .all(|id| persisted.grants.iter().any(|row| row.id == *id)),
        "inert rows are still exact ordering evidence"
    );
}

#[test]
fn a_replacement_keeps_the_revocation_id_but_not_the_retained_timed_use() {
    let storage = Arc::new(CountedStorage::default());
    let wall = Arc::new(ManualWallClock::at(T));
    let store = Arc::new(open(&storage).with_clock(wall.clone()));
    let mut candidate = row(SITE, "el-first");
    candidate.expires_at_ms = Some(T + THIRTY_MINUTES_MS);
    let requested = store.observe_website_time();
    let deadline = requested.deadline(&requested, T).unwrap();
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
    let deadline = requested
        .deadline(&store.observe_website_time(), T + 1)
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
