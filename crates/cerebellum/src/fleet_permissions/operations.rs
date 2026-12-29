//! Operations on the signed permission, removal and denial records.

use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cortexkit_fleet_guard::{Class, PageLimit, Tap};
use serde_json::Value;
use tokio::time::Instant;

use super::{Problem, Records};
use crate::agent_grants::shared_rows::{RecordOf, ID_PREFIX};
use crate::agent_grants::AgentGrants;
pub(crate) const DELIVER: &str = "fleet.record_deliver";
pub(crate) const HELD: &str = "fleet.records_held";
pub(crate) const CAUGHT_UP: &str = "fleet.records_caught_up";

/// What the manifest declares so that Connected Devices finds this module.
pub(crate) const ROLE: &str = "fleet-guard/v1";
const PERMISSION: &str = "fleet-grant/v1";
const REMOVAL: &str = "fleet-revoke/v1";
const DENY: &str = "fleet-deny/v1";
pub(crate) const KINDS: [&str; 4] = [PERMISSION, REMOVAL, DENY, "fleet-deny-lift/v1"];
/// Also declared: this module tells a permission that a mere tap gave from one that the
/// person confirmed. Only then does the key book name the keys that sign after a tap.
pub(crate) const TAP: &str = "fleet-guard-tap/v1";

/// One page stays far below the largest frame, also as base64url.
const PAGE: PageLimit = PageLimit {
    containers: 64,
    bytes: 4 * 1024 * 1024,
};

/// Whether this record is a permission, by its own word. Nobody has checked it yet.
pub(super) fn is_permission(record: &Value) -> bool {
    record["kind"] == PERMISSION
}

/// Whether this is a record of one of these kinds, by its own word. Nobody has checked
/// it yet.
fn is_one_of(kinds: &[&str], container: &[u8]) -> bool {
    let container = serde_json::from_slice::<Value>(container).unwrap_or_default();
    let kind = container["record"]["kind"].as_str();
    kind.is_some_and(|kind| kinds.contains(&kind))
}

/// How long the answer about a tap may lie before the step that uses it begins. The step
/// waits for other work with the permissions, and the person can change the setting
/// meanwhile. An older answer counts as none, and the next delivery asks again.
const TAP_ANSWER_LASTS: Duration = Duration::from_secs(2);

/// How many records are kept that couldn't be saved. Connected Devices delivers each
/// one again anyway.
const MAX_UNSAVED: usize = 64;

impl Records {
    /// Whether a `fleet.records_caught_up` with this `request` answers the last question for
    /// everything that Connected Devices took over.
    fn is_answered_by(&self, request: Option<&str>) -> bool {
        // The book forgets its question when the group changes and when the watch ends.
        self.asked.is_some() && request == self.asked.as_deref() && self.book.answered(request)
    }

    /// See [`Records::asked_for_all`].
    fn delivery_came(&mut self) {
        if self.asked_for_all.is_some() {
            self.asked_for_all = Some(Instant::now());
        }
    }

    /// Remember a removal or a "Don't allow" that couldn't be saved, so that the outbox tries
    /// it again and health says so, or forget it once it was saved or refused.
    fn note_unsaved(&mut self, container: &[u8], failed: bool) {
        let known = self.unsaved.iter().position(|unsaved| unsaved == container);
        match known {
            Some(known) if !failed => {
                self.unsaved.remove(known);
            }
            None if failed
                && self.unsaved.len() < MAX_UNSAVED
                && is_one_of(&[REMOVAL, DENY], container) =>
            {
                self.unsaved.push(container.to_vec());
            }
            _ => {}
        }
    }
}

/// What a container brought that was taken in.
pub(super) enum Taken {
    /// A permission that counts or still can.
    CanCount,
    /// A permission that a removal has taken away.
    Removed,
    /// Something else: a permission that can never count here, or no permission.
    Never,
}

#[derive(Debug)]
pub(crate) struct HeldRecords {
    pub(crate) containers: Vec<Vec<u8>>,
    pub(crate) next_cursor: Option<String>,
}

impl AgentGrants {
    /// The signed record behind the listed row with this id, byte for byte as it
    /// came, also long after its delivery time. `None` for a row that has none, and
    /// an error while it isn't known which ones there are.
    pub(crate) async fn shared_record(&self, row_id: &str) -> Result<Option<Vec<u8>>, Problem> {
        if row_id.starts_with(ID_PREFIX) {
            if let Some(problem) = self.fleet.unknown() {
                return Err(problem);
            }
        }
        let Some((id, digest)) = self.record_behind(row_id).await else {
            return Ok(None);
        };
        let step = self.fleet_step(|work| Ok(work.guard.record(&work.state, &id, &work.env)));
        // A record that nobody has checked is only somebody's claim. It has no
        // row, and it isn't handed out as one that the person signed either.
        Ok(step
            .await?
            .reply
            .filter(|record| record.proven && record.digest == digest)
            .map(|record| record.container))
    }

    /// The id and the digest of the record that this row belongs to.
    async fn record_behind(&self, row_id: &str) -> Option<(String, String)> {
        let of = |record: &RecordOf| (record.grant_id.clone(), record.record_digest.clone());
        let websites = self.shared_rows();
        let waiting = self.waiting_rows();
        let mut rows = websites.iter().chain(&waiting);
        if let Some(row) = rows.find(|row| row.id() == row_id) {
            return Some(of(row.record()));
        }
        let mail = self.fleet.mail().listed().await;
        let allow = mail.allows.iter().find(|allow| allow.id == row_id);
        allow.map(|allow| of(&allow.record)).or_else(|| {
            let deny = mail.denies.iter().find(|deny| deny.id == row_id)?;
            Some((deny.deny_id.clone(), deny.record_digest.clone()))
        })
    }

