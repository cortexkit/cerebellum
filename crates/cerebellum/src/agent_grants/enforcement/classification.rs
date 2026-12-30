//! A held Your Chrome action can carry its classification through the exact
//! replacement it asked the person to approve. The selected grant itself does
//! not follow the replacement; only the call's revocation checks do.

use super::{GrantDemand, GrantUse};
use crate::agent_grants::{
    AgentGrant, AgentGrants, BrowserTarget, GrantState, WebsiteDeadline, WebsiteLeases,
};
use crate::authorization::{HazardClass, Severity, OBSERVE};
use crate::CancelHandle;
use std::sync::{Arc, OnceLock, Weak};

#[derive(Clone)]
pub(super) enum Issuance {
    Timed(Arc<WebsiteDeadline>),
    Permanent(Arc<()>),
}

impl Issuance {
    fn select(websites: &mut WebsiteLeases, row: &AgentGrant) -> Option<Self> {
        if row.temporary_website() {
            websites.issuance(row).cloned().map(Self::Timed)
        } else {
            Some(Self::Permanent(websites.permanent_witness(row)))
        }
    }

    pub(super) fn matches(&self, websites: &WebsiteLeases, row: &AgentGrant) -> bool {
        match self {
            Self::Timed(issued) => websites
                .issuance(row)
                .is_some_and(|at| Arc::ptr_eq(at, issued)),
            Self::Permanent(issued) => websites.matches_permanent_witness(row, issued),
        }
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Timed(a), Self::Timed(b)) => Arc::ptr_eq(a, b),
            (Self::Permanent(a), Self::Permanent(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

pub(crate) struct ClassificationUse {
    predecessor: GrantUse,
    issuance: Option<Issuance>,
    successor: OnceLock<(AgentGrant, Issuance)>,
}

impl ClassificationUse {
    pub(crate) fn new(predecessor: &GrantUse) -> Option<Arc<Self>> {
        let selected = &predecessor.inner;
        let GrantDemand::Browser {
            target: BrowserTarget::UserBrowser,
            severity,
            hazards,
            ..
        } = &selected.demand
        else {
            return None;
        };
        if *severity != Severity::new(OBSERVE, false, false) || !hazards.is_empty() {
            return None;
        }
        let issuance = if selected.row.temporary_website() {
            selected.issuance.clone().map(Issuance::Timed)
        } else {
            selected.permanent.clone().map(Issuance::Permanent)
        };
        Some(Arc::new(Self {
            predecessor: predecessor.clone(),
            issuance,
            successor: OnceLock::new(),
        }))
    }

    fn predecessor_live(&self, state: &GrantState, now: u64) -> bool {
        self.issuance
            .as_ref()
            .is_some_and(|issued| self.live(state, now, self.predecessor.row(), issued))
    }

    fn live(&self, state: &GrantState, now: u64, row: &AgentGrant, issued: &Issuance) -> bool {
        self.predecessor.inner.store.usable_row(row, now)
            && state
                .stored()
                .as_ref()
                .is_ok_and(|stored| stored.grants.contains(row))
            && issued.matches(&state.websites, row)
    }

    pub(crate) fn is_live(&self) -> bool {
        let store = &self.predecessor.inner.store;
        let mut state = store.state.lock();
        let now = store.now_ms();
        // The store publishes the successor and the proof under the same lock.
        // A watcher that no longer finds the predecessor can already see its
        // exact successor, if the held answer qualified for a handoff.
        let Some((row, issued)) = self.selected() else {
            return false;
        };
        if matches!(issued, Issuance::Timed(_)) {
            state.websites.refresh(store);
        }
        self.live(&state, now, row, issued)
    }

    pub(crate) fn row(&self) -> &AgentGrant {
        self.predecessor.row()
    }

    pub(super) fn selected(&self) -> Option<(&AgentGrant, &Issuance)> {
        match self.successor.get() {
            Some((row, issued)) => Some((row, issued)),
            None => self.issuance.as_ref().map(|issued| (self.row(), issued)),
        }
    }
}

/// Kept by a live caller while it waits on the exact registered offer. The
/// offer holds only a weak reference; detaching cannot carry the classification.
pub(crate) struct ClassificationUpgrade {
    read: Arc<ClassificationUse>,
    card: String,
    action: GrantDemand,
    cancel: CancelHandle,
}

impl ClassificationUpgrade {
    /// A closed card can refuse a waiter even though the read still qualifies.
    /// Let the caller test that distinction without taking an upgrade away.
    #[cfg(test)]
    pub(crate) fn can_arm_for_test(
        read: &Arc<ClassificationUse>,
        store: &AgentGrants,
        card: &str,
        action: GrantDemand,
        cancel: CancelHandle,
    ) -> bool {
        Self::arm(read, store, card, action, cancel).is_some()
    }

    pub(crate) fn arm(
        read: &Arc<ClassificationUse>,
        store: &AgentGrants,
        card: &str,
        action: GrantDemand,
        cancel: CancelHandle,
    ) -> Option<Arc<Self>> {
        let old = &read.predecessor.inner;
        let GrantDemand::Browser {
            target: BrowserTarget::UserBrowser,
            origin,
            ..
        } = &action
        else {
            return None;
        };
        if !matches!(&old.demand, GrantDemand::Browser { origin: read_origin, .. } if read_origin == origin)
            || !std::ptr::eq(store, old.store.as_ref())
            || cancel.is_cancelled()
            || action.covers(&old.row)
            || read.successor.get().is_some()
            || !read.is_live()
        {
            return None;
        }
        Some(Arc::new(Self {
            read: Arc::clone(read),
            card: card.into(),
            action,
            cancel,
        }))
    }

    fn covers_predecessor(&self, successor: &AgentGrant) -> bool {
        let GrantDemand::Browser { target, origin, .. } = &self.action else {
            return false;
        };
        let predecessor = self.read.row();
        GrantDemand::Browser {
            target: *target,
            origin: origin.clone(),
            severity: Severity::new(
                predecessor.max_level,
                predecessor
                    .hazards
                    .contains(&HazardClass::CredentialFormSubmit),
                predecessor
                    .hazards
                    .contains(&HazardClass::FinancialFormSubmit),
            ),
            hazards: predecessor.hazards.iter().copied().collect(),
        }
        .covers(successor)
    }
}

/// Called only after saving the answer and before publishing its new row.
/// Recheck the old issuance and new deadline now: a slow save can outlast
/// either lease, even when the approval arrived before expiry.
pub(in crate::agent_grants) fn prepare(
    store: &AgentGrants,
    state: &mut GrantState,
    rows: &[AgentGrant],
    written: &[String],
    deadline: Option<&WebsiteDeadline>,
    waiting: &[Weak<ClassificationUpgrade>],
) -> Vec<(Weak<ClassificationUpgrade>, usize)> {
    if waiting.is_empty() {
        return Vec::new();
    }
    let time = state.websites.sample(store);
    if !time.continuous() || deadline.is_some_and(|deadline| !deadline.live_at(&time)) {
        return Vec::new();
    }
    waiting
        .iter()
        .filter_map(|waiting| {
            let pending = waiting.upgrade()?;
            let predecessor = pending.read.row();
            // An answer for a different scope is a separate grant, not a replacement for this read.
            if pending.cancel.is_cancelled()
                || !std::ptr::eq(store, pending.read.predecessor.inner.store.as_ref())
                || pending.read.successor.get().is_some()
                || !written.contains(&predecessor.id)
                || !pending.read.predecessor_live(state, time.wall_ms)
            {
                return None;
            }
            let index = rows.iter().position(|row| {
                row.id == predecessor.id
                    && row.same_identity(predecessor)
                    && row.elicitation_ref() == Some(pending.card.as_str())
                    && store.usable_row(row, time.wall_ms)
                    && pending.action.covers(row)
                    && pending.covers_predecessor(row)
            })?;
            Some((waiting.clone(), index))
        })
        .collect()
}

pub(in crate::agent_grants) fn publish(
    websites: &mut WebsiteLeases,
    rows: &[AgentGrant],
    ready: Vec<(Weak<ClassificationUpgrade>, usize)>,
) {
    for (pending, index) in ready {
        let Some(pending) = pending.upgrade() else {
            continue;
        };
        if !pending.cancel.is_cancelled() {
            let row = &rows[index];
            if let Some(issued) = Issuance::select(websites, row) {
                let _ = pending.read.successor.set((row.clone(), issued));
            }
        }
    }
}
