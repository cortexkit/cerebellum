//! A dispatch retains the row it selected, not merely permission to look up
//! another covering row. Revocation must stop that work even when a broader
//! grant could have admitted a new dispatch.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::MutexGuard;

use crate::authorization::{HazardClass, Severity};
use crate::browser_standing_grants::{
    domain_covers, origin_is_public, WallClock, MAX_ALL_SITES_LEVEL,
};
use crate::computer_grants::{
    shared_runtimes::names_shared_runtime, terminal_apps::is_terminal, AppCode, GrantNeed,
};

#[cfg(any(windows, test, permission_fixtures))]
use super::publication::HeldPublications;
use super::{
    lock, AgentGrant, AgentGrantStoreError, AgentGrantStoreState, AgentGrants, BrowserTarget,
    GrantCell, GrantHolder, GrantState, GrantSubject, InMemoryAgentGrantStorage, LegacyGrantSource,
    Requested, Why,
};
use crate::grant_revokes::BrowserWait;

pub(super) mod classification;
mod release;
pub(crate) use release::WebsiteReleaseUse;

impl AgentGrant {
    pub(crate) fn browser_severity(&self) -> Severity {
        Severity::new(
            self.max_level,
            self.hazards.contains(&HazardClass::CredentialFormSubmit),
            self.hazards.contains(&HazardClass::FinancialFormSubmit),
        )
    }
}

#[derive(Clone)]
pub enum GrantDemand {
    Browser {
        target: BrowserTarget,
        origin: String,
        severity: Severity,
        hazards: BTreeSet<HazardClass>,
    },
    App {
        bundle: String,
        code: Arc<dyn AppCode>,
    },
    Takeover,
}

impl GrantDemand {
    pub fn computer(need: &GrantNeed) -> Self {
        match need {
            GrantNeed::App {
                bundle_identity,
                code,
                ..
            } => Self::App {
                bundle: bundle_identity.clone(),
                code: Arc::clone(code),
            },
            GrantNeed::Takeover => Self::Takeover,
        }
    }

    pub fn covers(&self, row: &AgentGrant) -> bool {
        match self {
            Self::Browser {
                target,
                origin,
                severity,
                hazards,
            } => {
                if row.browser_target != Some(*target)
                    || !row.browser_severity().covers(*severity)
                    || !hazards.iter().all(|hazard| row.hazards.contains(hazard))
                {
                    return false;
                }
                match &row.subject {
                    GrantSubject::Origin(granted) => granted == origin,
                    GrantSubject::Domain(domain) => domain_covers(domain, origin),
                    GrantSubject::AllSites => {
                        hazards.is_empty()
                            && !severity.credential
                            && !severity.financial
                            && row.max_level <= MAX_ALL_SITES_LEVEL
                            && origin_is_public(origin)
                            && crate::chat_services::all_sites_allow_tier(origin, severity.tier)
                    }
                    _ => false,
                }
            }
            Self::App { bundle, code } => {
                row.browser_target.is_none()
                    && match &row.subject {
                        #[cfg(any(windows, test, permission_fixtures))]
                        GrantSubject::WholeComputer => matches!(code.process_approval(), Ok(None)),
                        #[cfg(not(any(windows, test, permission_fixtures)))]
                        GrantSubject::WholeComputer => true,
                        GrantSubject::App(granted) => {
                            granted == bundle
                                && row.designated_requirement.as_deref().is_some_and(
                                    |requirement| code.satisfies(requirement).unwrap_or(false),
                                )
                        }
                        _ => false,
                    }
                    && row.may_cover(|| {
                        // A yes for the whole computer is about every app that
                        // runs in a runtime, so it covers one.
                        is_terminal(bundle, code.as_ref())
                            || if row.subject == GrantSubject::WholeComputer {
                                crate::chat_services::of_app(bundle, code.as_ref())
                            } else {
                                names_shared_runtime(bundle)
                            }
                    })
            }
            Self::Takeover => {
                row.browser_target.is_none() && row.subject == GrantSubject::WholeComputer
            }
        }
    }
}

/// Why a selected grant can't be used any longer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantLapse {
    /// It was revoked, replaced or has expired.
    Ended,
    /// It may still stand, but the program couldn't be confirmed to be the one
    /// it was given for.
    ProgramUnconfirmed,
}

