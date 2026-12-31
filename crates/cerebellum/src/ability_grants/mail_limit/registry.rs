//! Publish registry evidence under the grant lock, separately from route and
//! filesystem work. A pair is tied to the exact inventory that witnessed it.

use std::{io, num::NonZeroU64, sync::Arc};

use tokio::{
    sync::{watch, Notify},
    time::Instant,
};

use super::{
    disk::{Lift, Rebuild},
    AbilityGrants, Applied, FreshAnswers, GuardRefusal, Limits, Permit, StoreError,
};
use crate::{
    ability_catalog::route::AckHandoff,
    mail_restrictions::wire::{Access, Inventory, Residence},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WatchStamp {
    pub(crate) open: bool,
    pub(crate) observation: u64,
    pub(crate) connection: u64,
    pub(crate) hard_end: u64,
    pub(crate) ended: bool,
}

pub(crate) struct CheckedAccess {
    answer: Access,
    barrier: u64,
    conflict: bool,
    restriction_mark: u64,
}

impl CheckedAccess {
    pub(crate) fn position(&self) -> u64 {
        self.answer.position
    }

    pub(crate) fn residence_conflict(&self) -> bool {
        self.conflict
    }
}

pub(crate) struct Evidence<'a> {
    pub(crate) stamp: WatchStamp,
    pub(crate) inventory: &'a Arc<Inventory>,
    pub(crate) access: &'a CheckedAccess,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ConfirmationWork {
    watch: WatchStamp,
    row: Option<(NonZeroU64, bool)>,
    highest: u64,
    decision_generation: u64,
    writable: bool,
    drained: bool,
    records_open: bool,
    publication: super::disk::Proof,
}

impl ConfirmationWork {
    pub(crate) fn same_registry_evidence(&self, prior: &Self) -> bool {
        self.watch == prior.watch && self.row == prior.row && self.highest == prior.highest
    }
}

pub(crate) enum AckCheck {
    Retry,
    Wait,
    Done(ConfirmationWork),
    Write,
    Send(NonZeroU64),
}

pub(crate) struct SentAck {
    decision: Applied,
    connection: u64,
}

impl Limits {
    fn advance_observations(&mut self) {
        self.observations = self
            .observations
            .checked_add(1)
            .expect("Mail observation epoch exhausted");
        self.lifts.clear();
    }

    fn update_watch(&mut self, stamp: WatchStamp) {
        if self.seen_watch != stamp {
            self.inventory = None;
            self.advance_observations();
            for owner in self.owners.values_mut() {
                if self.seen_watch.hard_end != stamp.hard_end {
                    owner.retire();
                } else {
                    owner.signal();
                }
            }
            self.seen_watch = stamp;
        }
    }

    pub(super) fn watch_current(&self) -> bool {
        self.watch
            .as_ref()
            .is_none_or(|watch| *watch.borrow() == self.seen_watch && self.seen_watch.open)
    }

    fn observe_false(&mut self, owner: &str, revision: u64) {
        let state = self.owners.entry(owner.into()).or_default();
        if revision > state.highest {
            state.highest = revision;
            state.restriction_changed();
            if let Some(work) = &self.registry_work {
                work.notify_one();
            }
        }
    }

