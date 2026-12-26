//! What a removal takes away besides the row that it names.
//!
//! The person removes what stands on the Permissions page. The removal then waits in a
//! queue, and this module can't always read that at once. An answer that the person gave
//! before can be written meanwhile, for example one for all public sites. They couldn't
//! see its row when they removed the site, and the removal doesn't name it. So a removal
//! also takes each overlapping row of the same Fonso that was written after it was asked
//! for, from an answer that was given before.
//!
//! A row that was on the page already stays, because the person left it there. So does
//! one from an answer that was given afterwards.
//!
//! The times are kept in memory only: the saved rows have no place for them, and an older
//! version refuses a file with one more. For a row from before this start, the file says
//! when it was last written, and the row was written then at the latest. If two times
//! can't be compared, the row goes, and the Fonso asks again.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::removals::{overlap, Removed};
use super::{AgentGrant, AgentGrantStoreState, AgentGrants, GrantState};
use crate::cingulate_client::answer_time::{current, Applying, Moment};

/// A removal that the person asked for earlier.
#[derive(Default)]
pub(super) struct Requested {
    /// By the wall clock, the only one that the queue knows.
    pub(super) at_ms: u64,
    /// Permissions that it's about and that no row here is, such as one that counts on
    /// several computers.
    pub(super) named: Vec<Removed>,
}

struct Written {
    at: Moment,
    /// `None` for a row that was written as the person gave the answer.
    answer: Option<Applying>,
}

/// When the rows were written that were on the disk at the start or came since.
#[derive(Default)]
pub(super) struct WrittenRows {
    since_start: HashMap<String, Written>,
    /// The rows from before this start were written at this wall time or earlier.
    before_start: Option<u64>,
}

impl WrittenRows {
    /// Note these rows, which were saved at `at`, with the answer that is being applied
    /// now. `state` is every row that there is.
    pub(super) fn note(&mut self, ids: &[String], state: &AgentGrantStoreState, at: Moment) {
        if ids.is_empty() {
            return;
        }
        let kept: HashSet<_> = state.grants.iter().map(|row| row.id.as_str()).collect();
        self.since_start.retain(|id, _| kept.contains(id.as_str()));
        let answer = current();
        let written = ids.iter().filter(|id| kept.contains(id.as_str()));
        self.since_start
            .extend(written.map(|id| (id.clone(), Written { at, answer })));
    }

    /// Whether the removal asked for at `asked_ms` also takes this row away, now that it is
    /// `now`. `opened` is when this module started.
    fn is_older_answer(
        &self,
        row: &AgentGrant,
        asked_ms: u64,
        opened: Option<Moment>,
        now: Moment,
    ) -> bool {
        // The setting gave it, and that still stands.
        if row.setting_issued() {
            return false;
        }
        let moved = opened.and_then(|opened| now.clock_moved_since(opened));
        let Some(moved) = moved.filter(|_| asked_ms <= now.wall_ms) else {
            return true;
        };
        // The clock can have been moved a little before or after the person asked. A time
        // is earlier or later only if it's so in both cases.
        let earlier = |ms: u64| ms.saturating_add(moved) <= asked_ms;
        let later_than = asked_ms.saturating_add(moved);
        let Some(written) = self.since_start.get(&row.id) else {
            let was_there = self.before_start.is_some_and(earlier);
            // An app's row has the time at which it was written, a website's the time of
            // the answer.
            let answered_later = row.browser_target.is_some() && row.granted_at_ms > later_than;
            let written_before = row.browser_target.is_none() && earlier(row.granted_at_ms);
            return !(was_there || answered_later || written_before);
        };
        let answered_later = match written.answer {
            Some(answer) => answer.was_given_after(later_than, written.at),
            None => written.at.wall_ms > later_than,
        };
        now.clock_moved_since(written.at).is_none()
            || !(earlier(written.at.wall_ms) || answered_later)
    }
}

impl GrantState {
    /// The ids of the rows that this removal takes besides the `named` ones.
    pub(super) fn older_answers(
        &self,
        rows: &[AgentGrant],
        named: &[Removed],
        asked_ms: u64,
        now: Moment,
    ) -> HashSet<String> {
        let opened = self.removals.opened();
        let concerned = |row: &&AgentGrant| {
            named.iter().any(|(holder, browser, subject)| {
                *holder == row.holder
                    && *browser == row.browser_target
                    && overlap(subject, &row.subject)
            })
        };
        rows.iter()
            .filter(concerned)
            .filter(|row| self.written.is_older_answer(row, asked_ms, opened, now))
            .map(|row| row.id.clone())
            .collect()
    }
}

impl AgentGrants {
    /// Note when the rows that were just read from this file were written at the latest.
    pub(super) fn note_when_saved(&mut self, file: &Path) {
        let written = std::fs::metadata(file).and_then(|metadata| metadata.modified());
        let since = written
            .ok()
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok());
        self.state.get_mut().written.before_start =
            since.and_then(|since| u64::try_from(since.as_millis()).ok());
    }
}