/// Owned by the admitted action and rechecked at its commit boundary. A
/// temporary website use stays tied to its issuance. Other uses recheck an
/// in-place replacement against the original demand, not a substitute row.
#[derive(Clone)]
pub struct GrantUse {
    inner: Arc<GrantUseState>,
}

struct GrantUseState {
    store: Arc<AgentGrants>,
    row: AgentGrant,
    demand: GrantDemand,
    issuance: Option<Arc<super::WebsiteDeadline>>,
    permanent: Option<Arc<()>>,
    /// Turns true when the person refuses the app, or the mouse and keyboard, in
    /// the conversation that uses them. The row may be a wider yes, which stands
    /// for everything else.
    refused: Option<Arc<AtomicBool>>,
}

type SelectedGrant = (
    AgentGrant,
    Option<Arc<super::WebsiteDeadline>>,
    Option<Arc<()>>,
);

impl PartialEq for GrantUse {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner.store, &other.inner.store)
            && self.inner.row == other.inner.row
            && self.inner.same_issuance(other.inner.issuance.as_ref())
            && match (&self.inner.demand, &other.inner.demand) {
                (
                    GrantDemand::Browser {
                        target: a,
                        origin: b,
                        severity: c,
                        hazards: d,
                    },
                    GrantDemand::Browser {
                        target: e,
                        origin: f,
                        severity: g,
                        hazards: h,
                    },
                ) => (a, b, c, d) == (e, f, g, h),
                (
                    GrantDemand::App { bundle: a, code: b },
                    GrantDemand::App { bundle: c, code: d },
                ) => a == c && Arc::ptr_eq(b, d),
                (GrantDemand::Takeover, GrantDemand::Takeover) => true,
                _ => false,
            }
    }
}
impl Eq for GrantUse {}

impl GrantUseState {
    fn same_issuance(&self, current: Option<&Arc<super::WebsiteDeadline>>) -> bool {
        match (self.issuance.as_ref(), current) {
            (None, None) => true,
            (Some(selected), Some(current)) => Arc::ptr_eq(selected, current),
            _ => false,
        }
    }

    fn is_refused(&self) -> bool {
        self.refused
            .as_ref()
            .is_some_and(|refused| refused.load(Ordering::Acquire))
    }

    /// Read the elapsed clock if the row that stands for this use now has an end.
    fn refresh_lease(&self, state: &mut GrantState) {
        let ends = state.stored().as_ref().is_ok_and(|stored| {
            stored
                .grants
                .iter()
                .any(|row| row.id == self.row.id && row.expires_at_ms.is_some())
        });
        if ends {
            state.websites.refresh(&self.store);
        }
    }

    fn usable(&self, state: &GrantState, row: &AgentGrant, now: u64) -> bool {
        let issuance = state.websites.issuance(row);
        !self.is_refused()
            && (row.expires_at_ms.is_none() || issuance.is_some())
            && (row.browser_target.is_none() || self.same_issuance(issuance))
            && self.store.usable_row(row, now)
    }
}

impl std::fmt::Debug for GrantUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrantUse")
            .field("id", &self.inner.row.id)
            .finish_non_exhaustive()
    }
}

impl GrantUse {
    pub fn row(&self) -> &AgentGrant {
        &self.inner.row
    }

    pub fn is_live(&self) -> bool {
        self.confirmed_row(|_, _, _| ()).is_ok()
    }

    /// The full check for a launch: the current row that still covers the
    /// original demand, and the store's publication count read while that row
    /// was confirmed. Signature checks can read the process, so call this
    /// outside any lock whose holder must not wait.
    ///
    /// A temporary website grant refuses. No launch selects one, and the final
    /// admission checks only wall-clock expiry, which does not end it.
    #[cfg(any(windows, test, permission_fixtures))]
    pub fn prove_for_launch(&self) -> Result<LaunchRowProof, GrantLapse> {
        if self.inner.row.temporary_website() {
            return Err(GrantLapse::Ended);
        }
        self.confirmed_row(|store, state, row| {
            (
                store.state.publication(state),
                state.websites.issuance(row).cloned(),
            )
        })
        .map(|(row, (publication, lease))| LaunchRowProof {
            row,
            publication,
            lease,
        })
    }

