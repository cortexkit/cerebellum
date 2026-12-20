use super::classification::{ClassificationUse, Issuance};
use super::{lock, AgentGrant, AgentGrants, BrowserTarget, GrantUse};
use std::sync::{Arc, Weak};

/// A selected issuance, without a strong reference to the store or live call.
pub(crate) struct WebsiteReleaseUse {
    store: Weak<AgentGrants>,
    row: AgentGrant,
    issued: Issuance,
}

impl GrantUse {
    pub(crate) fn website_release_use(
        &self,
        classification: Option<&ClassificationUse>,
    ) -> Option<WebsiteReleaseUse> {
        let (row, issued) = if let Some(read) = classification {
            let (row, issued) = read.selected()?;
            (row.clone(), issued.clone())
        } else {
            let issued = if self.row().temporary_website() {
                Issuance::Timed(self.inner.issuance.clone()?)
            } else {
                Issuance::Permanent(self.inner.permanent.clone()?)
            };
            (self.row().clone(), issued)
        };
        (row.browser_target == Some(BrowserTarget::UserBrowser)).then(|| WebsiteReleaseUse {
            store: Arc::downgrade(&self.inner.store),
            row,
            issued,
        })
    }

    pub(crate) fn same_website_selection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner.store, &other.inner.store)
            && self.inner.row == other.inner.row
            && self.inner.same_issuance(other.inner.issuance.as_ref())
            && match (&self.inner.permanent, &other.inner.permanent) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

impl WebsiteReleaseUse {
    pub(crate) fn same_selection(&self, other: &Self) -> bool {
        self.store.ptr_eq(&other.store) && self.row == other.row && self.issued.same(&other.issued)
    }

    pub(crate) fn all_live(uses: &[Self]) -> bool {
        let Some(first) = uses.first() else {
            return false;
        };
        let Some(store) = first.store.upgrade() else {
            return false;
        };
        Self::with_live_check(&store, |live| live(uses))
    }

    /// Keep publication and startup-drain changes ordered with the caller's
    /// immediate enqueue. The callback may only check proofs and enqueue into
    /// reserved capacity, never await or call back into the grant store.
    pub(crate) fn with_live_check<T>(
        store: &AgentGrants,
        check: impl FnOnce(&dyn Fn(&[Self]) -> bool) -> T,
    ) -> T {
        let mut state = lock(&store.state);
        store.revoke_drain.while_checking_ready(|ready| {
            if !ready {
                return check(&|_| false);
            }
            state.websites.refresh(store);
            let now = store.now_ms();
            let Ok(stored) = &state.stored else {
                return check(&|_| false);
            };
            check(&|uses| {
                uses.first().is_some_and(|first| {
                    uses.iter().all(|used| {
                        std::ptr::eq(used.store.as_ptr(), store)
                            && used.row.holder == first.row.holder
                            && store.usable_row(&used.row, now)
                            && stored.grants.contains(&used.row)
                            && used.issued.matches(&state.websites, &used.row)
                    })
                })
            })
        })
    }
}
