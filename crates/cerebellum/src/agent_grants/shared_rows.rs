//! The rows that signed records put in force on this computer.
//!
//! A person can give a lasting website permission once for all of their
//! computers. It then travels as a signed record, and `fleet_permissions`
//! decides whether it counts here. This file holds what comes out of that, in a
//! type of its own: `agent-grants.json` is written from a list of [`AgentGrant`],
//! and nothing turns a [`SharedRow`] into an entry of that list. An older version
//! of this program reads that file, and it would keep such a permission after the
//! person has removed it everywhere.

use super::removals::{overlap, Removed};
use super::{
    AgentGrant, AgentGrantStoreError, AgentGrants, BrowserTarget, GrantHolder, GrantSubject,
};
use crate::authorization::{HazardClass, Severity};
use crate::fleet_permissions::SignedRow;

/// How the id of every such row starts. No row of this computer has it: those
/// ids start with `grt_`.
pub(crate) const ID_PREFIX: &str = "fleet:";

/// The id of the row at this place in a record. The place never changes.
pub(crate) fn row_id(record_id: &str, index: usize) -> String {
    format!("{ID_PREFIX}{record_id}:{index}")
}

/// Where a row comes from, as the Permissions page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordOf {
    pub(crate) grant_id: String,
    pub(crate) record_digest: String,
    pub(crate) row_key: String,
    /// Every computer that the person allowed it on.
    pub(crate) computers: Vec<String>,
}

/// What one row of a record allows.
pub(crate) struct SharedTerms {
    /// Its place in the record, which never changes.
    pub(crate) index: usize,
    pub(crate) agent_id: String,
    pub(crate) subject: GrantSubject,
    pub(crate) severity: Severity,
    pub(crate) hazards: &'static [HazardClass],
    pub(crate) granted_at_ms: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SharedRow {
    row: AgentGrant,
    record: RecordOf,
    paused: bool,
}

impl SharedRow {
    /// The row with exactly the terms that the person's answer on this computer
    /// would have written. `None` when the store wouldn't accept such an answer.
    pub(crate) fn new(
        machine_uuid: &str,
        terms: SharedTerms,
        record: RecordOf,
        paused: bool,
    ) -> Option<Self> {
        let row = AgentGrant {
            id: row_id(&record.grant_id, terms.index),
            holder: GrantHolder::Head {
                agent_id: terms.agent_id,
            },
            subject: terms.subject,
            browser_target: Some(BrowserTarget::AgentProfile),
            machine_uuid: machine_uuid.to_owned(),
            granted_at_ms: terms.granted_at_ms,
            expires_at_ms: None,
            card_ref: None,
            max_level: terms.severity.tier,
            hazards: terms.hazards.to_vec(),
            team_id: None,
            designated_requirement: None,
        };
        // A local row keeps only the tier and the hazards, and reads the rest of
        // its severity from the hazards. The two must say the same.
        (row.check().is_ok() && row.browser_severity() == terms.severity).then_some(Self {
            row,
            record,
            paused,
        })
    }

    pub(crate) fn id(&self) -> &str {
        &self.row.id
    }

    pub(crate) fn agent_id(&self) -> &str {
        self.row.holder.agent_id()
    }

    pub(crate) fn record(&self) -> &RecordOf {
        &self.record
    }

    /// What it allows, whether or not it counts now. Only for showing it, and
    /// for finding it again when it is to be removed.
    pub(crate) fn terms(&self) -> &AgentGrant {
        &self.row
    }

    /// Whether it waits until every removal was delivered.
    pub(crate) fn is_paused(&self) -> bool {
        self.paused
    }

    /// The row if it counts now. While it is paused, a removal may be missing
    /// here, so it allows nothing and the Fonso asks.
    pub(super) fn counting(&self) -> Option<&AgentGrant> {
        (!self.paused).then_some(&self.row)
    }
}

impl AgentGrants {
    /// Recovery was announced but could not yet be saved. Stop current uses
    /// without losing the rows needed for display and revocation.
    pub(crate) fn pause_shared_rows(&self) {
        let mut rows = self.shared_rows();
        for row in &mut rows {
            row.paused = true;
        }
        self.publish_shared(Some(rows), &[]);
    }

    /// Every row of a signed record whose Fonso still exists, also a paused one.
    pub(crate) fn shared_rows(&self) -> Vec<SharedRow> {
        let mut rows = self.state.lock().shared().to_vec();
        rows.retain(|row| !self.has_ended(row.agent_id()));
        rows
    }

