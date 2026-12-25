//! Taking shared permissions away again.
//!
//! A removal counts here at once, before anybody has signed it. It's kept until
//! its signed form comes back, and [`super::outbox`] hands it to Connected
//! Devices, which signs it for this computer. A computer may take a permission
//! away; it can never give one.

use cortexkit_fleet_guard::cortexkit_fleet_records::fingerprint;
use cortexkit_fleet_guard::{Cancel, Class, OwnKind, Refusal, Scope};

use super::store::RequestedRemoval;
use super::{random, rules, Keys, Problem, Work};
use crate::agent_grants::shared_rows::{RecordOf, SharedRow};
use crate::agent_grants::AgentGrants;
use crate::email_rules::shared::is_about_mail;
use crate::mail_handoffs::Settlement;

/// The most rows that one removal record can name.
const MAX_CANCELS: usize = 64;

/// The most bytes that the named rows of one removal record may have together. The
/// whole record may have 16 KiB, and the rest of it needs less than 1 KiB.
const MAX_CANCEL_BYTES: usize = 15 * 1024;

/// "On all computers", as the Permissions page asks for it.
pub(crate) struct EverywhereRequest<'a> {
    pub(crate) revoke_id: &'a str,
    pub(crate) grant_id: &'a str,
    pub(crate) row_key: &'a str,
}

/// The record that takes the permission away on the other computers.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct RemovalRecord {
    pub(crate) id: String,
    pub(crate) digest: String,
}

fn cancel(grant_id: &str, row_key: &str) -> Cancel {
    Cancel::Grant {
        grant_id: grant_id.to_owned(),
        row_key: Some(row_key.to_owned()),
        action_id: None,
    }
}

/// As few removals as these rows fit into. A row's key can be so long that far
/// fewer than [`MAX_CANCELS`] of them fit into one record.
fn in_records(cancels: impl Iterator<Item = Cancel>) -> Vec<Vec<Cancel>> {
    let mut records: Vec<Vec<Cancel>> = Vec::new();
    let mut bytes = 0;
    for cancel in cancels {
        let length = serde_json::to_vec(&cancel).map_or(MAX_CANCEL_BYTES, |json| json.len()) + 1;
        bytes += length;
        match records.last_mut() {
            Some(last) if last.len() < MAX_CANCELS && bytes <= MAX_CANCEL_BYTES => {
                last.push(cancel);
            }
            _ => {
                bytes = length;
                records.push(vec![cancel]);
            }
        }
    }
    records
}

/// A refusal of a removal means that the permission still counts.
fn not_removed(problem: Problem) -> Problem {
    match problem {
        Problem::Refused(refusal) => Problem::NotRemoved(refusal),
        problem => problem,
    }
}

impl Work<'_> {
    fn remove(&mut self, what: Vec<Cancel>, scope: Scope) -> Result<RemovalRecord, Refusal> {
        let step = self.guard.remove(
            &self.state,
            what,
            scope,
            &self.env,
            &mut random(self.random_failed),
        )?;
        let id = self.take(step);
        let digest = self
            .guard
            .records_to_sign(&self.state, &self.env)
            .iter()
            .find(|own| own.kind == OwnKind::Removal && own.id == id)
            .map(|own| fingerprint(&own.record))
            .ok_or(Refusal::RemovalInvalid)?;
        Ok(RemovalRecord { id, digest })
    }
}

/// What a removal on this computer did.
pub(crate) struct Removed {
    pub(crate) count: usize,
    /// Whether an action was running under one of them. It ends now.
    pub(crate) stopping: bool,
}

impl AgentGrants {
    /// Remove these website rows on this computer. The person's other computers
    /// keep them.
    ///
    /// An error while it isn't known which ones there are. "None" would be taken
    /// for a removal, and the permission would count again later.
    pub(crate) async fn remove_shared_here(
        &self,
        pick: impl Fn(&SharedRow) -> bool,
    ) -> Result<Removed, Problem> {
        if let Some(problem) = self.fleet.unknown() {
            return Err(problem);
        }
        let rows = self.shared_rows().into_iter();
        let records = rows.filter(|row| pick(row)).map(|row| row.record().clone());
        self.remove_records_here(records.collect()).await
    }

