//! What was removed, so that no older answer brings it back.
//!
//! The person can allow the same thing on two cards, in two conversations. An
//! answer is applied by its own conversation's next call, which can be long after
//! another answer saved the permission and the person removed it again. Without a
//! memory of the removal that older answer would bring the permission back,
//! without a new card. The older answer can also be a wider one: the person
//! removes a site, and "all public sites" was answered before that.
//!
//! An answer can also arrive after a restart of this module, so the removals are
//! saved, in a file of their own: `agent-grants.json` can't hold them, because an
//! older version refuses that file if it has a member it doesn't know.
//!
//! If the file can't be read, nobody knows what was removed before this start.
//! Then no answer from before it counts, and the Fonso asks again.

use std::path::{Path, PathBuf};

use cerebellum_core::format_floor::DurableFormat;
use serde::{Deserialize, Serialize};

use super::{
    storage::{
        save_private_atomic, AgentGrantStorage as _, FilesystemAgentGrantStorage,
        GrantWriteDirection,
    },
    AgentGrant, AgentGrantStoreError, AgentGrants, BrowserTarget, GrantHolder, GrantSubject,
};
use crate::browser_standing_grants::domain_covers;
use crate::cingulate_client::answer_time::{
    answered_after, answered_after_across_starts, answered_before, raised, Moment, Raised,
};

pub const REMOVALS_FORMAT: DurableFormat = DurableFormat::new("permission-removals", 1);
pub(crate) const REMOVALS_FILE: &str = "permission-removals.json";

/// How long a removal is kept. Approvals deletes an answer that nobody read 24
/// hours after it was given (`consent-requester-v1`), so an answer from before
/// the removal can't arrive later than that. The rest is room for a computer
/// that was off, and for clocks that differ.
const KEPT_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// The latest removal of one permission.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Removal {
    holder: GrantHolder,
    /// The two browsers have separate permissions. `None` for an app and for the
    /// whole computer.
    browser: Option<BrowserTarget>,
    subject: GrantSubject,
    at: Moment,
    /// Counts up in the order in which this process learned of the removals.
    #[serde(skip)]
    number: u64,
    /// Whether it was made before this module started.
    #[serde(skip)]
    before_start: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u64,
    unknown_until: Option<Moment>,
    /// In the order in which they were made.
    removals: Vec<Removal>,
}

/// The latest removal of each permission for a website, an app or the whole
/// computer. Kept under the same lock as the rows.
#[derive(Default)]
pub(super) struct Removals {
    /// `None` for a store that saves nothing.
    path: Option<PathBuf>,
    /// The file couldn't be read at this start.
    unreadable: bool,
    /// When the grants were opened.
    opened: Option<Moment>,
    /// What was removed up to this moment isn't known in full.
    unknown_until: Option<Moment>,
    list: Vec<Removal>,
    last_number: u64,
    /// The file lacks something that is known here.
    unsaved: bool,
}

/// The list as it was, to undo a removal that failed.
pub(super) struct Before(Vec<Removal>);

impl Removals {
    fn beside_grants(grants: &Path) -> Self {
        let path = grants.with_file_name(REMOVALS_FILE);
        let mut removals = Self::default();
        match load(&path) {
            Ok(saved) => {
                removals.unknown_until = saved.unknown_until;
                removals.list = saved.removals;
                for (number, removal) in (1..).zip(&mut removals.list) {
                    removal.number = number;
                    removal.before_start = true;
                    removals.last_number = number;
                }
            }
            Err(Unreadable::Missing) => {}
            Err(Unreadable::Damaged) => removals.unreadable = true,
        }
        removals.path = Some(path);
        removals
    }

    fn begin(&mut self, opened: Moment) {
        self.opened = Some(opened);
        if self.unreadable {
            self.unknown_until = Some(opened);
        }
        self.forget_old(opened);
        let _ = self.flush();
    }

    /// How many removals are known now. A card that is raised after this reading
    /// is answered after all of them, whatever any clock says.
    pub(super) fn known(&self) -> u64 {
        self.last_number
    }

    /// When the grants were opened.
    pub(super) fn opened(&self) -> Option<Moment> {
        self.opened
    }

    /// The person removed something before `at_ms`, and nobody here can say what it was.
    /// So no answer that is older and that waited for this start counts any more.
    pub(super) fn record_unknown(&mut self, at_ms: u64) {
        if self.unknown_until.is_none_or(|until| until.wall_ms < at_ms) {
            self.unknown_until = Some(Moment {
                uptime_ms: None,
                wall_ms: at_ms,
            });
            self.unsaved = true;
        }
    }

