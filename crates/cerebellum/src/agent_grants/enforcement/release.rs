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
        let mut state = lock(&store.state);
        // No exception for an answer the dispatcher was allowed to use while
        // the first revoke drain was in progress.
        if !store.revoke_drain.ready() {
            return false;
        }
        state.websites.refresh(&store);
        let now = store.now_ms();
        let Ok(stored) = &state.stored else {
            return false;
        };
        uses.iter().all(|used| {
            used.store.ptr_eq(&first.store)
                && used.row.holder == first.row.holder
                && store.usable_row(&used.row, now)
                && stored.grants.contains(&used.row)
                && used.issued.matches(&state.websites, &used.row)
        }) && store.revoke_drain.ready()
    }
}
