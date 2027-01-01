use std::sync::Arc;

use tokio::time::Instant;

use crate::fleet_permissions::MailMembership;

use super::{
    disk::Proof,
    replies::{Inventory, Residence},
    AbilityGrants, GuardRefusal, MailListMark, Permit, WatchStamp,
};

impl AbilityGrants {
    /// Only a published offline list can authorize ordinary Mail without a current pair.
    pub fn verify_mail_offline(
        &self,
        owner: &str,
        (stamp, inventory): (WatchStamp, &Arc<Inventory>),
        (mark, began): (&MailListMark, &MailMembership),
        proof: Option<Proof>,
        cutoff: Instant,
    ) -> Result<Option<Permit>, GuardRefusal> {
        let marked = mark.matches(began);
        let Some(mut state) = self
            .grants
            .lock_within(cutoff.saturating_duration_since(Instant::now()))
        else {
            return Err(self.mail_refusal(owner));
        };
        let ended = state.ended(owner);
        let mail = &mut state.mail;
        let members = mark.members();
        let member = members.borrow();
        let watch = mail.watch.clone();
        let current = watch.as_ref().map(|watch| watch.borrow());
        let facts = mail.owners.get(owner);
        if Instant::now() >= cutoff
            || ended
            || self.machine_uuid.is_none()
            || !mail.service_identified
            || stamp.ended()
            || current.as_deref() != Some(&stamp)
            || stamp != mail.seen_watch
            || !inventory.offline()
            || !mail
                .inventory
                .as_ref()
                .is_some_and(|latest| Arc::ptr_eq(latest, inventory))
            || !marked
            || member.as_ref() != Some(began)
            || inventory.row(owner).is_some_and(|row| row.restricted)
            || facts.is_some_and(|facts| {
                facts.limited()
                    || facts.staged.is_some()
                    || facts.highest != facts.applied.map_or(0, |row| row.revision.get())
                    || facts
                        .applied
                        .is_some_and(|row| !mail.disk.durable(owner, row))
                    || facts.elsewhere
                    || !matches!(facts.last_residence, None | Some(Residence::Here))
            })
        {
            return Err(mail.refusal(owner));
        }
        if mail.disk.proof(owner) != proof {
            return Ok(None);
        }
        let proof = proof.ok_or_else(|| mail.refusal(owner))?;
        let facts = mail.owners.entry(owner.to_owned()).or_default();
        Ok(Some(Permit {
            owner: owner.to_owned(),
            residence_revision: facts.residence_revision,
            restriction_revision: facts.highest,
            retirement: facts.retirement,
            decision_generation: facts.decision_generation,
            generation: Arc::clone(&facts.generation),
            disk: Some(proof),
            watch: Some(stamp),
            offline: true,
        }))
    }
}
