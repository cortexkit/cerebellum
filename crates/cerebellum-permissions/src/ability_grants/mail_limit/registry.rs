//! Publish registry evidence under the grant lock, separately from route and
//! filesystem work. A pair is tied to the exact inventory that witnessed it.

use std::{io, num::NonZeroU64, sync::Arc};

use tokio::{
    sync::{watch, Notify},
    time::Instant,
};

use super::{
    disk::{Lift, Rebuild},
    replies::{self, Access, Inventory, Residence},
    AbilityGrants, Applied, FreshAnswers, GuardRefusal, Limits, Permit, StoreError,
};

#[cfg(any(test, permission_fixtures, mail_source_reviewed))]
mod assigned;
#[cfg(any(test, permission_fixtures, mail_source_reviewed))]
pub use assigned::{AssignedAnswer, AssignedMail, AssignedRefusal, AssignmentRoute};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchStamp {
    pub(super) open: bool,
    observation: u64,
    connection: u64,
    pub(super) hard_end: u64,
    ended: bool,
}

impl WatchStamp {
    pub(super) const INITIAL: Self = Self {
        open: false,
        observation: 0,
        connection: 0,
        hard_end: 0,
        ended: false,
    };

    pub fn open(self) -> bool {
        self.open
    }

    pub fn hard_end(self) -> u64 {
        self.hard_end
    }

    pub fn ended(self) -> bool {
        self.ended
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    Opened,
    Closed,
    MarkerChanged,
    KeyDeleted,
    Reset,
}

/// A stamp can only be obtained from the lease that tracks its registry watch.
pub struct WatchLease(watch::Sender<WatchStamp>);

impl Default for WatchLease {
    fn default() -> Self {
        Self(watch::channel(WatchStamp::INITIAL).0)
    }
}

impl WatchLease {
    pub fn subscribe(&self) -> watch::Receiver<WatchStamp> {
        self.0.subscribe()
    }

    pub fn update(&self, event: Update) {
        self.publish(event, false);
    }

    pub fn end(&self) {
        self.publish(Update::Closed, true);
    }

    fn publish(&self, event: Update, ended: bool) {
        self.0.send_if_modified(|stamp| {
            if stamp.ended {
                return false;
            }
            stamp.ended = ended;
            stamp.observation = stamp
                .observation
                .checked_add(1)
                .expect("Mail observation epoch exhausted");
            match event {
                Update::Opened => stamp.open = true,
                Update::Closed => {
                    stamp.open = false;
                    stamp.hard_end = stamp
                        .hard_end
                        .checked_add(1)
                        .expect("Mail watch epoch exhausted");
                }
                _ => {}
            }
            if matches!(event, Update::Closed | Update::Reset) {
                stamp.connection = stamp
                    .connection
                    .checked_add(1)
                    .expect("Mail connection epoch exhausted");
            }
            true
        });
    }
}

impl Drop for WatchLease {
    fn drop(&mut self) {
        self.end();
    }
}

pub struct CheckedAccess {
    answer: Access,
    barrier: u64,
    conflict: bool,
    restriction_mark: u64,
    #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
    assignment_scope: (String, Option<Arc<str>>),
}

impl CheckedAccess {
    pub fn position(&self) -> u64 {
        self.answer.position
    }

    pub fn residence_conflict(&self) -> bool {
        self.conflict
    }
}

type Observations<'a> = (WatchStamp, &'a Arc<Inventory>, &'a CheckedAccess);

struct Evidence<'a> {
    stamp: WatchStamp,
    inventory: &'a Arc<Inventory>,
    access: &'a CheckedAccess,
}