    /// Note these removals and save them. Call it before the rows go: if the
    /// computer stops in between, an answer is asked for once more, and nothing
    /// that was removed comes back. An error of the file is left to
    /// [`Self::flush`], because the permission has to go in any case.
    pub(super) fn record(
        &mut self,
        removed: impl IntoIterator<Item = Removed>,
        at: Moment,
    ) -> Before {
        let before = Before(self.list.clone());
        for (holder, browser, subject) in removed {
            self.list.retain(|earlier| {
                (&earlier.holder, earlier.browser, &earlier.subject) != (&holder, browser, &subject)
            });
            self.last_number += 1;
            self.list.push(Removal {
                holder,
                browser,
                subject,
                at,
                number: self.last_number,
                before_start: false,
            });
            self.unsaved = true;
        }
        if self.unsaved {
            self.forget_old(at);
            let _ = self.flush();
        }
        before
    }

    /// The removal failed and the permission still stands.
    pub(super) fn undo(&mut self, before: Before) {
        self.list = before.0;
        self.unsaved = true;
        let _ = self.flush();
    }

    /// Save what an earlier attempt couldn't.
    pub(super) fn flush(&mut self) -> Result<(), AgentGrantStoreError> {
        if !self.unsaved {
            return Ok(());
        }
        if let Some(path) = &self.path {
            let failed = |error: &dyn std::fmt::Display| AgentGrantStoreError::WriteFailed {
                detail: format!("permission removals: {error}"),
            };
            // This also replaces a file that couldn't be read. Nothing is lost by
            // that: `unknown_until` says from when on this one is complete.
            let bytes = serde_json::to_vec_pretty(&Saved {
                version: REMOVALS_FORMAT.version,
                unknown_until: self.unknown_until,
                removals: self.list.clone(),
            })
            .map_err(|error| failed(&error))?;
            save_private_atomic(path, &bytes).map_err(|error| failed(&error))?;
        }
        self.unsaved = false;
        Ok(())
    }

    /// Drop what is too old for any answer to arrive. The latest one of these
    /// stays as `unknown_until`. So if they only seemed old, because the clock was
    /// ahead for a while, the answers from before them still don't count.
    fn forget_old(&mut self, now: Moment) {
        let old = |removal: &Removal| {
            let passed = |now: u64, at: u64| now.saturating_sub(at) > KEPT_MS;
            passed(now.wall_ms, removal.at.wall_ms)
                // The elapsed clock can't be set, so it has the last word on what
                // was removed since the start.
                && (removal.before_start
                    || now
                        .uptime_ms
                        .zip(removal.at.uptime_ms)
                        .is_some_and(|(now, at)| passed(now, at)))
        };
        if let Some(latest) = self.list.iter().rev().find(|removal| old(removal)) {
            self.unknown_until = Some(latest.at);
            self.list.retain(|removal| !old(removal));
            self.unsaved = true;
        }
    }

    /// Whether the answer being applied at `now` may write this row.
    pub(super) fn permit(&self, row: &AgentGrant, now: Moment) -> bool {
        let mut concerned = self.list.iter().filter(|removal| {
            removal.holder == row.holder
                && removal.browser == row.browser_target
                && overlap(&removal.subject, &row.subject)
        });
        match raised() {
            Raised::AfterRemovals(known) => concerned
                .filter(|removal| removal.number > known)
                .all(|removal| answered_after(removal.at, now)),
            Raised::Unsaid
                if self
                    .opened
                    .is_none_or(|opened| !answered_before(opened, now)) =>
            {
                concerned
                    .filter(|removal| !removal.before_start)
                    .all(|removal| answered_after(removal.at, now))
            }
            Raised::Unsaid | Raised::BeforeStart => {
                self.unknown_until
                    .is_none_or(|until| answered_after_across_starts(until, now))
                    && concerned.all(|removal| answered_after_across_starts(removal.at, now))
            }
        }
    }

    pub(super) fn agents(&self) -> impl Iterator<Item = String> + '_ {
        self.list
            .iter()
            .map(|removal| removal.holder.agent_id().to_owned())
    }

    /// Forget the removals of an agent that no longer exists, which gets nothing
    /// any more. Returns how many there were.
    pub(super) fn remove_agent(&mut self, agent: &str) -> Result<usize, AgentGrantStoreError> {
        let before = self.list.len();
        self.list
            .retain(|removal| removal.holder.agent_id() != agent);
        let removed = before - self.list.len();
        self.unsaved |= removed > 0;
        self.flush()?;
        Ok(removed)
    }
}

