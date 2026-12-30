//! Storage and clocks for browser grant tests. Each example owns a new folder;
//! no caller can issue a timed grant in an existing store.

use super::{
    AgentGrant, AgentGrantStorage, AgentGrantStoreError, AgentGrantStoreState, AgentGrants,
    BrowserTarget, FilesystemAgentGrantStorage, GrantHolder, GrantSubject, GrantWriteDirection,
    GrantWriteFailure, LegacyGrantSource, PendingGrantHealth, TestWebsiteClock,
};
use crate::browser_standing_grants::ManualWallClock;
use std::sync::Arc;

pub(crate) struct GrantStorage {
    pub(crate) inner: FilesystemAgentGrantStorage,
    pub(crate) writes: std::sync::atomic::AtomicUsize,
    /// Refuse every write while set.
    pub(crate) refuse: std::sync::atomic::AtomicBool,
    /// Advance this wall clock by 1 ms once, after the next successful save.
    pub(crate) advance_on_save: std::sync::Mutex<Option<Arc<ManualWallClock>>>,
    /// Let 1 ms pass on this elapsed clock once, after the next successful save.
    pub(crate) suspend_on_save:
        std::sync::Mutex<Option<Arc<crate::agent_grants::TestWebsiteClock>>>,
}
impl AgentGrantStorage for GrantStorage {
    fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
        self.inner.load()
    }
    fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(AgentGrantStoreError::WriteFailed {
                detail: "refused by the test".into(),
            });
        }
        self.inner.save(state)?;
        if let Some(clock) = self.advance_on_save.lock().unwrap().take() {
            clock.advance_ms(1);
        }
        if let Some(clock) = self.suspend_on_save.lock().unwrap().take() {
            clock.suspend_ms(1);
        }
        Ok(())
    }
    fn save_with_recovery(
        &self,
        state: &AgentGrantStoreState,
        direction: GrantWriteDirection,
    ) -> Result<(), GrantWriteFailure> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(GrantWriteFailure::NotReplaced(
                AgentGrantStoreError::WriteFailed {
                    detail: "refused by the test".into(),
                },
            ));
        }
        let saved = self.inner.save_with_recovery(state, direction);
        if saved.is_ok() {
            if let Some(clock) = self.advance_on_save.lock().unwrap().take() {
                clock.advance_ms(1);
            }
            if let Some(clock) = self.suspend_on_save.lock().unwrap().take() {
                clock.suspend_ms(1);
            }
        }
        saved
    }
    fn retry_recovery(&self) -> Result<(), AgentGrantStoreError> {
        self.inner.retry_recovery()
    }
    fn retry_cleanup(&self) -> Result<(), AgentGrantStoreError> {
        self.inner.retry_cleanup()
    }
    fn pending_health(&self) -> Option<PendingGrantHealth> {
        self.inner.pending_health()
    }
}
impl LegacyGrantSource for GrantStorage {
    fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
        Ok(AgentGrantStoreState::default())
    }
}

pub(crate) struct BrowserFiles {
    pub(crate) root: std::path::PathBuf,
    pub(crate) grant_storage: Arc<GrantStorage>,
    pub(crate) store: Arc<AgentGrants>,
    pub(crate) clock: Arc<ManualWallClock>,
    pub(crate) uptime: Arc<TestWebsiteClock>,
}

impl BrowserFiles {
    pub(crate) fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "browser-cards-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let grant_storage = Arc::new(GrantStorage {
            inner: FilesystemAgentGrantStorage::new(
                root.join(crate::agent_grants::AGENT_GRANT_STORE_FILE),
            ),
            writes: Default::default(),
            refuse: Default::default(),
            advance_on_save: Default::default(),
            suspend_on_save: Default::default(),
        });
        let clock = Arc::new(ManualWallClock::at(100));
        let uptime = crate::agent_grants::TestWebsiteClock::new();
        let store = Arc::new(
            AgentGrants::open(
                grant_storage.clone(),
                grant_storage.as_ref(),
                Some("machine-test".into()),
            )
            .with_clock(clock.clone())
            .with_fixture_clock(uptime.clone()),
        );
        Self {
            root,
            grant_storage,
            store,
            clock,
            uptime,
        }
    }

    /// The current 30-minute choice is origin-only. Keep the older test case
    /// for subdomains without changing what the live card can grant.
    pub(crate) fn timed_domain() -> Self {
        let files = Self::new();
        let store = &files.store;
        let time = store.observe_website_time();
        let deadline = time
            .deadline(&time, time.arrival_ns(), store.now_ms(), time.accepted_ms())
            .unwrap();
        let row = AgentGrant {
            id: String::new(),
            holder: GrantHolder::Head {
                agent_id: "browser-tests".into(),
            },
            subject: GrantSubject::Domain("example.com".into()),
            browser_target: Some(BrowserTarget::AgentProfile),
            machine_uuid: "machine-test".into(),
            granted_at_ms: store.now_ms(),
            expires_at_ms: Some(deadline.wall_ms()),
            card_ref: Some("el_existing".into()),
            max_level: 2,
            hazards: Vec::new(),
            team_id: None,
            designated_requirement: None,
        };
        store
            .upsert_rows(vec![row], store.now_ms(), Some(&deadline))
            .unwrap();
        files
    }
}

/// A pre-existing temporary domain grant for the restart tests. Current
/// Chrome cards only offer the domain with a permanent answer.
pub(crate) enum PreviousDomain {
    BeforeRegistration,
    BeforeRevocation,
}

impl PreviousDomain {
    pub(crate) fn open(
        self,
    ) -> (
        Arc<AgentGrants>,
        Arc<ManualWallClock>,
        Arc<TestWebsiteClock>,
        String,
    ) {
        let now = match self {
            Self::BeforeRegistration => 7_200_000 - 1,
            Self::BeforeRevocation => 7_200_000 + 2,
        };
        let wall = Arc::new(ManualWallClock::at(now));
        let uptime = TestWebsiteClock::new();
        let store = AgentGrants::in_memory(Some("test-machine".into()))
            .with_clock(wall.clone())
            .with_fixture_clock(uptime.clone());
        let time = store.observe_website_time();
        let deadline = time
            .deadline(&time, time.arrival_ns(), now, time.accepted_ms())
            .unwrap();
        let row = AgentGrant {
            id: String::new(),
            holder: GrantHolder::Head {
                agent_id: "test-project".into(),
            },
            subject: GrantSubject::Domain("example.com".into()),
            browser_target: Some(BrowserTarget::UserBrowser),
            machine_uuid: "test-machine".into(),
            granted_at_ms: now,
            expires_at_ms: Some(deadline.wall_ms()),
            card_ref: Some("card".into()),
            max_level: 3,
            hazards: vec![],
            team_id: None,
            designated_requirement: None,
        };
        let id = store
            .upsert_rows(vec![row], now, Some(&deadline))
            .unwrap()
            .remove(0);
        let [live] = store.live_rows(None, now).unwrap().try_into().unwrap();
        assert_eq!(live.id, id);
        assert_eq!(live.expires_at_ms, Some(now + 1_800_000));
        (Arc::new(store), wall, uptime, id)
    }
}
