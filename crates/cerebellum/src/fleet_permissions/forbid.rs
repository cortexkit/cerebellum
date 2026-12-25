//! "Don't allow emails to …" that a person says on the Permissions page, for all of their
//! computers.
//!
//! It counts here in the same step, before anybody has signed it, and it's kept until its
//! signed form comes back. [`super::outbox`] hands it to Connected Devices, which signs it
//! for this computer. A computer may forbid something; it can never allow it again.

use cortexkit_fleet_guard::cingulate_grant::DenyComputers;
use cortexkit_fleet_guard::{Forbid, Scope};

use super::{mail, random};
use crate::agent_grants::AgentGrants;
use crate::email_rules::shared::{says, SharedDeny};
use crate::email_rules::RecipientScope;

/// What became of a "Don't allow".
pub(crate) enum Forbidden {
    /// It counts on every computer. `None` if it was lifted again since.
    Everywhere(Option<Box<SharedDeny>>),
    /// It can't be shared now, and nothing was written. A rule of this computer can still
    /// say it.
    NotShared,
    /// The request has ended, and nothing was written.
    Stopped,
}

impl AgentGrants {
    /// Whether a "Don't allow" of this computer can reach the others. Records that pause
    /// don't matter: a pause stops permissions only.
    pub(crate) fn can_share_a_no(&self) -> bool {
        self.fleet.records().connected()
    }

    /// Forbid this Fonso to send emails to these recipients, from every account and on
    /// every computer. If a shared "Don't allow" says the same already, that one is
    /// returned and nothing is written.
    ///
    /// `live` is asked right before the change. The caller waits for the emails that are
    /// being handed to Mail ([`Self::withdrawn_sends_ended`]).
    pub(crate) async fn forbid_emails(
        &self,
        agent: &str,
        recipients: &RecipientScope,
        live: impl Fn() -> bool,
    ) -> Forbidden {
        // The library checks the rest of what a record can say. Whatever it refuses isn't
        // shared either. Nothing is written about a deleted Fonso, as for a rule.
        let row = mail::no_emails(agent, recipients).filter(|_| !self.has_ended(agent));
        let Some(row) = row else {
            return Forbidden::NotShared;
        };
        let step = self.fleet_step(|work| {
            if !live() {
                return Ok(None);
            }
            let now = work.guard.recheck(&work.state, &work.env).in_effect;
            let in_force = now.unwrap_or_default().denies;
            let same = in_force.into_iter().find(|deny| {
                *deny.payload.computers() == DenyComputers::Fleet
                    && deny.payload.rows().iter().any(|there| says(there, &row))
            });
            if let Some(same) = same {
                return Ok(Some(same.id));
            }
            let no = Forbid {
                rows: vec![row.clone()],
                scope: Scope::Fleet,
            };
            let mut random = random(work.random_failed);
            let step = work.guard.forbid(&work.state, no, &work.env, &mut random)?;
            Ok(Some(work.take(step)))
        });
        let id = match step.await {
            Ok(done) => match done.reply {
                Some(id) => id,
                None => return Forbidden::Stopped,
            },
            // The group is gone since, there is no room, or saving failed. The person has
            // said no in any case, so it must not end here.
            Err(_) => return Forbidden::NotShared,
        };
        self.fleet.work.notify_one();
        let denies = self.fleet.mail().listed().await.denies;
        let mut denies = denies.into_iter();
        let said = denies.find(|deny| deny.deny_id == id && deny.says(&row));
        Forbidden::Everywhere(said.map(Box::new))
    }
}
