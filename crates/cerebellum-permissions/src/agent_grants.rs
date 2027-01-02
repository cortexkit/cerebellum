//! Agent-owned grants and their read-only legacy projection.
//!
//! Listing never writes. Opening first reconciles any interrupted write and
//! otherwise leaves disk untouched. The grant file, even when empty, records
//! that the legacy projection has migrated. No save includes this computer's
//! temporary permissions, whether for a website, an app or the whole computer:
//! they live only in memory. What was removed is saved in a file beside it, for as
//! long as an older answer can still arrive.

mod address_refusals;
pub use address_refusals::RefusedAddress;
pub(crate) mod browser_answer;
mod deleted;
mod enforcement;
mod legacy;
mod older_answers;
mod publication;
mod removals;
pub(crate) use removals::REMOVALS_FILE;
pub use removals::{take_over_restored, REMOVALS_FORMAT};
#[cfg(any(test, permission_fixtures))]
pub mod browser_files;
#[cfg(any(test, permission_fixtures))]
pub mod listing;
mod row_identity;
pub mod shared_rows;
mod storage;
mod store_version;
mod website_lease;
mod write;
pub use enforcement::classification::{ClassificationUpgrade, ClassificationUse};
pub(crate) use enforcement::WebsiteReleaseUse;
pub use enforcement::{GrantDemand, GrantUse};
#[cfg(any(windows, test, permission_fixtures))]
pub use enforcement::{GrantLapse, LaunchRowProof};
#[cfg(any(test, permission_fixtures))]
pub use website_lease::TestWebsiteClock;
pub(crate) use website_lease::{WebsiteDeadline, WebsiteTime};
#[cfg(any(test, permission_fixtures))]
#[cfg_attr(
    not(test),
    allow(dead_code, unused_imports, reason = "only the tests here use the rest")
)]
mod enforcement_tests;
#[cfg(any(test, permission_fixtures))]
pub use enforcement_tests::ChangingSigner;
#[cfg(any(test, permission_fixtures))]
pub mod fenced_fixture;
#[cfg(any(test, permission_fixtures))]
pub mod frame_samples;
#[cfg(any(test, permission_fixtures))]
pub mod older_domains;
#[cfg(any(test, permission_fixtures))]
#[cfg_attr(
    not(test),
    allow(dead_code, unused_imports, reason = "only the tests here use the rest")
)]
mod tests;
#[cfg(all(any(test, permission_fixtures), unix))]
pub use tests::PendingGrantFiles;

pub use legacy::{LegacyGrantSource, LegacyGrantStores};
#[cfg(all(any(test, permission_fixtures), unix))]
pub use storage::{
    clear_grant_write_faults, fail_grant_write_at, fail_next_grant_directory_sync, FaultPoint,
};
pub(crate) use storage::{save_private_atomic, save_private_atomic_with};
pub use storage::{AgentGrantStorage, FilesystemAgentGrantStorage, InMemoryAgentGrantStorage};
#[doc(hidden)]
pub use storage::{GrantWriteDirection, GrantWriteFailure, PendingGrantHealth};
pub use store_version::AGENT_GRANT_STORE_FORMAT;

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

// The suspend-inclusive clock temporary permissions run on. Outside
// tests only the service's own clock type is accepted.
#[cfg(not(any(test, permission_fixtures)))]
pub(crate) use cerebellum_core::clock::SystemClock as WebsiteClock;
#[cfg(any(test, permission_fixtures))]
pub(crate) type WebsiteClock = dyn cerebellum_core::clock::MonotonicClock + Send + Sync;
use cerebellum_core::clock::MonoInstant;
use serde::{Deserialize, Serialize};

use crate::authorization::HazardClass;
use crate::browser_standing_grants::{StandingBrowserGrant, StandingSubject};
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;
use crate::computer_grants::{
    shared_runtimes::names_shared_runtime, terminal_apps::names_terminal,
};

mod app_approval;
pub use app_approval::AppApproval;
mod app_approval_exceptions;
use app_approval_exceptions::AppApprovalExceptions;
pub use app_approval_exceptions::APP_APPROVAL_EXCEPTIONS_FORMAT;
use older_answers::Requested;
use publication::{GrantCell, GrantState, GrantWriter};
use removals::Removals;
pub(crate) use removals::{overlap, Removed};
use row_identity::RowIdentity;
use website_lease::WebsiteLeases;

pub const AGENT_GRANT_STORE_FILE: &str = "agent-grants.json";
pub const PENDING_GRANT_RECOVERY_REMEDY: &str = "Restart to retry recovery of \
    agent-grants.json.pending. If grants are still unavailable after restart, keep the grant \
    store and its marker as they are and ask for help.";

