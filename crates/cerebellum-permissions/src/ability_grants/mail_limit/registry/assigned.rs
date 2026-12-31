use std::{collections::BTreeMap, future::Future, pin::Pin, sync::Arc};

use tokio::{sync::watch, time::Instant};

use super::{
    AbilityGrants, Applied, CheckedAccess, Evidence, Inventory, Observations, Residence, WatchStamp,
};
use crate::ability_grants::mail_limit::{disk::Proof, replies::Assignment};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssignedRefusal {
    NotCurrent,
    Elsewhere,
    Pending,
    Unknown { retryable: bool },
}

const UNKNOWN: AssignedRefusal = AssignedRefusal::Unknown { retryable: true };

pub type AssignedAnswer<'a> =
    Pin<Box<dyn Future<Output = Result<AssignedMail, AssignedRefusal>> + Send + 'a>>;

/// Current assigned-reading evidence. It does not carry a wider-Mail permit.
pub struct AssignedMail {
    owner: String,
    rows: BTreeMap<String, Assignment>,
    watch: watch::Receiver<WatchStamp>,
    stamp: WatchStamp,
    inventory: Arc<Inventory>,
    residence_revision: u64,
    residence_barrier: u64,
    restriction: Applied,
    decision_generation: u64,
    disk: Proof,
}

impl AssignedMail {
    pub fn assignments(&self) -> impl Iterator<Item = &Assignment> {
        self.rows.values()
    }

    pub fn assignment(&self, id: &str, revision: u64) -> Result<&Assignment, AssignedRefusal> {
        let row = self.rows.get(id).ok_or(AssignedRefusal::NotCurrent)?;
        if row.revision() != revision {
            Err(AssignedRefusal::NotCurrent)
        } else if !row.active() {
            Err(AssignedRefusal::Pending)
        } else {
            Ok(row)
        }
    }

    /// Two live reads can straddle a watch update for an unrelated Fonso, but
    /// not a lost connection. Only the exact active row may survive to release.
    pub fn unchanged(&self, later: &Self, assignment: &str) -> bool {
        self.owner == later.owner
            && self.watch.same_channel(&later.watch)
            && self.stamp.connection == later.stamp.connection
            && self.residence_revision == later.residence_revision
            && self.residence_barrier == later.residence_barrier
            && self.restriction == later.restriction
            && self.decision_generation == later.decision_generation
            && self
                .rows
                .get(assignment)
                .is_some_and(|row| row.active() && later.rows.get(assignment) == Some(row))
    }

    /// Linearize the final check with a ready queue's nonblocking enqueue.
    /// The callback must not read files, call the registry or reenter the store.
    pub fn check<T>(
        &self,
        store: &AbilityGrants,
        enqueue: impl FnOnce() -> T,
    ) -> Result<T, AssignedRefusal> {
        let state = store.grants.try_lock().ok_or(UNKNOWN)?;
        let mail = &state.mail;
        let watch = mail.watch.as_ref().ok_or(UNKNOWN)?;
        let current = watch.borrow();
        if *current != self.stamp || !watch.same_channel(&self.watch) {
            return Err(UNKNOWN);
        }
        if state.ended(&self.owner) {
            return Err(AssignedRefusal::NotCurrent);
        }
        let facts = mail.owners.get(&self.owner).ok_or(UNKNOWN)?;
        if facts.elsewhere {
            return Err(AssignedRefusal::Elsewhere);
        }
        if facts.applied != Some(self.restriction)
            || facts.highest != self.restriction.revision.get()
            || facts.staged.is_some()
            || facts.decision_generation != self.decision_generation
            || !mail.disk.durable(&self.owner, self.restriction)
            || mail.disk.proof(&self.owner).as_ref() != Some(&self.disk)
        {
            return Err(AssignedRefusal::Pending);
        }
        if facts.residence != Some(Residence::Here)
            || facts.residence_revision != self.residence_revision
            || facts.residence_barrier != self.residence_barrier
            || facts.access_position != self.inventory.position
            || !mail
                .inventory
                .as_ref()
                .is_some_and(|inventory| Arc::ptr_eq(inventory, &self.inventory))
        {
            return Err(UNKNOWN);
        }
        Ok(enqueue())
    }
}