    fn publish_access(
        &mut self,
        owner: &str,
        answer: Access,
        began: u64,
        arrived: u64,
    ) -> CheckedAccess {
        if let Some(revision) =
            std::num::NonZeroU64::new(answer.restriction_revision).filter(|_| answer.restricted)
        {
            self.observe_limit(owner, revision);
        } else {
            self.observe_false(owner, answer.restriction_revision);
        }
        let state = self.owners.entry(owner.into()).or_default();
        let stable = matches!(answer.residence, Residence::Here | Residence::Elsewhere)
            .then_some(answer.residence);
        let revision_conflict = answer.residence_revision < state.residence_revision
            || (answer.residence_revision == state.residence_revision
                && stable.is_some()
                && state.residence.is_some()
                && state.residence != stable);
        let conflict = revision_conflict || began < state.residence_barrier;
        if conflict
            || answer.residence != Residence::Here
            || answer.residence_revision != state.residence_revision
        {
            state.retire();
        }
        if conflict || answer.residence != Residence::Here {
            state.residence_barrier = state.residence_barrier.max(arrived);
        }
        if !revision_conflict {
            if answer.residence_revision > state.residence_revision {
                state.residence_revision = answer.residence_revision;
                state.residence = stable;
            } else if stable.is_some() {
                state.residence = stable;
            }
            state.elsewhere = answer.residence == Residence::Elsewhere;
        } else if answer.residence == Residence::Elsewhere {
            state.elsewhere = true;
        }
        CheckedAccess {
            answer,
            barrier: state.residence_barrier,
            conflict,
            restriction_mark: state.restriction_mark,
        }
    }

    fn paired(&self, owner: &str, evidence: &Evidence<'_>) -> Option<Option<Applied>> {
        let watch = self.watch.as_ref()?.borrow();
        self.pair_at(owner, evidence, *watch)
    }

    fn pair_at(
        &self,
        owner: &str,
        evidence: &Evidence<'_>,
        stamp: WatchStamp,
    ) -> Option<Option<Applied>> {
        let checked = evidence.access;
        let access = &checked.answer;
        let state = self.owners.get(owner)?;
        if !stamp.open
            || stamp != self.seen_watch
            || evidence.stamp != stamp
            || self
                .inventory
                .as_ref()
                .is_none_or(|inventory| !Arc::ptr_eq(inventory, evidence.inventory))
            || evidence.inventory.position != access.position
            || access.restriction_revision != state.highest
            || (!access.restricted
                && (checked.conflict
                    || checked.barrier != state.residence_barrier
                    || checked.restriction_mark != state.restriction_mark
                    || access.residence_revision != state.residence_revision))
        {
            return None;
        }
        match evidence.inventory.row(owner) {
            Some(row)
                if row.restricted == access.restricted
                    && row.restriction_revision.get() == access.restriction_revision =>
            {
                Some(Some(Applied {
                    revision: row.restriction_revision,
                    restricted: row.restricted,
                }))
            }
            None if state.applied.is_none()
                && access.restriction_revision == 0
                && !access.restricted =>
            {
                Some(None)
            }
            _ => None,
        }
    }

    fn confirmation_work(&self, owner: &str, facts: &super::Owner) -> ConfirmationWork {
        ConfirmationWork {
            watch: self.seen_watch,
            // A position-only reread must not turn a failed confirmation into
            // an immediate retry or wake owners whose evidence did not change.
            row: self
                .inventory
                .as_ref()
                .and_then(|inventory| inventory.row(owner))
                .map(|row| (row.restriction_revision, row.restricted)),
            highest: facts.highest,
            decision_generation: facts.decision_generation,
            writable: facts.applied.is_some_and(|row| {
                self.disk.durable(owner, row)
                    || facts.confirmed == Some((self.seen_watch.connection, row))
            }),
            drained: facts.earlier.iter().all(|drain| drain.clear())
                && (facts
                    .applied
                    .is_some_and(|row| !row.restricted && facts.highest == row.revision.get())
                    || facts.generation.clear()),
            records_open: self.records == super::RecordOpen::Open,
            publication: self.disk.row_proof(owner),
        }
    }
}

impl AbilityGrants {
    pub(crate) fn install_mail_reader(
        &self,
        reader: impl FreshAnswers + 'static,
        watch: watch::Receiver<WatchStamp>,
        machine_id: Option<&str>,
        work: Arc<Notify>,
        write: Arc<Notify>,
    ) -> Result<bool, StoreError> {
        let mut state = self.lock()?;
        if self.mail_answers.set(Box::new(reader)).is_err() {
            return Ok(false);
        }
        state.mail.watch = Some(watch);
        state.mail.registry_work = Some(work);
        state.mail.registry_write = Some(write);
        state.mail.service_identified =
            machine_id.is_some_and(|id| subc_protocol::MachineId::parse(id).is_ok());
        Ok(true)
    }