    /// How many of them the Fonso has, whether or not it still exists.
    pub(crate) fn shared_count(&self, agent: &str) -> usize {
        let state = self.state.lock();
        let of_agent = |row: &&SharedRow| row.agent_id() == agent;
        state.shared().iter().filter(of_agent).count()
    }

    /// Every row of this computer that counts in the place of a signed permission, also
    /// one whose time is over.
    pub(crate) fn stand_ins(&self) -> Vec<(AgentGrant, SignedRow)> {
        self.state.lock().websites.stand_ins()
    }

    /// Remember that these permissions were removed, also one that doesn't count now, and save
    /// that. Call it before they go. After an error nothing is remembered.
    pub(crate) fn note_removed(
        &self,
        mut removed: Vec<Removed>,
    ) -> Result<(), AgentGrantStoreError> {
        let mut seen = std::collections::HashSet::new();
        removed.retain(|entry| !self.has_ended(entry.0.agent_id()) && seen.insert(entry.clone()));
        if removed.is_empty() {
            return Ok(());
        }
        let at = self.moment();
        let removals = &mut self.state.lock().removals;
        let before = removals.record(removed, at);
        removals.flush().inspect_err(|_| removals.undo(before))
    }

    /// Which permissions go when these rows and stand-ins are put in force: an answer
    /// that is older than this doesn't bring them back. That the computer left its group
    /// counts as well. A row whose place another one takes wasn't taken away, and the
    /// answer that brought the other one is older than this moment and has to count.
    ///
    /// Only rows that counted. A row that didn't is noted by whoever knows why it goes, see
    /// [`Self::note_removed`].
    pub(crate) fn shared_taken_away(
        &self,
        rows: Option<&[SharedRow]>,
        stand_ins: &[String],
    ) -> Vec<Removed> {
        let state = self.state.lock();
        let ended = state.websites.stand_ins().into_iter().map(|(row, _)| row);
        let mut taken: Vec<AgentGrant> = ended.filter(|row| stand_ins.contains(&row.id)).collect();
        let is_in = |rows: &[SharedRow], id: &str| rows.iter().any(|row| row.id() == id);
        if let Some(rows) = rows {
            let old = state.shared().iter().filter_map(SharedRow::counting);
            taken.extend(old.filter(|old| !is_in(rows, &old.id)).cloned());
        }
        let rows = rows.unwrap_or_default();
        taken.retain(|gone| {
            let mut new = rows.iter().filter(|row| !is_in(state.shared(), row.id()));
            !self.has_ended(gone.holder.agent_id())
                && !new.any(|new| {
                    new.terms().holder == gone.holder
                        && overlap(&new.terms().subject, &gone.subject)
                })
        });
        let subject = |row: AgentGrant| (row.holder, row.browser_target, row.subject);
        taken.into_iter().map(subject).collect()
    }

    /// Put these rows in force in place of the ones before (`None` leaves them as they
    /// are), end the stand-ins with these ids, and wake every action whose row is gone.
    /// Returns the ids that are gone but were in use.
    ///
    /// Call it only after the records behind them were saved.
    pub(crate) fn publish_shared(
        &self,
        rows: Option<Vec<SharedRow>>,
        stand_ins: &[String],
    ) -> Vec<String> {
        // The same order as a person's removal: first the registry of running
        // uses, so that none is registered under a row that is going.
        let active = super::lock(&self.active);
        let mut state = self.state.write();
        let mut gone = state.end_stand_ins(stand_ins);
        let mut changed = !gone.is_empty();
        if let Some(rows) = rows {
            let old = state.shared().iter();
            let counted = old.filter(|old| old.counting().is_some()).filter(|old| {
                !rows
                    .iter()
                    .any(|row| row.id() == old.id() && row.counting().is_some())
            });
            gone.extend(counted.map(|old| old.id().to_owned()));
            changed |= state.install_shared(rows);
        }
        if !changed {
            return Vec::new();
        }
        drop(state);
        self.changed
            .send_modify(|version| *version = version.wrapping_add(1));
        gone.into_iter()
            .filter(|id| {
                active
                    .iter()
                    .filter_map(std::sync::Weak::upgrade)
                    .any(|call| call.uses_row(id))
            })
            .collect()
    }
}
