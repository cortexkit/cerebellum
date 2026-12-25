//! A "Don't allow" that a person said on this computer and that counts here alone.
//!
//! Whoever says "Don't allow" on the Permissions page means this computer at least. So it
//! goes on counting here when the computer leaves the group in which it was said. It also
//! does when the Credential Vault, which holds the key of this computer, refuses for good to
//! sign it, so that no other computer ever gets it. From then on it's a "Don't allow" of
//! this computer: the page removes it here, with the check that a rule of this computer
//! needs, and nobody has to sign that.
//!
//! The library knows neither case. Away from a group it counts nothing of it, and it can't
//! let go of what was said here. But it keeps every record, however many groups this
//! computer has been in since, and it answers for a group when it's asked as if this
//! computer were still there. What it doesn't know stands in [`SaidHere`].
//!
//! A "Don't allow" that was said on another computer stops counting on this one when this
//! computer leaves the group.

use std::collections::BTreeSet;

use cortexkit_fleet_guard::cingulate_grant::DenyRowInput;
use cortexkit_fleet_guard::{DenyInForce, Env, InEffect};

use super::store::{self, SaidHere};
use super::{mail, Problem, Work};
use crate::agent_grants::AgentGrants;
use crate::email_rules::shared::says;
use crate::email_rules::{DenialCheck, RecipientScope, Removal};

/// What counts here beside, or in place of, what the library says about the current group.
#[derive(Default)]
pub(super) struct HereAlone {
    /// They count here and nowhere else.
    denies: Vec<DenyInForce>,
    /// The same, but only a later version can read them.
    unread: Vec<String>,
    /// To the library they are in force, but the person has removed them here.
    removed: BTreeSet<String>,
    /// Another group has a "Don't allow" for emails that was said on another computer. It
    /// doesn't count here any more.
    pub(super) one_from_elsewhere_ended: bool,
}

impl HereAlone {
    pub(super) fn has(&self, id: &str) -> bool {
        self.denies.iter().any(|deny| deny.id == id)
    }

    pub(super) fn some_say(&self, no: &DenyRowInput) -> bool {
        self.saying(no).next().is_some()
    }

    /// Those that say exactly this and nothing else.
    fn saying<'a>(&'a self, no: &'a DenyRowInput) -> impl Iterator<Item = &'a str> {
        let same = self.denies.iter().filter(|deny| says_only(deny, no));
        same.map(|deny| deny.id.as_str())
    }

    /// Change what the library says into what counts on this computer.
    pub(super) fn apply(&self, in_effect: &mut InEffect) {
        let of_the_group = |deny: &DenyInForce| !self.removed.contains(&deny.id);
        in_effect.denies.retain(of_the_group);
        for deny in &self.denies {
            if in_effect.denies.iter().all(|there| there.id != deny.id) {
                in_effect.denies.push(deny.clone());
            }
        }
        in_effect.denies.sort_by(|a, b| a.id.cmp(&b.id));
        in_effect.unread_denies.extend(self.unread.iter().cloned());
    }
}

fn says_only(deny: &DenyInForce, no: &DenyRowInput) -> bool {
    matches!(deny.payload.rows(), [row] if says(row, no))
}