    pub(crate) fn update_mail_watch(&self) -> Result<(), StoreError> {
        let mut state = self.lock()?;
        if let Some(stamp) = state.mail.watch.as_ref().map(|watch| *watch.borrow()) {
            state.mail.update_watch(stamp);
        }
        Ok(())
    }

    pub(crate) fn publish_mail_inventory(
        &self,
        stamp: WatchStamp,
        inventory: Option<Arc<Inventory>>,
    ) -> bool {
        let Ok(mut state) = self.lock() else {
            return false;
        };
        let mail = &mut state.mail;
        let Some(watch) = mail.watch.clone() else {
            return false;
        };
        let current = watch.borrow();
        if !stamp.open || stamp != *current {
            return false;
        }
        mail.update_watch(stamp);
        mail.advance_observations();
        if let Some(inventory) = &inventory {
            for row in &inventory.rows {
                if row.restricted {
                    mail.observe_limit(&row.agent_id, row.restriction_revision);
                } else {
                    mail.observe_false(&row.agent_id, row.restriction_revision.get());
                }
            }
        }
        mail.inventory = inventory;
        true
    }

    pub(crate) fn publish_mail_access(
        &self,
        owner: &str,
        stamp: WatchStamp,
        answer: Access,
        began: u64,
        arrived: u64,
    ) -> Option<CheckedAccess> {
        let mut state = self.lock().ok()?;
        let mail = &mut state.mail;
        let watch = mail.watch.clone()?;
        let current = watch.borrow();
        if !stamp.open || stamp != *current {
            return None;
        }
        mail.update_watch(stamp);
        Some(mail.publish_access(owner, answer, began, arrived))
    }

    pub(crate) fn verify_mail_pair(
        &self,
        owner: &str,
        evidence: &Evidence<'_>,
        proof: Option<super::disk::Proof>,
        cutoff: tokio::time::Instant,
    ) -> Result<Option<Permit>, GuardRefusal> {
        let Some(state) = self
            .grants
            .lock_within(cutoff.saturating_duration_since(tokio::time::Instant::now()))
        else {
            return Err(self.mail_refusal(owner));
        };
        let mail = &state.mail;
        let refusal = || mail.refusal(owner);
        if tokio::time::Instant::now() >= cutoff {
            return Err(refusal());
        }
        let paired = mail.paired(owner, evidence).ok_or_else(refusal)?;
        let access = &evidence.access.answer;
        let facts = &mail.owners[owner];
        if facts.limited()
            || access.residence != Residence::Here
            || !mail.service_identified
            || self.machine_uuid.is_none()
            || state.ended(owner)
            || facts.staged.is_some()
            || paired != facts.applied
            || paired.is_some_and(|row| row.restricted || !mail.disk.durable(owner, row))
        {
            return Err(refusal());
        }
        if mail.disk.proof(owner) != proof {
            // A newer publication was observed since this request read the files.
            return Ok(None);
        }
        let proof = proof.ok_or_else(refusal)?;
        Ok(Some(Permit {
            owner: owner.to_owned(),
            residence_revision: access.residence_revision,
            restriction_revision: access.restriction_revision,
            retirement: facts.retirement,
            decision_generation: facts.decision_generation,
            generation: Arc::clone(&facts.generation),
            disk: Some(proof),
            watch: Some(evidence.stamp),
        }))
    }

    pub(crate) fn mail_refusal(&self, owner: &str) -> GuardRefusal {
        self.grants.try_lock().map_or_else(
            || GuardRefusal::MailLimitUnknown {
                retryable: self.mail_disk_fault().is_none(),
            },
            |state| state.mail.refusal(owner),
        )
    }