    /// Remove the permission to send emails that has this id on this computer. The
    /// removal counts at once, but it's reported only when no email that relied on
    /// the permission is still being handed to Mail.
    ///
    /// `LiftRequired` for the id of a "Don't allow", and an error while it isn't
    /// known which permissions there are.
    pub(crate) async fn remove_shared_mail_here(&self, id: &str) -> Result<Removed, Problem> {
        if let Some(problem) = self.fleet.unknown() {
            return Err(problem);
        }
        let mail = self.fleet.mail();
        if mail.listed().await.denies.iter().any(|deny| deny.id == id) {
            return Err(Problem::LiftRequired);
        }
        let allows = mail.allows().await.into_iter();
        let records = allows
            .filter(|allow| allow.id == id)
            .map(|allow| allow.record);
        let removed = self.remove_records_here(records.collect()).await?;
        if mail.sends_under(id).wait().await == Settlement::Unsettled {
            return Err(Problem::SendOutstanding);
        }
        Ok(removed)
    }

    async fn remove_records_here(&self, records: Vec<RecordOf>) -> Result<Removed, Problem> {
        if records.is_empty() {
            return Ok(Removed {
                count: 0,
                stopping: false,
            });
        }
        let step = self.fleet_step(Keys::Without, |work| {
            let rows = records.iter();
            for what in in_records(rows.map(|record| cancel(&record.grant_id, &record.row_key))) {
                work.remove(what, Scope::ThisComputer)?;
            }
            Ok(())
        });
        let done = step.await.map_err(not_removed)?;
        self.fleet.work.notify_one();
        Ok(Removed {
            count: records.len(),
            stopping: !done.stopped.is_empty(),
        })
    }

    /// Remove one reviewed permission on every computer.
    ///
    /// The person removed the row, not one record. Another permission with the
    /// same Fonso and site would keep it, also one that only the other computers
    /// know or that still waits here for its check. So the removal names two
    /// things: the reviewed record by its id, which counts whatever the clocks say,
    /// and the row itself, for every record that was given before the removal. A
    /// permission given between the person's request and now goes, too. That is the
    /// safe side.
    ///
    /// Returns whether the reviewed row was still here, and the record, if there
    /// could be one.
    ///
    /// `SendOutstanding` when the removal is saved but can't be confirmed yet. The
    /// same request then has to come again, and it gets the same record.
    pub(crate) async fn remove_shared_everywhere(
        &self,
        request: EverywhereRequest<'_>,
    ) -> Result<(bool, Option<RemovalRecord>), Problem> {
        // The request can come before this computer has seen any record.
        let book = if self.fleet.computer_unknown() {
            self.fleet.read_book().await
        } else {
            None
        };
        let mail = self.fleet.mail();
        let denies = mail.listed().await.denies;
        if denies.iter().any(|deny| deny.deny_id == request.grant_id) {
            return Err(Problem::LiftRequired);
        }
        let mut what = vec![cancel(request.grant_id, request.row_key)];
        what.extend(
            rules::subject_of(request.row_key).map(|subject| Cancel::Subject {
                subject,
                row_key: Some(request.row_key.to_owned()),
                action_id: None,
            }),
        );
        let websites = self.shared_rows();
        let allows = mail.allows().await;
        let listed = websites
            .iter()
            .map(SharedRow::record)
            .chain(allows.iter().map(|row| &row.record))
            .any(|record| record.grant_id == request.grant_id && record.row_key == request.row_key);
        let now = self.now_ms();
        let keys = book.as_ref().map_or(Keys::Without, Keys::Read);
        let step = self.fleet_step(keys, |work| {
            if let Some(done) = work
                .earlier_requests
                .iter()
                .find(|done| done.revoke_id == request.revoke_id)
            {
                return Ok((
                    done.removed,
                    RemovalRecord {
                        id: done.record_id.clone(),
                        digest: done.record_digest.clone(),
                    },
                ));
            }
            let record = work.remove(what, Scope::Fleet)?;
            work.requested.push(RequestedRemoval {
                revoke_id: request.revoke_id.to_owned(),
                record_id: record.id.clone(),
                record_digest: record.digest.clone(),
                removed: listed,
                at_ms: now,
            });
            Ok((listed, record))
        });
        match step.await {
            Ok(done) => {
                self.fleet.work.notify_one();
                if is_about_mail(request.row_key) && !self.withdrawn_sends_ended().await {
                    return Err(Problem::SendOutstanding);
                }
                let (removed, record) = done.reply;
                Ok((removed, Some(record)))
            }
            // No other computer has the permission through this one's group, and
            // here nothing from records counts.
            Err(Problem::Refused(Refusal::NoCurrentFleet)) => Ok((false, None)),
            // Ids that no record can have name no permission either. The request
            // would come again for ever if it weren't confirmed.
            Err(Problem::Refused(refusal)) if refusal.class() == Class::Final => Ok((false, None)),
            Err(problem) => Err(not_removed(problem)),
        }
    }
}