    /// `under_state` runs while the confirmed row is still the stored one.
    fn confirmed_row<T>(
        &self,
        under_state: impl Fn(&AgentGrants, &MutexGuard<'_, GrantState>, &AgentGrant) -> T,
    ) -> Result<(AgentGrant, T), GrantLapse> {
        let store = &self.inner.store;
        loop {
            let current = {
                let mut state = store.state.lock();
                let now = store.now_ms();
                self.inner.refresh_lease(&mut state);
                state.counting().and_then(|mut rows| {
                    rows.find(|row| {
                        row.id == self.inner.row.id
                            && row.holder == self.inner.row.holder
                            && self.inner.usable(&state, row, now)
                    })
                    .cloned()
                })
            }
            .ok_or(GrantLapse::Ended)?;
            // Signature verification may read the process. Do not hold the
            // store lock across that work; then confirm the row did not change.
            if !self.inner.demand.covers(&current) {
                return Err(match self.inner.demand {
                    GrantDemand::App { .. } => GrantLapse::ProgramUnconfirmed,
                    _ => GrantLapse::Ended,
                });
            }
            let mut state = store.state.lock();
            let now = store.now_ms();
            self.inner.refresh_lease(&mut state);
            let unchanged = state
                .counting()
                .ok_or(GrantLapse::Ended)?
                .any(|row| *row == current);
            if unchanged {
                return self
                    .inner
                    .usable(&state, &current, now)
                    .then(|| {
                        let seen = under_state(store, &state, &current);
                        (current, seen)
                    })
                    .ok_or(GrantLapse::Ended);
            }
        }
    }

    pub async fn invalidated_if(&self, is_live: impl Fn() -> bool) {
        let mut changed = self.inner.store.changed.subscribe();
        let mut clock_changed = self.inner.store.clock.subscribe();
        loop {
            if !is_live() {
                return;
            }
            // Keep the existing recheck while an action is active. A temporary
            // website use wakes when its elapsed lease ends, so a wall clock
            // set forward can neither end it early nor make this loop spin.
            // Other uses wake at the first end of their current row, on the wall
            // clock or the elapsed one.
            let store = &self.inner.store;
            let remaining = match &self.inner.issuance {
                Some(deadline) => store.website_remaining_ms(deadline),
                None => {
                    let state = store.state.lock();
                    let row = state.stored().as_ref().ok().and_then(|stored| {
                        stored.grants.iter().find(|row| {
                            row.id == self.inner.row.id && row.holder == self.inner.row.holder
                        })
                    });
                    let wall = row
                        .and_then(|row| row.expires_at_ms)
                        .map_or(1000, |end| end.saturating_sub(store.now_ms()));
                    row.and_then(|row| state.websites.issuance(row))
                        .map_or(wall, |lease| wall.min(store.website_remaining_ms(lease)))
                }
            };
            tokio::select! {
                _ = changed.changed() => {},
                _ = async { match clock_changed.as_mut() { Some(clock) => { let _ = clock.changed().await; }, None => std::future::pending().await } } => {},
                _ = tokio::time::sleep(std::time::Duration::from_millis(remaining.clamp(1, 1000))) => {},
            }
        }
    }

    pub(crate) fn register(&self, call: &Arc<crate::grant_enforcement::CallGrants>) {
        let mut active = lock(&self.inner.store.active);
        active.retain(|call| call.strong_count() > 0);
        if !active
            .iter()
            .any(|existing| existing.ptr_eq(&Arc::downgrade(call)))
        {
            active.push(Arc::downgrade(call));
        }
    }
}

/// What a launch's full check proved for one selected row.
#[cfg(any(windows, test, permission_fixtures))]
pub struct LaunchRowProof {
    row: AgentGrant,
    publication: u64,
    /// The elapsed end of a row that has one.
    lease: Option<Arc<super::WebsiteDeadline>>,
}

#[cfg(any(windows, test, permission_fixtures))]
impl GrantUse {
    /// The final admission step before an irreversible launch effect. The
    /// caller may hold a lock other threads wait on, so this never waits for
    /// the store, never reads its rows and never allocates. It refuses when a
    /// publication is in progress or has completed since any row in `proven`
    /// was proved, when the publication count is poisoned, or when `uses` span
    /// more than one store. Any publication counts, even of unrelated rows. On
    /// success no publication can start until the returned value is dropped.
    /// Check `proven_rows_unexpired` after this and the other final checks.
    pub(crate) fn admit_proven<'a>(
        uses: &'a [GrantUse],
        proven: &[LaunchRowProof],
    ) -> Option<impl Sized + 'a> {
        let Some(first) = uses.first() else {
            return proven.is_empty().then_some(None::<HeldPublications<'a>>);
        };
        let store = &first.inner.store;
        if uses.len() != proven.len()
            || !uses
                .iter()
                .all(|grant| Arc::ptr_eq(&grant.inner.store, store))
        {
            return None;
        }
        let publications = store.state.exclude_writers()?;
        uses.iter()
            .zip(proven)
            .all(|(grant, proof)| {
                proof.publication == publications.count()
                    && proof.row.id == grant.inner.row.id
                    && proof.row.holder == grant.inner.row.holder
            })
            .then_some(Some(publications))
    }

