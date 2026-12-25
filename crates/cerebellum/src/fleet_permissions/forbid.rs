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
    /// It was written for every computer, or was there already. `None` if it has stopped
    /// counting here since, for example because the person lifted it on their phone.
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
    /// One that counts on this computer alone isn't shared. A new one is written then, and
    /// the old one goes in the same step. It stays only until the person's word reaches
    /// further.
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
            let mut now = now.unwrap_or_default();
            let here_alone = work.here_alone(&now);
            here_alone.apply(&mut now);
            let again = here_alone.some_say(&row);
            let same = now.denies.into_iter().find(|deny| {
                !here_alone.has(&deny.id)
                    && *deny.payload.computers() == DenyComputers::Fleet
                    && deny.payload.rows().iter().any(|there| says(there, &row))
            });
            // One from another computer would end here with the group, so it can't take the
            // place of one that was said here.
            if let Some(same) = same.filter(|_| !again) {
                work.said_again(&same.id);
                return Ok(Some(same.id));
            }
            let no = Forbid {
                rows: vec![row.clone()],
                scope: Scope::Fleet,
            };
            let mut random = random(work.random_failed);
            let step = work.guard.forbid(&work.state, no, &work.env, &mut random)?;
            let id = work.take(step);
            if again {
                work.end_here_alone(&here_alone, &row);
            }
            Ok(Some(id))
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
        #[cfg(test)]
        self.fleet.let_happen("after a no was said").await;
        let denies = self.fleet.mail().listed().await.denies;
        let mut denies = denies.into_iter();
        let said = denies.find(|deny| deny.deny_id == id && deny.says(&row));
        Forbidden::Everywhere(said.map(Box::new))
    }
}
