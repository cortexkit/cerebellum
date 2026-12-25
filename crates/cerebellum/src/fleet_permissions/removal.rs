//! Taking shared permissions away again.
//!
//! A removal counts here at once, before anybody has signed it. It's kept until
//! its signed form comes back, and [`super::outbox`] hands it to Connected
//! Devices, which signs it for this computer. A computer may take a permission
//! away; it can never give one.

use cortexkit_fleet_guard::{Cancel, Class, Refusal, Scope};

use super::store::RequestedRemoval;
use super::{random, Keys, Problem, Work};
use crate::agent_grants::shared_rows::SharedRow;
use crate::agent_grants::AgentGrants;

/// The most rows that one removal record can name.
const MAX_CANCELS: usize = 64;

/// "On all computers", as the Permissions page asks for it.
pub(crate) struct EverywhereRequest<'a> {
    pub(crate) revoke_id: &'a str,
    pub(crate) grant_id: &'a str,
    pub(crate) row_key: &'a str,
    pub(crate) requested_at_ms: u64,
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
            .removals_to_sign(&self.state, &self.env)
            .iter()
            .find(|removal| removal.id == id)
            .map(|removal| cortexkit_fleet_records::fingerprint(&removal.record))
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
    /// Remove these rows on this computer. The person's other computers keep
    /// them.
    pub(crate) fn remove_shared_here(
        &self,
        pick: impl Fn(&SharedRow) -> bool,
    ) -> Result<Removed, Problem> {
        let rows: Vec<_> = self
            .shared_rows()
            .into_iter()
            .filter(|row| pick(row))
            .collect();
        if rows.is_empty() {
            return Ok(Removed {
                count: 0,
                stopping: false,
            });
        }
        let ((), stopped) = self.fleet_step(Keys::Without, |work| {
            for some in rows.chunks(MAX_CANCELS) {
                let what = some
                    .iter()
                    .map(|row| cancel(&row.record().grant_id, &row.record().row_key))
                    .collect();
                work.remove(what, Scope::ThisComputer)?;
            }
            Ok(())
        })?;
        self.fleet.work.notify_one();
        Ok(Removed {
            count: rows.len(),
            stopping: !stopped.is_empty(),
        })
    }

    /// Remove one reviewed permission on every computer.
    ///
    /// The person removed the row, not one record. An earlier permission with the
    /// same Fonso and site would bring it back, so those go with it; one that was
    /// given after the request stays. Returns whether the reviewed row was still
    /// here, and the record, if there could be one.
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
        let mut listed = false;
        let mut what = vec![cancel(request.grant_id, request.row_key)];
        for row in self.shared_rows() {
            let record = row.record();
            if record.row_key != request.row_key {
                continue;
            }
            if record.grant_id == request.grant_id {
                listed = true;
            } else if row.terms().granted_at_ms < request.requested_at_ms {
                what.push(cancel(&record.grant_id, request.row_key));
            }
        }
        what.truncate(MAX_CANCELS);
        let now = self.now_ms();
        let keys = book.as_ref().map_or(Keys::Without, Keys::Read);
        let removed = self.fleet_step(keys, |work| {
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
        match removed {
            Ok(((removed, record), _)) => {
                self.fleet.work.notify_one();
                Ok((removed, Some(record)))
            }
            // No other computer has the permission through this one's group, and
            // here nothing from records counts.
            Err(Problem::Refused(Refusal::NoCurrentFleet)) => Ok((false, None)),
            // Ids that no record can have name no permission either. The request
            // would come again for ever if it weren't confirmed.
            Err(Problem::Refused(refusal)) if refusal.class() == Class::Final => Ok((false, None)),
            Err(problem) => Err(problem),
        }
    }
}