    /// Whether every proved row is still unexpired by its store's clocks, its
    /// agent still exists and the person hasn't refused it since. The last
    /// grant check before a launch's irreversible step.
    pub fn proven_rows_unexpired(uses: &[GrantUse], proven: &[LaunchRowProof]) -> bool {
        uses.len() == proven.len()
            && uses.iter().zip(proven).all(|(grant, proof)| {
                let store = &grant.inner.store;
                !grant.inner.is_refused()
                    && store.usable_row(&proof.row, store.now_ms())
                    && proof
                        .lease
                        .as_ref()
                        .is_none_or(|lease| store.lies_ahead(lease))
            })
    }
}

#[cfg(any(test, permission_fixtures))]
impl AgentGrants {
    /// Lets a test read-lock the rows, as an ordinary reader does, while a
    /// launch makes its final check.
    pub fn hold_state_for_test(&self) -> impl Sized + '_ {
        self.state.lock()
    }
}

struct EmptyLegacy;
impl LegacyGrantSource for EmptyLegacy {
    fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
        Ok(AgentGrantStoreState::default())
    }
}

impl AgentGrants {
    pub fn unavailable(error: AgentGrantStoreError) -> Self {
        let mut store = Self::in_memory(None);
        store.state = GrantCell::new(Arc::new(InMemoryAgentGrantStorage::default()), Err(error));
        store
    }
    pub fn in_memory(machine_uuid: Option<String>) -> Self {
        Self::open(
            Arc::new(InMemoryAgentGrantStorage::default()),
            &EmptyLegacy,
            machine_uuid,
        )
    }

    pub fn with_clock(mut self, clock: Arc<dyn WallClock>) -> Self {
        self.clock = clock;
        self.begin_removals();
        self
    }

    pub fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    pub fn machine_uuid(&self) -> Option<&str> {
        self.machine_uuid.as_deref()
    }

    pub fn can_record(&self) -> bool {
        self.machine_uuid.is_some() && self.store_error().is_none()
    }

    /// Whether this holder has a lasting yes for the whole computer.
    pub(crate) fn lasting_whole_computer(&self, holder: &GrantHolder) -> bool {
        self.live_grants(self.now_ms(), |row| {
            row.holder == *holder
                && row.subject == GrantSubject::WholeComputer
                && row.expires_at_ms.is_none()
        })
        .is_ok_and(|rows| !rows.is_empty())
    }

    pub fn is_in_use(&self, id: &str) -> bool {
        lock(&self.active)
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .any(|call| call.uses_row(id))
    }