// Store setting provenance in the existing optional reference so that v1
// readers using deny_unknown_fields can still read the row after a rollback.
// This reserved value is not a Cingulate elicitation id.
pub(crate) const SETTING_APP_APPROVAL: &str = "setting:computer_use.app_approval";

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GrantHolder {
    Head { agent_id: String },
    Worker { agent_id: String, scope_ref: String },
}

impl GrantHolder {
    pub fn agent_id(&self) -> &str {
        match self {
            Self::Head { agent_id } | Self::Worker { agent_id, .. } => agent_id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserTarget {
    AgentProfile,
    UserBrowser,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum GrantSubject {
    App(String),
    WholeComputer,
    Origin(String),
    Domain(String),
    AllSites,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentGrant {
    pub id: String,
    pub holder: GrantHolder,
    pub subject: GrantSubject,
    pub browser_target: Option<BrowserTarget>,
    pub machine_uuid: String,
    pub granted_at_ms: u64,
    pub expires_at_ms: Option<u64>,
    // Legacy app records have no elicitation reference; permissions/v1 makes it optional.
    pub card_ref: Option<String>,
    pub max_level: u8,
    pub hazards: Vec<HazardClass>,
    pub team_id: Option<String>,
    pub designated_requirement: Option<String>,
}

impl AgentGrant {
    pub fn setting_issued(&self) -> bool {
        matches!(self.subject, GrantSubject::App(_))
            && self.card_ref.as_deref() == Some(SETTING_APP_APPROVAL)
    }

    pub fn elicitation_ref(&self) -> Option<&str> {
        self.card_ref.as_deref().filter(|_| !self.setting_issued())
    }

    fn is_live(&self, now_ms: u64, machine_uuid: Option<&str>) -> bool {
        machine_uuid == Some(self.machine_uuid.as_str()) && self.unexpired(now_ms)
    }

    /// App authority must still be checked against this requirement by the
    /// dispatcher. Old records without it can be inventoried but grant nothing.
    /// The row can't know whether its agent still exists, so only
    /// [`AgentGrants::usable_row`] may take this for a permission.
    fn is_usable(&self, now_ms: u64, machine_uuid: Option<&str>) -> bool {
        self.is_live(now_ms, machine_uuid)
            && (!matches!(self.subject, GrantSubject::App(_))
                || self
                    .designated_requirement
                    .as_ref()
                    .is_some_and(|requirement| !requirement.trim().is_empty()))
    }

    /// Whether the row can count for an app that must never have a lasting yes,
    /// or for another one. A terminal runs any command as the person, and the
    /// signature of a runtime is the same for every app in it, so only a yes
    /// that ends by itself covers them.
    fn may_cover(&self, never_lasting: impl FnOnce() -> bool) -> bool {
        self.expires_at_ms.is_some() || !never_lasting()
    }

    /// Whether the row comes from a signed record of the person's group of
    /// computers.
    pub fn is_shared(&self) -> bool {
        self.id.starts_with(shared_rows::ID_PREFIX)
    }

    /// Whether the row counts only for a page that came from a public address.
    ///
    /// "All public websites" names no site, so its name alone proves nothing.
    /// A shared permission does name one, but the person answered on another
    /// computer: a name that is public there can lead to a machine in the home
    /// or company network here.
    pub(crate) fn needs_public_address(&self) -> bool {
        self.subject == GrantSubject::AllSites || self.is_shared()
    }

    /// Whether the row counts now by its own dates. A yes for an app or the
    /// whole computer that ends lasts 30 minutes at most. One that would last
    /// longer, or begins later than now because the clock was set back, doesn't
    /// count.
    fn unexpired(&self, now_ms: u64) -> bool {
        self.expires_at_ms.is_none_or(|expires| {
            now_ms < expires
                && (self.browser_target.is_some()
                    || (self.granted_at_ms <= now_ms
                        && expires - self.granted_at_ms <= THIRTY_MINUTES_MS))
        })
    }

    /// A lasting yes from an earlier version for an app that must have none any
    /// more, as far as its identity says so.
    fn outdated(&self) -> bool {
        matches!(&self.subject, GrantSubject::App(app)
            if !self.may_cover(|| never_lasting(app)))
    }

    fn temporary_website(&self) -> bool {
        self.browser_target.is_some() && self.expires_at_ms.is_some()
    }

    fn same_identity(&self, other: &Self) -> bool {
        RowIdentity::of(self) == RowIdentity::of(other)
    }

    fn check(&self) -> Result<(), AgentGrantStoreError> {
        let corrupt = |detail: &str| AgentGrantStoreError::Corrupt {
            detail: detail.into(),
        };
        if self.id.is_empty() || self.holder.agent_id().is_empty() || self.machine_uuid.is_empty() {
            return Err(corrupt("a row needs an id, holder and machine identity"));
        }
        if let GrantHolder::Worker { scope_ref, .. } = &self.holder {
            if scope_ref.is_empty()
                || self.expires_at_ms.is_none_or(|expires| {
                    expires <= self.granted_at_ms || expires - self.granted_at_ms > 30 * 60 * 1000
                })
            {
                return Err(corrupt(
                    "worker grants require a scope and at most thirty minutes",
                ));
            }
        }
        let browser_subject = match &self.subject {
            GrantSubject::Origin(origin) => Some(StandingSubject::Origin(origin.clone())),
            GrantSubject::Domain(domain) => Some(StandingSubject::Domain(domain.clone())),
            GrantSubject::AllSites => Some(StandingSubject::AllSites),
            _ => None,
        };
        if browser_subject.is_some() != self.browser_target.is_some() {
            return Err(corrupt("only browser grants carry a browser target"));
        }
        if let Some(subject) = browser_subject {
            StandingBrowserGrant {
                agent_id: self.holder.agent_id().into(),
                subject,
                max_level: self.max_level,
                hazards: self.hazards.clone(),
                expires_at_ms: self.expires_at_ms,
                granted_at_ms: self.granted_at_ms,
                consent_ref: self.card_ref.clone().unwrap_or_else(|| self.id.clone()),
                revoked_at_ms: None,
                machine_uuid: self.machine_uuid.clone(),
            }
            .check()
            .map_err(|detail| AgentGrantStoreError::Corrupt { detail })?;
        }
        Ok(())
    }
}

fn never_lasting(app: &str) -> bool {
    names_terminal(app) || names_shared_runtime(app)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentGrantStoreState {
    pub version: u64,
    pub grants: Vec<AgentGrant>,
}

impl Default for AgentGrantStoreState {
    fn default() -> Self {
        Self {
            version: store_version::FIRST_STORE_VERSION,
            grants: Vec::new(),
        }
    }
}

impl AgentGrantStoreState {
    fn check(&self) -> Result<(), AgentGrantStoreError> {
        if !store_version::readable(self.version) {
            return Err(AgentGrantStoreError::UnknownVersion {
                found: self.version,
            });
        }
        let mut ids = BTreeSet::new();
        let mut identities = HashSet::with_capacity(self.grants.len());
        for row in &self.grants {
            row.check()?;
            // This program never writes one. It would count while the Permissions
            // page neither showed it nor could remove it.
            if row.is_shared() {
                return Err(AgentGrantStoreError::Corrupt {
                    detail: "a row has the id of a shared permission".into(),
                });
            }
            // Copies from different machines can share a legacy card key. Their
            // rows are inert here, so only duplicate ids on one machine collide.
            if !ids.insert((&row.id, &row.machine_uuid)) || !identities.insert(RowIdentity::of(row))
            {
                return Err(AgentGrantStoreError::Corrupt {
                    detail: "duplicate grant id or identity".into(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentGrantStoreError {
    Unreadable {
        detail: String,
    },
    Corrupt {
        detail: String,
    },
    UnknownVersion {
        found: u64,
    },
    Legacy {
        store: &'static str,
        detail: String,
    },
    WriteFailed {
        detail: String,
    },
    NoMachineIdentity,
    /// An answer wrote nothing, because the removals that wait in the queue aren't known
    /// yet. Nothing is wrong with the store. The answer has to be applied again later.
    RemovalsUnread,
}

impl std::fmt::Display for AgentGrantStoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}
impl std::error::Error for AgentGrantStoreError {}

/// A grant store can share the service's clock, but a caller cannot supply a
/// clock of its own to keep temporary access alive.
///
/// ```compile_fail,E0308
/// use cerebellum_core::clock::FakeClock;
/// use cerebellum_permissions::agent_grants::AgentGrants;
/// use std::sync::Arc;
/// let store = AgentGrants::in_memory(None);
/// let _ = store.with_lease_clock(Arc::new(FakeClock::new()));
/// ```
pub struct AgentGrants {
    machine_uuid: Option<String>,
    /// Holds the storage as well, so a change to either needs its writer.
    state: GrantCell,
    // Mutations take the grant-state lock first, including grant issuance,
    // withdrawal, and clearing an exception after a card answer.
    app_approval_exceptions: Mutex<AppApprovalExceptions>,
    app_approval: app_approval::CurrentAppApproval,
    clock: Arc<dyn crate::browser_standing_grants::WallClock>,
    lease_clock: Option<Arc<WebsiteClock>>,
    reports_durable_health: bool,
    changed: tokio::sync::watch::Sender<u64>,
    active: Mutex<Vec<std::sync::Weak<crate::grant_enforcement::CallGrants>>>,
    pub revoke_drain: crate::grant_revokes::FirstDrain,
    /// The files from before `agent-grants.json`, beside it.
    legacy: Option<LegacyGrantStores>,
    /// Agents that no longer exist. Taken after `state`; no row is added for
    /// them, and a row they still have allows nothing.
    pub(crate) ended: crate::deleted_fonso::EndedAgents,
    /// Read only by a Fonso's explicit request for a site, never by a check of an
    /// action.
    pub address_refusals: address_refusals::AddressRefusals,
    /// The signed records behind the second list of rows. Taken before `active`
    /// and `state`.
    pub fleet: crate::fleet_permissions::Fleet,
}

/// Why rows go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Why {
    /// They were taken back. `exact` for the one row that the person removed in
    /// Permissions.
    Removed { exact: bool },
    /// Another permission stands in their place.
    Replaced,
}

type LiveGrant = (AgentGrant, Option<Arc<WebsiteDeadline>>);

impl AgentGrants {
    pub fn open(
        storage: Arc<dyn AgentGrantStorage>,
        legacy: &dyn LegacyGrantSource,
        machine_uuid: Option<String>,
    ) -> Self {
        #[cfg(permission_fixtures)]
        std::hint::black_box(crate::FIXTURES_MARKER);
        let state = storage
            .load()
            .and_then(|state| match state {
                Some(state) => Ok(state),
                None => legacy.load(),
            })
            .and_then(|mut state| {
                state.check()?;
                // They count for nothing, but an older version would use them
                // again. They leave the file at the next write, whatever it is
                // for. Those of another computer are left to that computer.
                state.grants.retain(|row| {
                    machine_uuid.as_deref() != Some(row.machine_uuid.as_str()) || !row.outdated()
                });
                Ok(state)
            });
        let mut store = Self {
            machine_uuid,
            state: GrantCell::new(storage, state),
            app_approval_exceptions: Mutex::new(AppApprovalExceptions::in_memory()),
            app_approval: Default::default(),
            clock: Arc::new(crate::browser_standing_grants::SystemWallClock),
            // Every service attaches its own clock. A test that doesn't care
            // gets one that stands still.
            #[cfg(any(test, permission_fixtures))]
            lease_clock: Some(TestWebsiteClock::new()),
            #[cfg(not(any(test, permission_fixtures)))]
            lease_clock: None,
            reports_durable_health: false,
            changed: tokio::sync::watch::channel(0).0,
            active: Mutex::new(Vec::new()),
            revoke_drain: Default::default(),
            legacy: None,
            ended: Default::default(),
            address_refusals: Default::default(),
            fleet: Default::default(),
        };
        store.begin_removals();
        store
    }

    pub fn open_durable(machine_uuid: Option<String>) -> Result<Self, AgentGrantStoreError> {
        let mut grants =
            Self::open_filesystem(FilesystemAgentGrantStorage::production()?, machine_uuid);
        grants.reports_durable_health = true;
        Ok(grants)
    }

    pub fn open_filesystem(
        storage: FilesystemAgentGrantStorage,
        machine_uuid: Option<String>,
    ) -> Self {
        let legacy = LegacyGrantStores::beside(storage.path());
        let exceptions = AppApprovalExceptions::beside_grants(storage.path());
        let path = storage.path().to_owned();
        let mut grants = Self::open(Arc::new(storage), &legacy, machine_uuid);
        grants.app_approval_exceptions = Mutex::new(exceptions);
        grants.legacy = Some(legacy);
        grants.open_removals(&path);
        grants.note_when_saved(&path);
        grants
    }

    /// Save nothing for the agents in this set, which the caller can add to, and
    /// let no saved row of theirs allow anything.
    pub fn with_ended_agents(mut self, ended: crate::deleted_fonso::EndedAgents) -> Self {
        self.ended = ended;
        self
    }

    pub fn store_error(&self) -> Option<AgentGrantStoreError> {
        self.state.lock().stored().as_ref().err().cloned()
    }

    /// Attach the same clock as the service before issuing timed approvals.
    /// Reattaching invalidates existing leases and pending clock samples.
    pub fn with_lease_clock(self, clock: Arc<cerebellum_core::clock::SystemClock>) -> Self {
        self.attach_lease_clock(clock)
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn with_fixture_clock(self, clock: Arc<TestWebsiteClock>) -> Self {
        self.attach_lease_clock(clock)
    }

    fn attach_lease_clock(mut self, clock: Arc<WebsiteClock>) -> Self {
        if self.lease_clock.is_some() {
            self.state.clear_websites();
        }
        self.lease_clock = Some(clock);
        self.begin_removals();
        self
    }

    /// The time on the service's elapsed clock, which counts sleep. `None`
    /// without a clock or from one that can't be read. It takes no lock.
    #[doc(hidden)]
    pub fn elapsed_now(&self) -> Option<MonoInstant> {
        #[cfg(not(any(test, permission_fixtures)))]
        use cerebellum_core::clock::MonotonicClock;
        let now = self.lease_clock.as_deref()?.suspend_inclusive_now();
        (now.as_nanos() != 0).then_some(now)
    }

    #[cfg(test)]
    pub(crate) fn without_lease_clock(mut self) -> Self {
        self.lease_clock = None;
        self
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn with_test_website_clock(self) -> Self {
        self.with_fixture_clock(TestWebsiteClock::new())
    }

    /// The rows that allow something now, for enforcement and for the lists a
    /// person sees. A row whose agent no longer exists isn't among them.
    pub fn live_rows(
        &self,
        agent_id: Option<&str>,
        now_ms: u64,
    ) -> Result<Vec<AgentGrant>, AgentGrantStoreError> {
        Ok(self
            .live_grants(now_ms, |row| {
                agent_id.is_none_or(|agent| agent == row.holder.agent_id())
            })?
            .into_iter()
            .map(|(row, _)| row)
            .collect())
    }

    fn live_grants(
        &self,
        now_ms: u64,
        relevant: impl Fn(&AgentGrant) -> bool,
    ) -> Result<Vec<LiveGrant>, AgentGrantStoreError> {
        let mut state = self.state.lock();
        let shared: Vec<_> = state
            .shared()
            .iter()
            .filter_map(|row| row.counting())
            .cloned()
            .collect();
        let (stored, websites) = state.stored_and_websites();
        let mut refreshed = false;
        Ok(stored
            .as_ref()
            .map_err(Clone::clone)?
            .grants
            .iter()
            .chain(&shared)
            .filter(|row| {
                self.machine_uuid.as_deref() == Some(row.machine_uuid.as_str())
                    && !self.has_ended(row.holder.agent_id())
                    && relevant(row)
                    && !row.outdated()
                    && self.setting_allows(row)
            })
            .filter_map(|row| {
                // A temporary website row lives exactly as long as its
                // issuance on the elapsed clock; its wall expiry is a label. One
                // for an app or the whole computer also ends at its wall expiry.
                if row.expires_at_ms.is_some() {
                    if !row.temporary_website() && !row.unexpired(now_ms) {
                        return None;
                    }
                    websites.issuance(row)?;
                    if !refreshed {
                        websites.refresh(self);
                        refreshed = true;
                    }
                    return Some((row.clone(), Some(websites.issuance(row)?.clone())));
                }
                Some((row.clone(), None))
            })
            .collect())
    }

    /// Seed a grant for a test without going through the dispatcher.
    /// Replacement keeps the id even if the previous lifetime already expired.
    /// Temporary authority is issued only by the paths that apply an answer.
    #[cfg(any(test, permission_fixtures))]
    pub fn upsert(&self, row: AgentGrant, now_ms: u64) -> Result<String, AgentGrantStoreError> {
        let mut ids = self.upsert_all(vec![row], now_ms)?;
        Ok(ids.remove(0))
    }

    /// Save the person's answer about an app or the whole computer. One for 30
    /// minutes that have passed on the elapsed clock grants nothing, and neither
    /// does one without a clock to measure them. An answer from before this
    /// permission or one that includes it was removed doesn't bring it back. Nothing is
    /// written while the removals in the queue aren't known, see
    /// [`Self::while_removals_are_known`].
    pub(crate) fn upsert_app_answer(
        &self,
        row: AgentGrant,
        now_ms: u64,
    ) -> Result<(), AgentGrantStoreError> {
        if self.machine_uuid.as_deref() != Some(row.machine_uuid.as_str()) {
            return Err(AgentGrantStoreError::NoMachineIdentity);
        }
        let app = match (&row.subject, &row.holder) {
            (GrantSubject::App(app), GrantHolder::Head { .. }) => Some(app.clone()),
            _ => None,
        };
        let agent_id = row.holder.agent_id().to_owned();
        let mut state = self.state.write();
        self.while_removals_are_known(|| {
            if !state.removals.permit(&row, self.moment()) {
                return Ok(());
            }
            self.recover_for_write(&mut state)?;
            let deadline = if row.expires_at_ms.is_some() {
                let Some(deadline) = state.websites.sample(self).answer_deadline(&row) else {
                    return Ok(());
                };
                Some(deadline)
            } else {
                None
            };
            let mut next = state.stored().as_ref().map_err(Clone::clone)?.clone();
            let id = upsert_row(&mut next, row)?;
            self.publish(&mut state, next, now_ms, &[id], deadline.as_ref())?;
            if let Some(app) = app {
                lock(&self.app_approval_exceptions).clear(&agent_id, &app);
            }
            Ok(())
        })
    }

    /// Write what an answer allows, but only if the queue with the removals was read. One
    /// that waits there can be newer than the answer, and nobody could tell. Otherwise
    /// the caller has to leave the answer as it is, so that the next call finds it again.
    ///
    /// Call it with the lock of the rows, and don't ask the queue again in `write`. The
    /// queue can't begin to be unread in between.
    fn while_removals_are_known<T>(
        &self,
        write: impl FnOnce() -> Result<T, AgentGrantStoreError>,
    ) -> Result<T, AgentGrantStoreError> {
        self.revoke_drain.while_checking_ready(|known| {
            if known {
                write()
            } else {
                Err(AgentGrantStoreError::RemovalsUnread)
            }
        })
    }

    pub(crate) fn issue_from_app_setting(
        &self,
        row: AgentGrant,
        now_ms: u64,
    ) -> Result<bool, AgentGrantStoreError> {
        let GrantSubject::App(app) = &row.subject else {
            return Ok(false);
        };
        // The call read the settings when it began, and they can have changed since.
        if !row.setting_issued()
            || !self.signed_apps_need_no_card()
            || self.machine_uuid.as_deref() != Some(row.machine_uuid.as_str())
        {
            return Ok(false);
        }
        let mut state = self.state.write();
        self.recover_for_write(&mut state)?;
        state.websites.refresh(self);
        let current = state.stored().as_ref().map_err(Clone::clone)?;
        if !lock(&self.app_approval_exceptions).may_grant(row.holder.agent_id(), app)
            || current.grants.iter().any(|existing| {
                existing.same_identity(&row)
                    && existing.unexpired(now_ms)
                    && (existing.expires_at_ms.is_none()
                        || state.websites.issuance(existing).is_some())
            })
        {
            return Ok(false);
        }
        let mut next = current.clone();
        upsert_row(&mut next, row)?;
        self.publish(&mut state, next, now_ms, &[], None)?;
        Ok(true)
    }

    /// Seed multiple grants in one write for tests that exercise durable replacement.
    #[cfg(any(test, permission_fixtures))]
    pub fn upsert_all(
        &self,
        rows: Vec<AgentGrant>,
        now_ms: u64,
    ) -> Result<Vec<String>, AgentGrantStoreError> {
        self.upsert_rows(rows, now_ms, None)
    }

    #[cfg(test)]
    pub(crate) fn seed_grant(
        &self,
        row: AgentGrant,
        now_ms: u64,
    ) -> Result<String, AgentGrantStoreError> {
        let deadline = row
            .expires_at_ms
            .and_then(|expiry| self.observe_website_time().fixture_deadline(expiry));
        let mut ids = self.upsert_rows(vec![row], now_ms, deadline.as_ref())?;
        Ok(ids.remove(0))
    }

    #[cfg(any(test, permission_fixtures))]
    fn upsert_rows(
        &self,
        rows: Vec<AgentGrant>,
        now_ms: u64,
        deadline: Option<&WebsiteDeadline>,
    ) -> Result<Vec<String>, AgentGrantStoreError> {
        if rows
            .iter()
            .any(|row| self.machine_uuid.as_deref() != Some(row.machine_uuid.as_str()))
        {
            return Err(AgentGrantStoreError::NoMachineIdentity);
        }
        let mut state = self.state.write();
        self.recover_for_write(&mut state)?;
        let mut next = state.stored().as_ref().map_err(Clone::clone)?.clone();
        let ids = rows
            .into_iter()
            .map(|row| upsert_row(&mut next, row))
            .collect::<Result<Vec<_>, _>>()?;
        self.publish(&mut state, next, now_ms, &ids, deadline)?;
        Ok(ids)
    }

    pub fn revoke(&self, id: &str, now_ms: u64) -> Result<bool, AgentGrantStoreError> {
        self.revoke_matching(now_ms, |row| row.id == id)
            .map(|ids| !ids.is_empty())
    }

    pub fn revoke_matching(
        &self,
        now_ms: u64,
        matches: impl Fn(&AgentGrant) -> bool,
    ) -> Result<Vec<String>, AgentGrantStoreError> {
        self.revoke_matching_inner(now_ms, Why::Removed { exact: false }, None, matches, |_| {})
    }

    /// Drop rows that a new permission makes pointless. Nothing was taken away from
    /// the Fonso, so an older answer that is applied later still counts.
    pub(crate) fn drop_replaced(
        &self,
        matches: impl Fn(&AgentGrant) -> bool,
    ) -> Result<Vec<String>, AgentGrantStoreError> {
        self.revoke_matching_inner(self.now_ms(), Why::Replaced, None, matches, |_| {})
    }

    /// Note that the person removed these permissions, which no row here is, and take away
    /// what older answers wrote about the same since `asked_ms`, when they asked for it. Call
    /// it before the permissions themselves go.
    pub(crate) fn remove_older_answers(
        &self,
        named: Vec<Removed>,
        asked_ms: u64,
    ) -> Result<(), AgentGrantStoreError> {
        let requested = Requested {
            at_ms: asked_ms,
            named,
        };
        let why = Why::Removed { exact: false };
        self.revoke_matching_inner(self.now_ms(), why, Some(requested), |_| false, |_| {})
            .map(|_| ())
    }

    /// `requested` is the removal that the person asked for earlier. It also takes what
    /// [`older_answers`] describes. `withdrawal_applied` gets everything that went.
    fn revoke_matching_inner(
        &self,
        now_ms: u64,
        why: Why,
        requested: Option<Requested>,
        matches: impl Fn(&AgentGrant) -> bool,
        withdrawal_applied: impl FnOnce(&[Removed]),
    ) -> Result<Vec<String>, AgentGrantStoreError> {
        let exact_withdrawal = why == Why::Removed { exact: true };
        let mut current = self.state.write();
        self.recover_for_write(&mut current)?;
        current.websites.refresh(self);
        let mut next = current.stored().as_ref().map_err(Clone::clone)?.clone();
        let mut removed = Vec::new();
        let mut subjects = Vec::new();
        let mut older = HashSet::new();
        let asked_earlier = requested.is_some();
        if let Some(Requested { at_ms, named }) = requested {
            subjects = named;
            subjects.extend(
                next.grants
                    .iter()
                    .filter(|row| matches(row))
                    .map(subject_of),
            );
            if subjects.is_empty() {
                // For example a permission for 30 minutes, which ended with the last start.
                current.removals.record_unknown(at_ms);
            }
            older = current.older_answers(&next.grants, &subjects, at_ms, self.moment());
        }
        // Write the exception first. A crash between the two files may
        // leave a grant to revoke again, but can't recreate a deleted grant.
        let mut retained = Vec::new();
        for row in std::mem::take(&mut next.grants) {
            let named = matches(&row);
            // A temporary website row can be withdrawn while its elapsed
            // lease lasts, whatever the wall clock says. One that counts in the place
            // of a signed permission goes only together with that one.
            let revocable = if current.websites.is_stand_in(&row) {
                false
            } else if self.temporary_here(&row) {
                // Exact withdrawal also removes the expired predecessor.
                // Publication checks the exact row under this same lock, so
                // a pending answer cannot reuse the revoked identity.
                (exact_withdrawal && named) || current.websites.issuance(&row).is_some()
            } else if self.leased_here(&row) {
                // Also while the clock is set back to before the answer: the
                // row doesn't count then, but would again later.
                row.expires_at_ms.is_some_and(|expires| now_ms < expires)
                    && current.websites.issuance(&row).is_some()
            } else {
                row.is_live(now_ms, self.machine_uuid.as_deref())
            };
            if revocable && (named || older.contains(&row.id)) {
                // Whoever removes an app expects the next use to ask, whatever the
                // setting says and wherever the permission came from. The setting
                // never applies to a worker.
                if let (GrantSubject::App(app), GrantHolder::Head { agent_id }, true) =
                    (&row.subject, &row.holder, why != Why::Replaced)
                {
                    let saved = lock(&self.app_approval_exceptions).withdraw(agent_id, app, now_ms);
                    // A permission from a card goes in any case.
                    if row.setting_issued() {
                        saved?;
                    }
                }
                if why != Why::Replaced && !(asked_earlier && named) {
                    subjects.push(subject_of(&row));
                }
                removed.push(row.id);
            } else {
                retained.push(row);
            }
        }
        next.grants = retained;
        // Saved before the rows go, as the exceptions are.
        let noted = (!subjects.is_empty()).then(|| {
            let at = self.moment();
            current.removals.record(subjects.iter().cloned(), at)
        });
        let nothing_goes = removed.is_empty() && !subjects.is_empty();
        if exact_withdrawal && removed.is_empty() {
            // Save before confirming absence. This also records the current
            // grant state when no grant file has been written yet.
            self.save_transition(&mut current, &mut next, &[])?;
        } else if !nothing_goes {
            let result = self.publish(&mut current, next, now_ms, &[], None);
            let projection = current.stored().as_ref().ok().or(current.after_recovery());
            let applied = !removed.is_empty()
                && projection.is_some_and(|projection| {
                    !projection.grants.iter().any(|row| {
                        self.machine_uuid.as_deref() == Some(row.machine_uuid.as_str())
                            && removed.contains(&row.id)
                    })
                });
            if applied {
                // Also when the write failed and only memory lost the rows.
                withdrawal_applied(&subjects);
            } else if let Some(before) = noted {
                current.removals.undo(before);
            }
            result?;
        }
        // Without the file, an older answer could bring them back after a restart.
        // So whoever removes them hears that something failed, and trying again
        // saves it.
        current.removals.flush()?;
        lock(&self.app_approval_exceptions).flush()?;
        Ok(removed)
    }

    fn publish(
        &self,
        state: &mut GrantWriter<'_>,
        next: AgentGrantStoreState,
        now_ms: u64,
        written: &[String],
        deadline: Option<&WebsiteDeadline>,
    ) -> Result<(), AgentGrantStoreError> {
        self.publish_with_classification(state, next, now_ms, written, deadline, &[])
    }

    fn publish_with_classification(
        &self,
        state: &mut GrantWriter<'_>,
        mut next: AgentGrantStoreState,
        now_ms: u64,
        written: &[String],
        deadline: Option<&WebsiteDeadline>,
        waiting: &[std::sync::Weak<ClassificationUpgrade>],
    ) -> Result<(), AgentGrantStoreError> {
        if self.adds_ended_agent(state, &next) {
            return Err(AgentGrantStoreError::WriteFailed {
                detail: "the grant names a Fonso that no longer exists".into(),
            });
        }
        // Wall time never prunes this computer's temporary website rows. One
        // whose elapsed lease has ended grants nothing but stays in memory as
        // the exact row for replacement and replay checks until it is replaced
        // or revoked, or the process ends. Every other row still ends at its
        // wall expiry.
        next.grants
            .retain(|row| self.temporary_here(row) || row.unexpired(now_ms));
        next.grants.retain(|row| !self.ended_by_setting(row));
        next.check()?;
        self.save_transition(state, &mut next, written)?;
        let at = self.moment();
        state.written.note(written, &next, at);
        let ready = enforcement::classification::prepare(
            self,
            state,
            &next.grants,
            written,
            deadline,
            waiting,
        );
        state.issue_websites(
            &next.grants,
            written,
            deadline,
            self.machine_uuid.as_deref(),
        );
        enforcement::classification::publish(&mut state.websites, &next.grants, ready);
        state.install(next);
        self.changed
            .send_modify(|version| *version = version.wrapping_add(1));
        Ok(())
    }

    /// Save every row except this computer's temporary permissions.
    ///
    /// Temporary access lasts only as long as this process: its
    /// deadline also depends on the suspend-inclusive clock, which a file
    /// cannot carry. An older build reading the file checks only the wall
    /// clock, so a saved temporary row would let it grant that access again
    /// within the thirty minutes. The rows stay in memory so later answers can
    /// check the exact row they are replacing. Rows of other
    /// computers are kept: they are inert here and belong to the computer
    /// that wrote them. If this computer's identity is unknown, no temporary
    /// row can be shown to belong elsewhere. Write the file even when
    /// nothing remains, so a temporary answer that replaced an Always grant
    /// durably removes it, and the legacy stores are never read again.
    fn save_without_temporary(
        &self,
        writer: &GrantWriter<'_>,
        state: &mut AgentGrantStoreState,
        direction: GrantWriteDirection,
    ) -> Result<(), GrantWriteFailure> {
        let temporary = |row: &AgentGrant| !self.is_durable(row);
        if !state.grants.iter().any(temporary) {
            return writer.save(state, direction);
        }
        let mut durable = AgentGrantStoreState {
            version: state.version,
            grants: Vec::with_capacity(state.grants.len()),
        };
        let mut held = Vec::new();
        for (index, row) in state.grants.drain(..).enumerate() {
            if temporary(&row) {
                held.push((index, row));
            } else {
                durable.grants.push(row);
            }
        }
        let saved = writer.save(&durable, direction);
        // Rebuild in the original allocation in one pass. Inserting each
        // temporary row separately would keep shifting the permanent rows.
        let mut remaining = durable.grants.into_iter();
        for (index, row) in held {
            let before = index - state.grants.len();
            state.grants.extend(remaining.by_ref().take(before));
            state.grants.push(row);
        }
        state.grants.extend(remaining);
        saved
    }
}

fn subject_of(row: &AgentGrant) -> Removed {
    (row.holder.clone(), row.browser_target, row.subject.clone())
}

/// Replace the row with `row`'s identity, keeping its id even if its previous
/// lifetime already expired, or add `row` under a new id.
fn upsert_row(
    state: &mut AgentGrantStoreState,
    mut row: AgentGrant,
) -> Result<String, AgentGrantStoreError> {
    if let Some(existing) = state
        .grants
        .iter_mut()
        .find(|existing| existing.same_identity(&row))
    {
        row.id = existing.id.clone();
        row.check()?;
        *existing = row.clone();
    } else {
        let mut bytes = [0u8; 16];
        getrandom::getrandom(&mut bytes).map_err(|error| AgentGrantStoreError::WriteFailed {
            detail: error.to_string(),
        })?;
        row.id = format!("grt_{}", hex(&bytes));
        row.check()?;
        state.grants.push(row.clone());
    }
    Ok(row.id)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
pub mod agent_names;
pub mod app_use_approval;