    pub(crate) async fn deliver_shared(&self, container: &str) -> Result<(), Problem> {
        let Ok(container) = URL_SAFE_NO_PAD.decode(container) else {
            // The same text can never be read, so it needn't come again.
            return Ok(());
        };
        self.fleet.records().delivery_came();
        match self.take_in_shared(&container, true).await {
            Ok(_) => Ok(()),
            Err(Problem::Refused(refusal)) if refusal.class() == Class::Final => Ok(()),
            // Also when the record overtook the message about a new group: Connected
            // Devices delivers it again.
            Err(problem) => Err(problem),
        }
    }

    /// Check one signed container, save it, put it in force and have it answered.
    /// `delivered` is false for one that didn't come from Connected Devices.
    pub(super) async fn take_in_shared(
        &self,
        container: &[u8],
        delivered: bool,
    ) -> Result<Taken, Problem> {
        // A removal or a "Don't allow" counts whatever that setting says, so it must not
        // wait for Approvals.
        let asked = if is_one_of(&[PERMISSION], container) {
            let tap = self.fleet.ask_whether_a_tap_is_enough().await;
            Some((tap, Instant::now()))
        } else {
            None
        };
        let taken_in = self.take_in(container, asked, delivered).await;
        if matches!(taken_in, Ok(_) | Err(Problem::NotSaved)) {
            self.fleet.work.notify_one();
        }
        taken_in
    }

    /// One record in a step of its own. `asked` is what Approvals said about a tap, and
    /// when, for a permission. `delivered` is false for one that couldn't be saved and that
    /// this computer tries again by itself, and for one that came with an answer.
    pub(super) async fn take_in(
        &self,
        container: &[u8],
        asked: Option<(Tap, Instant)>,
        delivered: bool,
    ) -> Result<Taken, Problem> {
        let read = serde_json::from_slice::<Value>(container).unwrap_or_default();
        let id = read["record"]["id"].as_str().unwrap_or_default();
        // The email rules first, then the records, as for every step.
        let mut mail = self.fleet.mail().lock().await;
        crate::blocking_permits::block_in_place_if_supported(|| {
            let mut records = self.fleet.records();
            let asked = asked.map(|(tap, at)| match at.elapsed() {
                since if since > TAP_ANSWER_LASTS => Tap::Unknown,
                _ => tap,
            });
            let step = self.fleet_step_locked(&mut mail, &mut records, asked, |work| {
                let step = work
                    .guard
                    .record_deliver(&work.state, container, &work.env)?;
                work.take(step);
                Ok(if work.can_count(id) {
                    Taken::CanCount
                } else if work.is_removed(id) {
                    Taken::Removed
                } else {
                    Taken::Never
                })
            });
            if delivered {
                // Once more, because the step can take a minute.
                records.delivery_came();
            }
            records.note_unsaved(container, matches!(step, Err(Problem::NotSaved)));
            self.fleet.show_health(&records);
            step.map(|step| step.reply)
        })
    }

    pub(crate) async fn held_shared(&self, cursor: Option<&str>) -> Result<HeldRecords, Problem> {
        let step = self.fleet_step(|work| {
            work.in_a_group()?;
            work.guard
                .records_held(&work.state, cursor, PAGE, &work.env)
        });
        let page = step.await?.reply;
        Ok(HeldRecords {
            containers: page.containers,
            next_cursor: page.next_cursor,
        })
    }

    /// Connected Devices says that it has delivered everything.
    ///
    /// It can't know of a restore before it was asked: by its own books this computer
    /// has all that it ever delivered. So the call ends the pause only after this
    /// start's own question for everything was taken over. If Connected Devices gives
    /// the name of a question back, only the call with that name counts, because one
    /// without it was on its way before the question or answers nobody's. It also
    /// needs the keys, because a removal that waits for its check would otherwise not
    /// count yet when the permissions do. While the pause lasts, the outbox goes on
    /// asking, so a call that came too early comes again.
    pub(crate) async fn shared_caught_up(
        &self,
        through: u64,
        fleet_id: Option<&str>,
        request: Option<&str>,
    ) -> Result<(), Problem> {
        // The email rules first, then the records, as for every step. The computer can
        // leave its group while this waits for them, so what was asked is looked at
        // only afterwards.
        let mut mail = self.fleet.mail().lock().await;
        crate::blocking_permits::block_in_place_if_supported(|| {
            let mut records = self.fleet.records();
            let answers = records.is_answered_by(request);
            self.fleet_step_locked(&mut mail, &mut records, None, |work| {
                work.in_a_group()?;
                if !answers || work.env.keys.is_none() {
                    return Ok(());
                }
                // What was delivered while nobody could read the keys is checked now, in
                // the same step in which the permissions begin to count again.
                work.recheck();
                let step =
                    work.guard
                        .records_caught_up(&work.state, through, fleet_id, &work.env)?;
                work.take(step);
                Ok(())
            })
        })?;
        drop(mail);
        self.fleet.work.notify_one();
        Ok(())
    }
}