impl CheckedAccess {
    /// Routing only. Residence and local durability are not required to find
    /// the owner of a pending assignment or one whose Fonso has moved away.
    pub fn assignment_routes(&self, inventory: &Inventory) -> Option<Vec<AssignmentRoute>> {
        let (owner, computer) = &self.assignment_scope;
        (self.position() == inventory.position
            && self.answer.restricted
            && inventory.row(owner).is_some_and(|row| {
                row.restricted && row.restriction_revision.get() == self.answer.restriction_revision
            }))
        .then_some(())?;
        Some(
            self.answer
                .assignments(owner, computer.as_deref()?)?
                .into_values()
                .map(|row| AssignmentRoute {
                    id: row.id().to_owned(),
                    address_id: row.address_id().to_owned(),
                    revision: row.revision(),
                    active: row.active(),
                    here: self.answer.residence == Residence::Here,
                    elsewhere: self.answer.residence == Residence::Elsewhere,
                })
                .collect(),
        )
    }
}

/// Local routing and scheduling facts, not permission to ask Mail.
pub struct AssignmentRoute {
    pub id: String,
    pub address_id: String,
    pub revision: u64,
    pub active: bool,
    pub here: bool,
    pub elsewhere: bool,
}

impl AbilityGrants {
    /// An index may only make negative claims about the still-published inventory.
    pub fn mail_inventory_current(&self, stamp: WatchStamp, inventory: &Arc<Inventory>) -> bool {
        self.grants.try_lock().is_some_and(|state| {
            let mail = &state.mail;
            stamp.open
                && mail.seen_watch == stamp
                && mail
                    .watch
                    .as_ref()
                    .is_some_and(|watch| *watch.borrow() == stamp)
                && mail
                    .inventory
                    .as_ref()
                    .is_some_and(|published| Arc::ptr_eq(published, inventory))
        })
    }

    pub async fn assigned_mail(
        &self,
        owner: &str,
        cutoff: Instant,
    ) -> Result<AssignedMail, AssignedRefusal> {
        let reader = self.mail_answers.get().ok_or(UNKNOWN)?;
        if Instant::now() >= cutoff {
            return Err(UNKNOWN);
        }
        let answer = tokio::time::timeout_at(cutoff, reader.assigned(self, owner, cutoff)).await;
        answer
            .ok()
            .filter(|_| Instant::now() < cutoff)
            .ok_or(UNKNOWN)?
    }

    /// Validate the limit reader's published pair and pre-read disk evidence.
    /// An intervening disk publication requires a new file proof; it does not
    /// reclassify the Fonso's assignment or the registry reply.
    pub fn verify_assigned_mail(
        &self,
        owner: &str,
        observed: Observations<'_>,
        proof: Option<Proof>,
        cutoff: Instant,
    ) -> Result<Option<AssignedMail>, AssignedRefusal> {
        let evidence = &Evidence::from_observations(observed);
        let checked = evidence.access;
        let access = &checked.answer;
        let (asked_owner, computer) = &checked.assignment_scope;
        if owner != asked_owner {
            return Err(UNKNOWN);
        }
        let computer = computer
            .as_deref()
            .ok_or(AssignedRefusal::Unknown { retryable: false })?;
        let rows = access.assignments(owner, computer).ok_or(UNKNOWN)?;

        let state = self
            .grants
            .lock_within(cutoff.saturating_duration_since(Instant::now()))
            .ok_or(UNKNOWN)?;
        let mail = &state.mail;
        let watch = mail.watch.as_ref().ok_or(UNKNOWN)?;
        let current = watch.borrow();
        if Instant::now() >= cutoff || !mail.pair_current(evidence, *current) {
            return Err(UNKNOWN);
        }
        if state.ended(owner) {
            return Err(AssignedRefusal::NotCurrent);
        }
        let facts = mail.owners.get(owner).ok_or(UNKNOWN)?;
        if checked.conflict
            || checked.barrier != facts.residence_barrier
            || access.position != facts.access_position
            || access.residence_revision != facts.residence_revision
        {
            return Err(UNKNOWN);
        }
        match access.residence {
            Residence::Here if facts.residence == Some(Residence::Here) => (),
            Residence::Elsewhere => return Err(AssignedRefusal::Elsewhere),
            _ => return Err(UNKNOWN),
        }
        let restriction = mail
            .pair_at(owner, evidence, *current)
            .flatten()
            .filter(|row| row.restricted)
            .ok_or(AssignedRefusal::Pending)?;
        if facts.applied != Some(restriction)
            || facts.staged.is_some()
            || !mail.disk.durable(owner, restriction)
        {
            return Err(AssignedRefusal::Pending);
        }
        if mail.disk.proof(owner) != proof {
            return Ok(None);
        }
        Ok(Some(AssignedMail {
            owner: owner.to_owned(),
            rows,
            watch: watch.clone(),
            stamp: *current,
            inventory: Arc::clone(evidence.inventory),
            residence_revision: access.residence_revision,
            residence_barrier: facts.residence_barrier,
            restriction,
            decision_generation: facts.decision_generation,
            disk: proof.ok_or(AssignedRefusal::Pending)?,
        }))
    }
}