    /// Remove this row. `requested_at_ms` is when the person asked for it, if that was
    /// earlier. What older answers wrote about the same since then goes with it.
    pub fn revoke_with_stopping(
        &self,
        id: &str,
        now_ms: u64,
        requested_at_ms: Option<u64>,
        on_whole_computer_withdrawal: impl FnOnce(&str),
    ) -> Result<(crate::permission_revoke::RevokeOutcome, bool), AgentGrantStoreError> {
        use crate::permission_revoke::RevokeOutcome;
        // Serialize use registration with durable revocation. Work that has
        // finished while the write was pending is not reported as stopping;
        // a later registration cannot start effects under the removed row.
        let active = lock(&self.active);
        let mut whole_computer_agent = None;
        let mut applied = false;
        // A wall stamp can come from another clock or straddle a clock
        // setback. It cannot prove a grant was accepted after the revoke, so
        // the row that the removal names always goes.
        let result = self.revoke_matching_inner(
            now_ms,
            Why::Removed { exact: true },
            requested_at_ms.map(|at_ms| Requested {
                at_ms,
                ..Requested::default()
            }),
            |row| row.id == id,
            |removed| {
                applied = true;
                whole_computer_agent = removed
                    .iter()
                    .find(|(_, _, subject)| *subject == GrantSubject::WholeComputer)
                    .map(|(holder, ..)| holder.agent_id().to_owned());
            },
        );
        let stopping = applied
            && result.as_ref().is_ok_and(|removed| {
                active
                    .iter()
                    .filter_map(std::sync::Weak::upgrade)
                    .any(|call| removed.iter().any(|id| call.uses_row(id)))
            });
        drop(active);
        if let Some(agent) = whole_computer_agent {
            on_whole_computer_withdrawal(&agent);
        }
        let removed = result?;
        if removed.is_empty() {
            return Ok((RevokeOutcome::NotFound, false));
        }
        Ok((RevokeOutcome::Revoked, stopping))
    }

    pub fn authorize(
        self: &Arc<Self>,
        holder: &GrantHolder,
        demand: GrantDemand,
    ) -> Option<GrantUse> {
        self.authorize_filtered(holder, demand, |_| true)
    }

    pub fn authorize_filtered(
        self: &Arc<Self>,
        holder: &GrantHolder,
        demand: GrantDemand,
        eligible: impl Fn(&AgentGrant) -> bool,
    ) -> Option<GrantUse> {
        self.authorize_until_refused(holder, demand, eligible, None)
    }

    /// Whether a row allows this at a public address. It lets nothing go ahead.
    pub(crate) fn covers(&self, holder: &GrantHolder, demand: &GrantDemand) -> bool {
        self.authorization_row(holder, demand, |row| self.reusable(row))
            .is_some()
    }

    /// A use that also ends when `refused` turns true. Whoever sets it calls
    /// [`Self::wake_running_uses`].
    pub(crate) fn authorize_until_refused(
        self: &Arc<Self>,
        holder: &GrantHolder,
        demand: GrantDemand,
        eligible: impl Fn(&AgentGrant) -> bool,
        refused: Option<Arc<AtomicBool>>,
    ) -> Option<GrantUse> {
        let row =
            self.authorization_row(holder, &demand, |row| self.reusable(row) && eligible(row));
        if row.is_none() {
            let _ = crate::grant_revokes::BROWSER_GRANT_GATED.try_with(|gated| {
                if gated.get() != BrowserWait::SharedRow {
                    gated.set(
                        gated
                            .get()
                            .max(self.browser_wait(holder, &demand, eligible)),
                    );
                }
            });
        }
        row.map(|(row, issuance, permanent)| GrantUse {
            inner: Arc::new(GrantUseState {
                store: Arc::clone(self),
                row,
                demand,
                issuance,
                permanent,
                refused,
            }),
        })
        .filter(|used| used.inner.issuance.is_none() || used.is_live())
    }