    pub(crate) fn mail_refusal_within(
        &self,
        owner: &str,
        cutoff: tokio::time::Instant,
    ) -> GuardRefusal {
        self.grants
            .lock_within(cutoff.saturating_duration_since(tokio::time::Instant::now()))
            .map_or_else(
                || self.mail_refusal(owner),
                |state| state.mail.refusal(owner),
            )
    }

    /// Stage only a positive verified lift; no route or drain wait is done by the writer.
    pub(crate) fn prepare_mail_lift(
        &self,
        owner: &str,
        evidence: &Evidence<'_>,
        cutoff: Instant,
    ) -> bool {
        let Some(mut state) = self
            .grants
            .lock_within(cutoff.saturating_duration_since(Instant::now()))
        else {
            return false;
        };
        if Instant::now() >= cutoff {
            return false;
        }
        let mail = &mut state.mail;
        let Some(Some(row)) = mail.paired(owner, evidence) else {
            return false;
        };
        if !mail.service_identified || row.restricted {
            return false;
        }
        let Some(lift) = mail.stage_lift(
            evidence
                .inventory
                .row(owner)
                .expect("positive pair")
                .clone(),
        ) else {
            return false;
        };
        let ready = mail.lift_ready(&lift);
        mail.lifts.insert(owner.to_owned(), lift);
        ready
    }

    /// Retry applied decisions and repairs even with no live request and with
    /// nothing left to confirm. Only the current inventory can justify a rebuild.
    pub(crate) fn write_mail_registry_state(&self) -> io::Result<()> {
        let (epoch, inventory, lifts) = {
            let state = self
                .lock()
                .map_err(|error| io::Error::other(error.code()))?;
            let mail = &state.mail;
            let inventory = mail
                .inventory
                .as_ref()
                .filter(|_| mail.watch_current())
                .cloned();
            (
                mail.observations,
                inventory,
                mail.lifts.values().cloned().collect::<Vec<Lift>>(),
            )
        };
        self.persist_mail_decisions(
            inventory.as_ref().map(|i| Rebuild {
                observations: epoch,
                rows: &i.rows,
            }),
            &lifts,
        )
    }