impl<'a> Evidence<'a> {
    fn from_observations((stamp, inventory, access): Observations<'a>) -> Self {
        Self {
            stamp,
            inventory,
            access,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ConfirmationWork {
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
    pub fn same_registry_evidence(&self, prior: &Self) -> bool {
        self.watch == prior.watch && self.row == prior.row && self.highest == prior.highest
    }
}

pub enum AckCheck {
    Retry,
    Wait,
    Done(ConfirmationWork),
    Write,
    Send(NonZeroU64),
}

pub struct SentAck {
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

    fn hold_inventory(&mut self, next: Option<Arc<Inventory>>) {
        if let Some(former) = &self.inventory {
            former.set_held(false);
        }
        if let Some(next) = &next {
            next.set_held(true);
        }
        self.inventory = next;
    }

    fn update_watch(&mut self, stamp: WatchStamp) {
        if self.seen_watch != stamp {
            self.hold_inventory(None);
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
        #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
        {
            state.access_position = state.access_position.max(answer.position);
        }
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
            if !conflict {
                state.last_residence = Some(answer.residence);
            }
        } else if answer.residence == Residence::Elsewhere {
            state.elsewhere = true;
        }
        CheckedAccess {
            answer,
            barrier: state.residence_barrier,
            conflict,
            restriction_mark: state.restriction_mark,
            #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
            assignment_scope: (owner.to_owned(), self.service_machine.clone()),
        }
    }

    fn paired(&self, owner: &str, evidence: &Evidence<'_>) -> Option<Option<Applied>> {
        let watch = self.watch.as_ref()?.borrow();
        self.pair_at(owner, evidence, *watch)
    }

    fn pair_current(&self, evidence: &Evidence<'_>, stamp: WatchStamp) -> bool {
        stamp.open
            && !evidence.inventory.offline()
            && stamp == self.seen_watch
            && evidence.stamp == stamp
            && self
                .inventory
                .as_ref()
                .is_some_and(|inventory| Arc::ptr_eq(inventory, evidence.inventory))
            && evidence.inventory.position == evidence.access.answer.position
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
        if !self.pair_current(evidence, stamp)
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
    pub fn install_mail_reader(
        &self,
        reader: impl FreshAnswers + 'static,
        watch: &WatchLease,
        machine_id: Option<&str>,
        work: Arc<Notify>,
        write: Arc<Notify>,
    ) -> Result<bool, StoreError> {
        let mut state = self.lock()?;
        if self.mail_answers.set(Box::new(reader)).is_err() {
            return Ok(false);
        }
        state.mail.watch = Some(watch.subscribe());
        state.mail.registry_work = Some(work);
        state.mail.registry_write = Some(write);
        state.mail.service_identified =
            machine_id.is_some_and(|id| subc_protocol::MachineId::parse(id).is_ok());
        #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
        {
            state.mail.service_machine = machine_id
                .filter(|_| state.mail.service_identified)
                .map(Arc::from);
        }
        Ok(true)
    }

    pub fn update_mail_watch(&self) -> Result<(), StoreError> {
        let mut state = self.lock()?;
        if let Some(stamp) = state.mail.watch.as_ref().map(|watch| *watch.borrow()) {
            state.mail.update_watch(stamp);
        }
        Ok(())
    }

    pub fn publish_mail_inventory(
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
        if stamp.ended
            || stamp != *current
            || !stamp.open && inventory.as_ref().is_some_and(|i| !i.offline())
        {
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
        mail.hold_inventory(inventory);
        true
    }

    pub fn publish_mail_access(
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

    pub fn verify_mail_pair(
        &self,
        owner: &str,
        evidence: Observations<'_>,
        proof: Option<super::disk::Proof>,
        cutoff: tokio::time::Instant,
    ) -> Result<Option<Permit>, GuardRefusal> {
        let evidence = &Evidence::from_observations(evidence);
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
            offline: false,
        }))
    }

    pub fn mail_refusal(&self, owner: &str) -> GuardRefusal {
        self.grants.try_lock().map_or_else(
            || GuardRefusal::MailLimitUnknown {
                retryable: self.mail_disk_fault().is_none(),
            },
            |state| state.mail.refusal(owner),
        )
    }

    pub fn mail_refusal_within(&self, owner: &str, cutoff: tokio::time::Instant) -> GuardRefusal {
        self.grants
            .lock_within(cutoff.saturating_duration_since(tokio::time::Instant::now()))
            .map_or_else(
                || self.mail_refusal(owner),
                |state| state.mail.refusal(owner),
            )
    }

    /// Stage only a verified unrestricted row. The writer does not wait for the
    /// route or for outstanding Mail operations.
    pub fn prepare_mail_lift(
        &self,
        owner: &str,
        evidence: Observations<'_>,
        cutoff: Instant,
    ) -> bool {
        let evidence = &Evidence::from_observations(evidence);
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
    pub fn write_mail_registry_state(&self) -> io::Result<()> {
        let (epoch, inventory, lifts) = {
            let state = self
                .lock()
                .map_err(|error| io::Error::other(error.code()))?;
            let mail = &state.mail;
            let inventory = mail
                .inventory
                .as_ref()
                .filter(|inventory| !inventory.offline() && mail.watch_current())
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

    pub fn mail_registry_owners(&self) -> Vec<(String, ConfirmationWork)> {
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

    #[cfg(any(test, permission_fixtures))]
    pub fn mail_confirmation_ready(&self, owner: &str, evidence: Observations<'_>) -> bool {
        let evidence = &Evidence::from_observations(evidence);
        self.grants.try_lock().is_some_and(|state| {
            let mail = &state.mail;
            mail.service_identified
                && mail
                    .paired(owner, evidence)
                    .flatten()
                    .is_some_and(|row| mail.locally_confirmable(owner, row))
        })
    }

    pub fn check_mail_confirmation(&self, owner: &str, evidence: Observations<'_>) -> AckCheck {
        let evidence = &Evidence::from_observations(evidence);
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

    pub fn handoff_mail_ack(
        &self,
        owner: &str,
        evidence: Observations<'_>,
        revision: NonZeroU64,
        proof: Option<super::disk::Proof>,
        cutoff: Instant,
        enqueue: impl FnOnce() -> bool,
    ) -> Option<SentAck> {
        let evidence = &Evidence::from_observations(evidence);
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
            || !enqueue()
        {
            return None;
        }
        Some(SentAck {
            decision,
            connection,
        })
    }

    #[allow(
        clippy::result_unit_err,
        reason = "the retry loop needs only confirmed or unconfirmed"
    )]
    pub fn settle_mail_ack(
        &self,
        owner: &str,
        sent: SentAck,
        evidence: Observations<'_>,
        reply: serde_json::Value,
        cutoff: Instant,
    ) -> Result<Option<ConfirmationWork>, ()> {
        if !replies::acknowledged(&reply, sent.decision.revision) {
            return Err(());
        }
        let evidence = &Evidence::from_observations(evidence);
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

    #[cfg(any(test, permission_fixtures))]
    pub fn mail_ack_confirmed_for_test(&self, owner: &str, revision: u64) -> bool {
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

    #[cfg(any(test, permission_fixtures))]
    pub fn mail_ack_settled_for_startup_test(&self, owner: &str) -> bool {
        self.lock()
            .unwrap()
            .mail
            .owners
            .get(owner)
            .is_some_and(|facts| facts.confirmed.is_some())
    }
}
