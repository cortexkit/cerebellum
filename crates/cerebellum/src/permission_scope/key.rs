use subc_protocol::{scope::ScopeStamp, Principal};

/// One session scope, as a stamp names it.
#[derive(Debug, Clone, Eq)]
pub struct ScopeKey {
    pub owner: Principal,
    pub scope_ref: String,
    pub scope_epoch: u64,
}

impl PartialEq for ScopeKey {
    fn eq(&self, other: &Self) -> bool {
        self.projection() == other.projection()
    }
}

impl std::hash::Hash for ScopeKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.projection().hash(state);
    }
}

impl ScopeKey {
    /// An older epoch of the same scope names an ended session.
    #[cfg(any(windows, test, takeover_timed_approval_reviewed))]
    pub(crate) fn precedes(&self, current: &Self) -> bool {
        self.scope_epoch < current.scope_epoch
            && self.scope_ref == current.scope_ref
            && self.projection().0 == current.projection().0
    }

    pub(crate) fn projection(&self) -> (String, &str, u64) {
        let owner = cerebellum_core::principal::read_legacy_scope_owner(&self.owner);
        (
            cerebellum_core::principal::principal_label(&Some(owner)),
            &self.scope_ref,
            self.scope_epoch,
        )
    }

    pub fn from_stamp(stamp: &ScopeStamp) -> Self {
        Self {
            owner: stamp.owner.clone(),
            scope_ref: stamp.scope_ref.clone(),
            scope_epoch: stamp.scope_epoch,
        }
    }

    /// Whether `stamp` names this scope.
    pub fn names(&self, stamp: &ScopeStamp) -> bool {
        self == &Self::from_stamp(stamp)
    }

    /// Whether `other` names the same scope with the owner spelled the same
    /// way, unlike `==`, which reads the retired `prefrontal-core` spelling as
    /// `prefrontal` for lifecycle matching.
    pub(crate) fn is_exactly(&self, other: &Self) -> bool {
        self.owner == other.owner
            && self.scope_ref == other.scope_ref
            && self.scope_epoch == other.scope_epoch
    }
}
