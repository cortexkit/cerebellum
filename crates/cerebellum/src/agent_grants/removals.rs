//! What was removed since this module started.
//!
//! The person can allow an app on two cards, in two conversations. An answer is
//! applied by its own conversation's next call, which can be long after another
//! answer saved the permission and the person removed it again. Without a memory
//! of the removal that older answer would bring the permission back, without a
//! new card.
//!
//! Nothing is saved, but the cards are. So after a restart an answer from before
//! it can still arrive, and nobody knows then whether its permission was removed
//! in between. Such an answer counts for nothing.

use std::collections::HashMap;

use super::{AgentGrants, GrantHolder, GrantSubject};
use crate::cingulate_client::answer_time::{answered_after, answered_before, Moment};

type Subject = (GrantHolder, GrantSubject);

/// The latest removal of each holder's permission for an app or for the whole
/// computer. Kept under the same lock as the rows.
#[derive(Default)]
pub(super) struct Removals {
    /// When the grants were opened.
    opened: Option<Moment>,
    latest: HashMap<Subject, Moment>,
}

impl Removals {
    pub(super) fn begin(&mut self, opened: Moment) {
        self.opened = Some(opened);
    }

    pub(super) fn record(&mut self, removed: Vec<Subject>, at: Moment) {
        self.latest
            .extend(removed.into_iter().map(|subject| (subject, at)));
    }

    /// Whether the answer being applied at `now` may write this row.
    pub(super) fn permit(&self, holder: &GrantHolder, subject: &GrantSubject, now: Moment) -> bool {
        // An app's card also offers the whole computer, which includes the app. So
        // an older answer for either would give back what the person removed.
        let concerns = |removed: &GrantSubject| {
            [subject, removed].contains(&&GrantSubject::WholeComputer) || removed == subject
        };
        self.opened
            .is_none_or(|opened| !answered_before(opened, now))
            && self
                .latest
                .iter()
                .filter(|((of, removed), _)| of == holder && concerns(removed))
                .all(|(_, removed)| answered_after(*removed, now))
    }
}

impl AgentGrants {
    /// Call it for every clock that is attached, because moments of different
    /// clocks can't be compared.
    pub(super) fn begin_removals(&mut self) {
        let opened = self.moment();
        self.state.get_mut().removals.begin(opened);
    }

    pub(super) fn moment(&self) -> Moment {
        Moment {
            uptime_ms: self.elapsed_now().map(|now| now.as_nanos() / 1_000_000),
            wall_ms: self.now_ms(),
        }
    }
}