    /// Let every running call check its uses again now, as a removal does.
    pub(crate) fn wake_running_uses(&self) {
        self.changed
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    pub fn reusable(&self, row: &AgentGrant) -> bool {
        // The old computer-grants file stored app approvals from consent cards
        // without the card ID. Those approvals must still wait for queued
        // revokes. Grants issued automatically by computer_use.app_approval
        // need no card, so they do not wait.
        self.revoke_drain.ready()
            || row.setting_issued()
            || crate::grant_revokes::IN_CALL_ANSWER
                .try_with(|id| row.elicitation_ref() == Some(id.as_str()))
                .unwrap_or(false)
    }

    pub fn covered_while_draining(&self, holder: &GrantHolder, demand: &GrantDemand) -> bool {
        !self.revoke_drain.ready()
            && self
                .authorization_row(holder, demand, |row| !row.setting_issued())
                .is_some()
    }

    /// A paused row is a reason to wait, never a reason to act. Do not wait
    /// for the first key book from Connected Devices on behalf of unrelated
    /// sites or the person's Chrome.
    pub(crate) fn browser_wait(
        &self,
        holder: &GrantHolder,
        demand: &GrantDemand,
        eligible: impl Fn(&AgentGrant) -> bool,
    ) -> BrowserWait {
        if !self.revoke_drain.ready()
            && self
                .authorization_row(holder, demand, |row| eligible(row) && !row.setting_issued())
                .is_some()
        {
            return BrowserWait::Removals;
        }
        if !matches!(
            demand,
            GrantDemand::Browser {
                target: BrowserTarget::AgentProfile,
                ..
            }
        ) || !self.fleet.awaiting_first_book()
        {
            return BrowserWait::Ready;
        }
        let matches = self.shared_rows().iter().any(|shared| {
            let row = shared.terms();
            shared.is_paused() && row.holder == *holder && demand.covers(row) && eligible(row)
        });
        if matches {
            BrowserWait::SharedRow
        } else {
            BrowserWait::Ready
        }
    }

    pub async fn wait_for_browser_permissions(&self, wait: BrowserWait) {
        match wait {
            BrowserWait::Ready => {}
            BrowserWait::Removals => self.revoke_drain.wait().await,
            BrowserWait::SharedRow => {
                tokio::join!(self.revoke_drain.wait(), self.fleet.wait_for_first_book());
            }
        }
    }

    fn authorization_row(
        &self,
        holder: &GrantHolder,
        demand: &GrantDemand,
        eligible: impl Fn(&AgentGrant) -> bool,
    ) -> Option<SelectedGrant> {
        let target = match demand {
            GrantDemand::Browser { target, .. } => Some(*target),
            GrantDemand::App { .. } | GrantDemand::Takeover => None,
        };
        if target == Some(BrowserTarget::UserBrowser) {
            // No signed record allows anything in the person's own browser, so
            // this looks only at the rows of this computer.
            // Browser demands are pure comparisons. Select the row and its
            // issuance together, so even an identical replacement cannot lend
            // a new witness to a caller that used the previous row.
            let mut state = self.state.lock();
            state.websites.refresh(self);
            let now = self.now_ms();
            let row = state
                .stored()
                .as_ref()
                .ok()?
                .grants
                .iter()
                .filter(|row| {
                    row.holder == *holder
                        && row.browser_target == target
                        && self.machine_uuid.as_deref() == Some(row.machine_uuid.as_str())
                        && self.usable_row(row, now)
                        && (!row.temporary_website() || state.websites.issuance(row).is_some())
                        && eligible(row)
                        && demand.covers(row)
                })
                .max_by(|left, right| compare_specificity(left, right))?
                .clone();
            let issuance = state.websites.issuance(&row).cloned();
            let permanent =
                (!row.temporary_website()).then(|| state.websites.permanent_witness(&row));
            return Some((row, issuance, permanent));
        }
        let rows = self
            .live_grants(self.now_ms(), |row| {
                row.holder == *holder && row.browser_target == target
            })
            .ok()?;
        rows.into_iter()
            .filter(|(row, _)| {
                eligible(row) && self.usable_row(row, self.now_ms()) && demand.covers(row)
            })
            .max_by(|(left, _), (right, _)| compare_specificity(left, right))
            .map(|(row, issuance)| {
                // Only a website use stays tied to its issuance. One of an app
                // follows its row, so a new yes during the call carries it on.
                let issuance = issuance.filter(|_| row.browser_target.is_some());
                (row, issuance, None)
            })
    }
}

impl std::fmt::Debug for AgentGrants {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentGrants")
            .field("machine_uuid", &self.machine_uuid)
            .finish_non_exhaustive()
    }
}

fn specificity(subject: &GrantSubject) -> (u8, usize) {
    match subject {
        GrantSubject::App(_) | GrantSubject::Origin(_) => (2, 0),
        GrantSubject::Domain(domain) => (1, domain.len()),
        GrantSubject::WholeComputer | GrantSubject::AllSites => (0, 0),
    }
}

/// The most specific row is chosen, but one of this computer before any shared one:
/// a shared row allows less where the network matters, and a second yes must not
/// take away what the first one gave.
fn compare_specificity(left: &AgentGrant, right: &AgentGrant) -> std::cmp::Ordering {
    (!left.is_shared())
        .cmp(&!right.is_shared())
        .then_with(|| specificity(&left.subject).cmp(&specificity(&right.subject)))
        .then_with(|| right.id.cmp(&left.id))
}
