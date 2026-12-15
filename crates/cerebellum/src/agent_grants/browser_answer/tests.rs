use super::*;
use crate::agent_grants::{
    AgentGrantStorage, AgentGrantStoreState, BrowserTarget, GrantDemand, GrantHolder, GrantSubject,
    InMemoryAgentGrantStorage, LegacyGrantSource,
};
use crate::authorization::{HazardClass, Severity, COMPOSE, MUTATE_DURABLE};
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
fn a_fresh_answer_replaces_only_the_same_identity_without_extending_expiry() {
    let storage = Arc::new(CountedStorage::default());
    let store = open(&storage);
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
    drop(store);

    let store = open(&storage);
    let delivered = answered + 29 * 60 * 1000;
    assert_eq!(
        store.apply_browser_answer(
            vec![(browse.clone(), prior(&old, T))],
            Some(answered),
            delivered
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
            T + 1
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
                T + 2
            ),
            Ok(BrowserAnswerWrite::NotApplied),
        );
    }
    assert_eq!(
        store.apply_browser_answer(
            vec![(later, BrowserAnswerAdmission::Unproven)],
            Some(T + 1),
            T + 2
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
    let id = store.upsert(legacy, T + 10).unwrap();
    let old = &store.live_rows(None, T + 10).unwrap()[0];
    for admission in [
        BrowserAnswerAdmission::Unproven,
        BrowserAnswerAdmission::Insert,
    ] {
        assert_eq!(
            store.apply_browser_answer(
                vec![(row(SITE, "el-stale"), admission)],
                Some(T + 1),
                T + 10
            ),
            Ok(BrowserAnswerWrite::NotApplied),
        );
    }
    assert_eq!(storage.saves.load(Ordering::Relaxed), 1);

    assert!(store.revoke(&id, T + 10).unwrap());
    for admission in [BrowserAnswerAdmission::Unproven, prior(old, T + 10)] {
        assert_eq!(
            store.apply_browser_answer(
                vec![(row(SITE, "el-legacy"), admission)],
                Some(T + 11),
                T + 11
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
        store.apply_browser_answer(batch(), Some(T), T),
        Err(AgentGrantStoreError::WriteFailed { .. }),
    ));
    assert!(store.live_rows(None, T).unwrap().is_empty());
    assert!(storage.load().unwrap().is_none());

    storage.fail_save.store(false, Ordering::Relaxed);
    let BrowserAnswerWrite::Applied(ids) = store.apply_browser_answer(batch(), Some(T), T).unwrap()
    else {
        panic!("expected both sites to be recorded");
    };
    assert_eq!(ids.len(), 2);
    assert_eq!(storage.saves.load(Ordering::Relaxed), 2);
    assert!(store.revoke(&ids[0], T + 1).unwrap());
    assert_eq!(
        store.apply_browser_answer(batch(), Some(T), T + 1),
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
    for (expires, delivered) in [(expiry, expiry), (expiry + 1, T + 1)] {
        temporary.expires_at_ms = Some(expires);
        assert_eq!(
            store.apply_browser_answer(
                vec![(temporary.clone(), BrowserAnswerAdmission::Insert)],
                Some(T),
                delivered
            ),
            Ok(BrowserAnswerWrite::NotApplied),
        );
    }
    assert_eq!(storage.saves.load(Ordering::Relaxed), 0);
}
