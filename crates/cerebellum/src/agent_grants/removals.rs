//! What was removed since this module started.
//!
//! The person can allow an app on two cards, in two conversations. An answer is
//! applied by its own conversation's next call, which can be long after another
//! answer saved the permission and the person removed it again. Without a memory
//! of the removal that older answer would bring the permission back, without a
//! new card.
//!
//! Nothing is saved: open cards and their answers don't outlive the process
//! either.

use std::collections::HashMap;

use super::{AgentGrants, GrantHolder, GrantSubject};
use crate::cingulate_client::answer_time::{answered_after, Moment};

type Subject = (GrantHolder, GrantSubject);

/// The latest removal of each holder's permission for an app or for the whole
/// computer. Kept under the same lock as the rows.
#[derive(Default)]
pub(super) struct Removals(HashMap<Subject, Moment>);

impl Removals {
    pub(super) fn record(&mut self, removed: Vec<Subject>, at: Moment) {
        self.0
            .extend(removed.into_iter().map(|subject| (subject, at)));
    }

    /// Whether the answer being applied at `now` may write this row.
    pub(super) fn permit(&self, holder: &GrantHolder, subject: &GrantSubject, now: Moment) -> bool {
        self.0
            .get(&(holder.clone(), subject.clone()))
            .is_none_or(|removed| answered_after(*removed, now))
    }
}

impl AgentGrants {
    pub(super) fn moment(&self) -> Moment {
        Moment {
            uptime_ms: self.elapsed_now().map(|now| now.as_nanos() / 1_000_000),
            wall_ms: self.now_ms(),
        }
    }
}