    pub(crate) fn mail_registry_owners(&self) -> Vec<(String, ConfirmationWork)> {
        self.lock().map_or_else(
            |_| Vec::new(),
            |state| {
                let mail = &state.mail;
                mail.owners
                    .iter()
                    .filter(|(_, row)| row.highest != 0)
                    .map(|(owner, row)| {
                        if let Some(work) = &mail.registry_work {
                            row.generation.notify_on_completion(work);
                            for drain in &row.earlier {
                                drain.notify_on_completion(work);
                            }
                        }
                        (owner.clone(), mail.confirmation_work(owner, row))
                    })
                    .collect()
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn mail_confirmation_ready(&self, owner: &str, evidence: &Evidence<'_>) -> bool {
        self.grants.try_lock().is_some_and(|state| {
            let mail = &state.mail;
            mail.service_identified
                && mail
                    .paired(owner, evidence)
                    .flatten()
                    .is_some_and(|row| mail.locally_confirmable(owner, row))
        })
    }

    pub(crate) fn check_mail_confirmation(&self, owner: &str, evidence: &Evidence<'_>) -> AckCheck {
        let Ok(state) = self.lock() else {
            return AckCheck::Retry;
        };
        let mail = &state.mail;
        let Some(facts) = mail.owners.get(owner) else {
            return AckCheck::Retry;
        };
        if !mail.service_identified {
            return AckCheck::Done(mail.confirmation_work(owner, facts));
        }
        let Some(row) = mail.paired(owner, evidence).flatten() else {
            return AckCheck::Retry;
        };
        if facts.applied != Some(row) {
            return if let Some(lift) = mail.lifts.get(owner) {
                if mail.lift_ready(lift) {
                    AckCheck::Write
                } else {
                    AckCheck::Wait
                }
            } else {
                AckCheck::Retry
            };
        }
        if !mail.drained(owner, row) {
            return AckCheck::Wait;
        }
        if facts.confirmed == Some((evidence.stamp.connection, row)) {
            // A fault can end the file proof, not a receipt for the same decision.
            // The writer repairs the files independently of this confirmation.
            return AckCheck::Done(mail.confirmation_work(owner, facts));
        }
        if !mail.disk.durable(owner, row) {
            return if mail.disk.fault().is_some() {
                AckCheck::Wait
            } else {
                AckCheck::Write
            };
        }
        AckCheck::Send(row.revision)
    }

    pub(crate) fn handoff_mail_ack(
        &self,
        owner: &str,
        evidence: &Evidence<'_>,
        revision: NonZeroU64,
        proof: Option<super::disk::Proof>,
        cutoff: Instant,
        handoff: AckHandoff,
    ) -> Option<SentAck> {
        let state = self
            .grants
            .lock_within(cutoff.saturating_duration_since(Instant::now()))?;
        let mail = &state.mail;
        // Keep the watch read guard through the enqueue. An invalidation either
        // wins before this guard or follows the transfer of the frame.
        let watch = mail.watch.as_ref()?.borrow();
        let decision = mail.pair_at(owner, evidence, *watch).flatten()?;
        let connection = watch.connection;
        if !mail.service_identified
            || revision != decision.revision
            || !mail.locally_confirmable(owner, decision)
            || mail.owners[owner].confirmed == Some((connection, decision))
            || proof.is_none()
            || proof != mail.disk.proof(owner)
            || Instant::now() >= cutoff
            || !handoff.send()
        {
            return None;
        }
        Some(SentAck {
            decision,
            connection,
        })
    }

    pub(crate) fn settle_mail_ack(
        &self,
        owner: &str,
        sent: SentAck,
        evidence: &Evidence<'_>,
        cutoff: Instant,
    ) -> Result<Option<ConfirmationWork>, ()> {
        let Some(mut state) = self
            .grants
            .lock_within(cutoff.saturating_duration_since(Instant::now()))
        else {
            return Err(());
        };
        let mail = &mut state.mail;
        let Some(watch) = &mail.watch else {
            return Err(());
        };
        let stamp = watch.borrow();
        let Some(facts) = mail.owners.get_mut(owner) else {
            return Err(());
        };
        if Instant::now() >= cutoff
            || !stamp.open
            || stamp.connection != sent.connection
            || facts.applied != Some(sent.decision)
            || facts.highest != sent.decision.revision.get()
        {
            return Err(());
        }
        facts.confirmed = Some((sent.connection, sent.decision));
        Ok(mail
            .pair_at(owner, evidence, *stamp)
            .flatten()
            .is_some()
            .then(|| mail.confirmation_work(owner, &mail.owners[owner])))
    }

    #[cfg(test)]
    pub(crate) fn mail_ack_confirmed_for_test(&self, owner: &str, revision: u64) -> bool {
        let state = self.lock().unwrap();
        let mail = &state.mail;
        let stamp = *mail.watch.as_ref().unwrap().borrow();
        stamp.open
            && mail.owners.get(owner).is_some_and(|facts| {
                facts.confirmed.is_some_and(|(connection, row)| {
                    connection == stamp.connection
                        && row.revision.get() == revision
                        && facts.applied == Some(row)
                        && facts.highest == revision
                })
            })
    }

    #[cfg(all(test, mail_address_reviewed))]
    pub(crate) fn mail_ack_settled_for_startup_test(&self, owner: &str) -> bool {
        self.lock()
            .unwrap()
            .mail
            .owners
            .get(owner)
            .is_some_and(|facts| facts.confirmed.is_some())
    }
}