impl Work<'_> {
    /// Find what counts here alone. `now` is what the library says about the current group.
    pub(super) fn here_alone(&self, now: &InEffect) -> HereAlone {
        let mut here = HereAlone::default();
        if self.state.usage().denies.records == 0 {
            return here;
        }
        let was_removed = |id: &str| self.note(id).is_some_and(|note| note.lifted);
        for deny in now.denies.iter().filter(|deny| self.never_signed(&deny.id)) {
            if was_removed(&deny.id) {
                here.removed.insert(deny.id.clone());
            } else {
                here.denies.push(deny.clone());
            }
        }
        let said_here = store::denies_said_on(&self.state, self.env.machine_id);
        let mut groups = store::groups_of_denies(&self.state);
        groups.retain(|group| Some(group.as_str()) != self.env.fleet_id);
        for group in groups {
            let env = Env::new(Some(&group), self.env.machine_id, None, self.env.now_ms);
            let there = self.guard.recheck(&self.state, &env).in_effect;
            let mut there = there.unwrap_or_default();
            let still = |id: &str| said_here.contains(id) && !was_removed(id);
            let denies = there.denies.iter().filter(|deny| still(&deny.id));
            here.denies.extend(denies.cloned());
            let unread = there.unread_denies.iter().filter(|id| still(id));
            here.unread.extend(unread.cloned());
            there.denies.retain(|deny| !said_here.contains(&deny.id));
            here.one_from_elsewhere_ended |= mail::some_deny_is_applied(&there);
        }
        here
    }

    /// Whether the Credential Vault refused to sign it. If a signed form came all the same, other
    /// computers have it, and it's one of the group again.
    fn never_signed(&self, id: &str) -> bool {
        let signed = || {
            let record = self.guard.record(&self.state, id, &self.env);
            record.is_some_and(|record| record.proven)
        };
        self.note(id).is_some_and(|note| note.never_signed) && !signed()
    }

    fn note(&self, id: &str) -> Option<&SaidHere> {
        self.said_here.iter().find(|note| note.deny_id == id)
    }

    fn change_note(&mut self, id: &str, change: impl FnOnce(&mut SaidHere)) {
        let known = self.said_here.iter().position(|note| note.deny_id == id);
        let mut note = match known {
            Some(index) => self.said_here.remove(index),
            None => SaidHere::new(id),
        };
        change(&mut note);
        if note.never_signed || note.lifted {
            self.said_here.push(note);
        }
    }

    /// The Credential Vault refused for good to sign it, so nobody hands it over again.
    pub(super) fn is_never_signed(&mut self, id: &str) {
        self.change_note(id, |note| note.never_signed = true);
        self.recheck();
    }

    /// The person said the same again while it counted for the group. If they had removed
    /// it once while it counted here alone, their word from now on is no again.
    pub(super) fn said_again(&mut self, id: &str) {
        if self.note(id).is_some_and(|note| note.lifted) {
            self.change_note(id, |note| note.lifted = false);
        }
    }

    /// Remove each of them that counts here alone and says the same as `no`.
    pub(super) fn end_here_alone(&mut self, here: &HereAlone, no: &DenyRowInput) {
        for id in here.saying(no) {
            self.change_note(id, |note| note.lifted = true);
        }
        self.recheck();
    }
}

impl AgentGrants {
    /// Whether this is the id of a listed "Don't allow" that counts here alone.
    pub(crate) async fn is_no_of_this_computer(&self, row_id: &str) -> bool {
        let denies = self.fleet.mail().listed().await.denies;
        let mut denies = denies.iter();
        denies.any(|deny| deny.id == row_id && deny.here_alone)
    }

    /// Remove the "Don't allow" with this id if it counts here alone, as a rule of this
    /// computer is removed. `None` for every other id.
    ///
    /// The step has the lock of the email rules, so no email passes a check meanwhile.
    pub(crate) async fn remove_no_of_this_computer(
        &self,
        row_id: &str,
        check: DenialCheck,
    ) -> Result<Option<Removal>, Problem> {
        let denies = self.fleet.mail().listed().await.denies;
        let mut denies = denies.into_iter();
        let Some(deny) = denies.find(|deny| deny.id == row_id && deny.here_alone) else {
            return Ok(None);
        };
        if check != DenialCheck::Device {
            return Ok(Some(Removal::KeptDenial));
        }
        let step = self.fleet_step(|work| {
            let now = work.guard.recheck(&work.state, &work.env).in_effect;
            // The computer can have come back into the group meanwhile.
            if !work.here_alone(&now.unwrap_or_default()).has(&deny.deny_id) {
                return Ok(false);
            }
            work.change_note(&deny.deny_id, |note| note.lifted = true);
            work.recheck();
            Ok(true)
        });
        if step.await?.reply {
            Ok(Some(Removal::Removed))
        } else {
            Err(Problem::LiftRequired)
        }
    }

    /// A rule of this computer says this for every account from now on, so an earlier
    /// "Don't allow" in the same words that counts here alone isn't needed any more.
    pub(crate) async fn end_same_no_of_this_computer(
        &self,
        agent: &str,
        recipients: &RecipientScope,
    ) -> Result<(), Problem> {
        let Some(no) = mail::no_emails(agent, recipients) else {
            return Ok(());
        };
        let denies = self.fleet.mail().listed().await.denies;
        let mut denies = denies.iter();
        if !denies.any(|deny| deny.here_alone && deny.says(&no)) {
            return Ok(());
        }
        let step = self.fleet_step(|work| {
            let now = work.guard.recheck(&work.state, &work.env).in_effect;
            let here = work.here_alone(&now.unwrap_or_default());
            work.end_here_alone(&here, &no);
            Ok(())
        });
        step.await.map(|_| ())
    }
}