/// Whose permission it was, in which browser, and for what.
pub(crate) type Removed = (GrantHolder, Option<BrowserTarget>, GrantSubject);

/// Whether an answer for one of these would give back a part of the other.
pub(crate) fn overlap(one: &GrantSubject, other: &GrantSubject) -> bool {
    use GrantSubject::{AllSites, App, Domain, Origin, WholeComputer};
    match (one, other) {
        // These are subjects, not the terms of a specific grant. A timed
        // whole-computer grant includes every app, and all public sites still
        // includes reading chat sites, so removals must account for both.
        (WholeComputer, App(_)) | (App(_), WholeComputer) => true,
        (AllSites, Origin(_) | Domain(_)) | (Origin(_) | Domain(_), AllSites) => true,
        // Two domains never lie in one another: a permission is only ever for the
        // name that a person registers.
        (Domain(domain), Origin(origin)) | (Origin(origin), Domain(domain)) => {
            domain_covers(domain, origin)
        }
        _ => one == other,
    }
}

enum Unreadable {
    Missing,
    Damaged,
}

fn load(path: &Path) -> Result<Saved, Unreadable> {
    let bytes = crate::permission_files::read(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Unreadable::Missing
        } else {
            Unreadable::Damaged
        }
    })?;
    serde_json::from_slice(&bytes)
        .ok()
        .filter(|saved: &Saved| saved.version == REMOVALS_FORMAT.version)
        .ok_or(Unreadable::Damaged)
}

/// A backup of this computer is back in `journal`, and `earlier` is the folder that was
/// there before. What the person removed since the backup goes from the restored
/// permissions, as far as the earlier list still names it. If that list is lost, they
/// are as they were at the time of the backup.
pub fn take_over_restored(journal: &Path, earlier: &Path) -> std::io::Result<()> {
    let failed = |what: &dyn std::fmt::Debug| std::io::Error::other(format!("{what:?}"));
    let Ok(mut since) = load(&earlier.join(REMOVALS_FILE)) else {
        return Ok(());
    };
    let storage = FilesystemAgentGrantStorage::new(journal.join(super::AGENT_GRANT_STORE_FILE));
    let restored = storage.load().ok().flatten();
    let removed = |row: &AgentGrant| {
        since.removals.iter().any(|removal| {
            (&removal.holder, removal.browser, &removal.subject)
                == (&row.holder, row.browser_target, &row.subject)
                && removal.at.wall_ms >= row.granted_at_ms
        })
    };
    if let Some(mut state) = restored.filter(|state| state.grants.iter().any(removed)) {
        state.grants.retain(|row| !removed(row));
        storage
            .save_with_recovery(&state, GrantWriteDirection::Narrowing)
            .map_err(|_| failed(&"the restored permissions couldn't be saved"))?;
    }
    // An answer from before one of these removals can still arrive.
    let path = journal.join(REMOVALS_FILE);
    if let Ok(restored) = load(&path) {
        since.removals.extend(restored.removals);
        since.removals.sort_by_key(|removal| removal.at.wall_ms);
        since.unknown_until = [since.unknown_until, restored.unknown_until]
            .into_iter()
            .flatten()
            .max_by_key(|until| until.wall_ms);
    }
    let bytes = serde_json::to_vec_pretty(&since)?;
    save_private_atomic(&path, &bytes)
}

impl AgentGrants {
    pub(super) fn open_removals(&mut self, grants: &Path) {
        self.state.get_mut().removals = Removals::beside_grants(grants);
        self.begin_removals();
    }

    /// Call it for every clock that is attached, because moments of different
    /// clocks can't be compared.
    pub(super) fn begin_removals(&mut self) {
        let opened = self.moment();
        self.state.get_mut().removals.begin(opened);
    }

    /// As if the file with the removals couldn't be read at this start.
    #[cfg(test)]
    pub(crate) fn with_unreadable_removals(mut self) -> Self {
        self.state.get_mut().removals.unreadable = true;
        self.begin_removals();
        self
    }

    pub(crate) fn moment(&self) -> Moment {
        Moment {
            uptime_ms: self.elapsed_now().map(|now| now.as_nanos() / 1_000_000),
            wall_ms: self.now_ms(),
        }
    }
}
