//! Finding a permission's row by what it is about, without going through all rows.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use super::{AgentGrant, AgentGrantStoreState, BrowserTarget, GrantHolder, GrantSubject};

/// Who may do what, and where. A store holds at most one row for each.
#[derive(Debug, Clone, Copy)]
pub(super) struct RowIdentity<'a> {
    holder: &'a GrantHolder,
    subject: &'a GrantSubject,
    browser_target: Option<BrowserTarget>,
    machine_uuid: &'a str,
}

impl<'a> RowIdentity<'a> {
    pub(super) fn of(row: &'a AgentGrant) -> Self {
        Self {
            holder: &row.holder,
            subject: &row.subject,
            browser_target: row.browser_target,
            machine_uuid: &row.machine_uuid,
        }
    }
}

// Written out, and not derived, so that tests can count the comparisons.
impl PartialEq for RowIdentity<'_> {
    fn eq(&self, other: &Self) -> bool {
        #[cfg(any(test, permission_fixtures))]
        COMPARISONS.with(|count| count.set(count.get() + 1));
        self.holder == other.holder
            && self.subject == other.subject
            && self.browser_target == other.browser_target
            && self.machine_uuid == other.machine_uuid
    }
}

impl Eq for RowIdentity<'_> {}

impl Hash for RowIdentity<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.holder.hash(state);
        self.subject.hash(state);
        self.browser_target.hash(state);
        self.machine_uuid.hash(state);
    }
}

#[cfg(any(test, permission_fixtures))]
thread_local! {
    /// Comparisons of two rows' identities on this thread.
    pub(super) static COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The rows of one state by identity and id. Used only to look rows up: what
/// is saved keeps the order of the state's own list.
pub(super) struct RowIndex<'a>(HashMap<(RowIdentity<'a>, &'a str), &'a AgentGrant>);

impl<'a> RowIndex<'a> {
    pub(super) fn of(state: &'a AgentGrantStoreState) -> Self {
        let mut rows = HashMap::with_capacity(state.grants.len());
        for row in &state.grants {
            // The first of two equal rows counts, as in a search from the start.
            rows.entry((RowIdentity::of(row), row.id.as_str()))
                .or_insert(row);
        }
        Self(rows)
    }

    /// The row with the same id and identity, whatever its terms.
    pub(super) fn same_row(&self, row: &AgentGrant) -> Option<&'a AgentGrant> {
        self.0
            .get(&(RowIdentity::of(row), row.id.as_str()))
            .copied()
    }
}
