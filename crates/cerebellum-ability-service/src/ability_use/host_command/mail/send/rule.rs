//! The card's answer that saves a rule for this sender and recipient, and then
//! sends the email.
//!
//! The rule widens what the agent may do later, so it is saved only if Mail still has
//! this sender and no other account has the address, and nothing forbids it. It is saved
//! before the message is made. From then on the send relies on the rule and no
//! longer on the card: whatever ends the rule also stops this email.
//!
//! Before that, the call waits until no other one uses Mail's signatures, which
//! can take many seconds. Every check of the save comes after the wait, so a
//! withdrawal, a block or a cancel during it prevents both the rule and the
//! email. The call keeps its turn until the message has its text, so nothing
//! has to be waited for between the save and the message.
//!
//! The thread that has the turn asks Mail and makes the message
//! ([`BeforeMake`]). The task of the call saves the rule meanwhile ([`Save`]).
//!
//! If the person's device signed the answer for all of their computers, that permission
//! takes the place of the rule, and no rule is written. Everything else is the same, with
//! one difference: a rule that isn't saved doesn't exist, but what the device signed counts
//! whatever becomes of this email. So a call that can't send the email still takes the
//! permission in, and its reply doesn't say that it wasn't saved.
//!
//! While the rule or the permission can't count yet, for example because the shared
//! permissions pause, the answer itself lets this one email go. The same holds if such a pause
//! begins between the save and the send. The answer is tied to the rule or the permission, so
//! whatever ends that stops the email here as well.

use std::sync::Arc;

use serde_json::Value;
use tokio::{
    sync::oneshot,
    time::{timeout_at, Instant},
};

use crate::{
    agent_grants::shared_rows::row_id,
    consent_card::{words::Where, Fonso, Said},
    email_rules::mail_threads::RESTART_NEEDED,
    email_rules::{
        from_card::NotSaved,
        matching::{Evaluation, Path, SendScope},
        ComputerId, Store,
    },
    fleet_permissions::{EnclosedMail, MailChoice},
};

use super::{
    super::{
        authority::check_cutoff, Account, Adapter, Context, Kind, MailDraft, Refusal, Sender, Work,
    },
    card, rule_refusal, Services,
};

pub(super) struct Offer {
    pub(super) always: card::Always,
    /// The answer must come by then. This is earlier than for a card without
    /// the offer, because Mail's accounts are read once more before the save.
    pub(super) cutoff: Instant,
}

impl Services {
    /// Decide whether the card may offer the rule. `None` files the card
    /// without it, so anything unreadable or too slow ends here.
    ///
    /// The caller has a live call to file the card for, which an automation
    /// never has. `can_be_signed` says whether Approvals can have a choice signed.
    pub(super) async fn offer_rule(
        &self,
        draft: &MailDraft,
        sender: &Sender,
        computer: &ComputerId,
        cutoff: Option<Instant>,
        can_be_signed: bool,
    ) -> Option<Offer> {
        let cutoff = cutoff?;
        let [recipient] = draft.to() else {
            return None;
        };
        if !sender.can_have_rule {
            return None;
        }
        let fonso = self.fonso(cutoff).await;
        let label = card::always_label(fonso.as_ref(), recipient, Where::Unsaid)?;
        let store = &self.rules;
        let rules = store.lock_commit_rules(cutoff).await.ok()?;
        let current_self = timeout_at(cutoff, self.computer()).await.ok()?;
        let can_save = store.can_save_from_card(
            &rules,
            self.scope(sender, draft),
            computer,
            current_self.as_ref(),
        );
        // Whoever looks at the shared permissions takes this lock again.
        drop(rules);
        if !can_save {
            return None;
        }
        let grants = &self.grants;
        if !grants.in_a_group() {
            let everywhere = None;
            let always = card::Always { label, everywhere };
            return Some(Offer { always, cutoff });
        }
        // The card then says where each answer counts, or doesn't have it.
        let here = card::always_label(fonso.as_ref(), recipient, Where::ThisComputer)?;
        let everywhere = if can_be_signed {
            let everywhere = self.for_every_computer(sender, recipient, &here);
            timeout_at(cutoff, everywhere).await.ok()?
        } else {
            None
        };
        let label = if everywhere.is_some() { label } else { here };
        let always = card::Always { label, everywhere };
        Some(Offer { always, cutoff })
    }

    /// The asking Fonso by its name, if the name can be read in time.
    async fn fonso(&self, cutoff: Instant) -> Option<Fonso> {
        let names = self.fleet_identity.get()?;
        let name = timeout_at(cutoff, names.name(&self.agent)).await.ok()??;
        Fonso::named(&self.agent, &name)
    }

    /// The answer as a permission for all of the person's computers, if it can be one now.
    async fn for_every_computer(
        &self,
        sender: &Sender,
        recipient: &str,
        local_label: &Said,
    ) -> Option<card::Everywhere> {
        let grants = &self.grants;
        let choice = MailChoice::new(&self.agent, &sender.address, recipient)?;
        let computers = grants.computers_to_offer().await?;
        Some(card::Everywhere {
            grant: grants.offer_emails(&choice, &computers).await?,
            local_label: local_label.clone(),
            choice,
            grants: Arc::clone(grants),
        })
    }
}

/// The card's answer that saves a permission.
pub(super) struct Answer {
    /// What the person's device signed for all of their computers. Without it, the answer
    /// is a rule of this computer.
    pub(super) signed: Option<Signed>,
    /// Says that the answer was applied.
    pub(super) applied: oneshot::Sender<()>,
}

pub(super) struct Signed {
    pub(super) containers: Vec<Value>,
    /// What the card offered for a signature, if it did.
    pub(super) choice: Option<MailChoice>,
}

impl Signed {
    /// The id of the permission on the Permissions page.
    fn permission(&self) -> Option<String> {
        let [container] = &self.containers[..] else {
            return None;
        };
        Some(row_id(container["grant_id"].as_str()?, 0))
    }
}

/// How a reason reads when the answer left no permission behind.
type WithoutOne = fn(Refusal) -> Refusal;

impl Answer {
    /// The email can't be sent, for this reason. A permission that the person's device
    /// signed counts all the same, so it's taken in now and the reply can say so.
    pub(super) async fn without_the_email(
        self,
        context: &Context,
        services: &Services,
        why: Refusal,
        without_one: WithoutOne,
    ) -> Refusal {
        let Some(signed) = self.signed else {
            return without_one(why);
        };
        let Some(rule_save) = context.terminal.rule_save() else {
            return without_one(why);
        };
        let grants = &services.grants;
        let taken = grants.take_in_mail_answer(&signed.containers, signed.choice.as_ref());
        if Box::pin(taken).await == EnclosedMail::Refused {
            return without_one(why);
        }
        rule_save.signed();
        let _ = self.applied.send(());
        Refusal {
            retryable: false,
            ..why
        }
    }
}

/// The reason says nothing about the permission, so it's the same with or without one.
pub(super) fn as_it_is(why: Refusal) -> Refusal {
    why
}

/// Mail's own refusal names why the rule wasn't saved, but the outcome is that
/// it wasn't. Not so for a call without time or a Mail that has to be restarted:
/// both say what to do, whether or not a rule was to be saved.
fn not_saved(why: Refusal) -> Refusal {
    if says_what_to_do(&why) {
        return why;
    }
    Refusal {
        cause: Some(why.code),
        ..Refusal::new("rule_not_saved")
    }
}

fn says_what_to_do(why: &Refusal) -> bool {
    use crate::ability_grants::GuardRefusal;
    matches!(why.code, "expired" | RESTART_NEEDED)
        || [
            GuardRefusal::Deadline,
            GuardRefusal::MailLimited,
            GuardRefusal::MailLimitUnknown { retryable: false },
        ]
        .iter()
        .any(|reason| why.code == reason.code())
}

/// What Mail said when it was asked for its accounts once more.
type Read = Result<Vec<Account>, Refusal>;

/// What the thread that makes the message does before it makes one.
pub(super) struct BeforeMake {
    accounts: oneshot::Sender<Read>,
    saved: oneshot::Receiver<()>,
}

impl BeforeMake {
    /// Read Mail's accounts once more and wait until the rule is saved.
    pub(super) fn wait<A: Adapter, K: Kind>(self, work: &mut Work<A, K>) -> Result<(), Refusal> {
        let accounts = match work.reread_accounts() {
            Err(why) if says_what_to_do(&why) => return Err(why),
            read => read,
        };
        if accounts.is_ok() {
            // Now and not after the save: no rule may be saved for an email that
            // can't be made.
            work.check_can_make()?;
            work.check_time_for_make()?;
        }
        let _ = self.accounts.send(accounts);
        // `Save::run` has the reason when it isn't.
        self.saved
            .blocking_recv()
            .map_err(|_| Refusal::new("rule_not_saved"))
    }
}

/// What the task of the call does meanwhile.
pub(super) struct Save {
    sender: Sender,
    recipients: Vec<String>,
    accounts: oneshot::Receiver<Read>,
    saved: oneshot::Sender<()>,
    answer: Answer,
}

pub(super) enum Saved {
    /// The card's answer asked for no rule.
    NotAsked,
    /// The other thread ended before the save. It has the reason, unless it
    /// panicked. The answer is for a call that tries once more.
    NotReached(Answer),
    Refused(Refusal),
    Done,
}

/// The two sides of one save.
pub(super) fn steps(recipients: &[String], sender: &Sender, answer: Answer) -> (BeforeMake, Save) {
    let (read, accounts) = oneshot::channel();
    let (done, saved) = oneshot::channel();
    let before_make = BeforeMake {
        accounts: read,
        saved,
    };
    let save = Save {
        sender: sender.clone(),
        recipients: recipients.to_vec(),
        accounts,
        saved: done,
        answer,
    };
    (before_make, save)
}

impl Save {
    /// On success `evaluation` relies on the rule, if rules count now, and the other thread goes on
    /// to make the message. A rule that is only saved after `cutoff` would come
    /// too late for that.
    pub(super) async fn run(
        self,
        context: &Arc<Context>,
        services: &Services,
        evaluation: &mut Evaluation,
        cutoff: Instant,
        wait: &super::super::TextWait,
    ) -> Saved {
        let Self {
            sender,
            recipients,
            accounts,
            saved: may_make,
            answer,
        } = self;
        let Ok(accounts) = accounts.await else {
            return Saved::NotReached(answer);
        };
        let scope = SendScope {
            agent_id: &services.agent,
            mail_account_id: &sender.account_id,
            sender: &sender.address,
            recipients: &recipients,
        };
        let mut checked = accounts
            .and_then(|accounts| check_accounts(&sender, &accounts))
            .map_err(|why| (why, not_saved as WithoutOne));
        if checked.is_ok() {
            checked = wait
                .prepare(context, cutoff, true)
                .await
                .map_err(|why| (why, as_it_is as WithoutOne));
        }
        let reservation = match (checked, &answer.signed) {
            (Ok(()), Some(signed)) => {
                accept(context, services, scope, evaluation, cutoff, signed).await
            }
            (Ok(()), None) => Ok(None),
            (Err(why), _) => Err(why),
        };
        let reservation = match reservation {
            Ok(reservation) => reservation,
            Err((why, without_one)) => {
                // The other thread has nothing to wait for, and it holds Mail's signatures.
                drop(may_make);
                let answer = answer.without_the_email(context, services, why, without_one);
                return Saved::Refused(answer.await);
            }
        };
        let Answer { signed, applied } = answer;
        let saved = match &signed {
            None => save(context, services, scope, evaluation, cutoff).await,
            Some(signed) => {
                let result = take_in(context, services, evaluation, signed).await;
                // The rules lock was released after acceptance. The reserved
                // work ends when taking in this choice has reported its result.
                context.native_returned(reservation);
                result
            }
        };
        if let Err(refusal) = saved {
            return Saved::Refused(refusal);
        }
        let _ = applied.send(());
        if signed.is_some() {
            // Taking it in can wait for other programs.
            if let Err(refusal) = still_live(context, cutoff) {
                return Saved::Refused(refusal);
            }
        }
        let _ = may_make.send(());
        Saved::Done
    }
}

fn check_accounts(sender: &Sender, accounts: &[Account]) -> Result<(), Refusal> {
    if !sender.may_have_rule(accounts) {
        return Err(Refusal::new("email_scope_changed"));
    }
    sender.check(accounts)
}

async fn save(
    context: &Arc<Context>,
    services: &Services,
    scope: SendScope<'_>,
    evaluation: &mut Evaluation,
    cutoff: Instant,
) -> Result<(), Refusal> {
    let rule_save = context
        .terminal
        .rule_save()
        .ok_or_else(|| Refusal::new("cancelled"))?;
    let (rules, current_self) = services.lock_rules(context, cutoff).await?;
    let mut refused = None;
    let mut reservation = None;
    let saved = services
        .rules
        .save_from_card(
            rules,
            scope,
            evaluation,
            current_self.as_ref(),
            &services.grants.revoke_drain,
            || {
                // Before the check: a stop that arrives between the two then
                // answers that the rule may be saved, never that it isn't.
                rule_save.begin();
                match reserve_rule(context, cutoff) {
                    Ok(reserved) => {
                        reservation = reserved;
                        true
                    }
                    Err(why) => {
                        refused = Some(Refusal {
                            retryable: false,
                            ..why
                        });
                        false
                    }
                }
            },
        )
        .await;
    let rule = match saved {
        Ok(rule) => {
            rule_save.saved();
            Ok(rule)
        }
        Err(NotSaved::Unconfirmed) => Err(Refusal::new("save_unconfirmed")),
        Err(why) => {
            rule_save.failed();
            Err(why_not(why, refused))
        }
    };
    context.native_returned(reservation);
    let rule = rule?;
    if rule.counts {
        rely_on(evaluation, vec![rule.id]);
    }
    Ok(())
}

/// `refused` is what the call's own last check said.
fn why_not(why: NotSaved, refused: Option<Refusal>) -> Refusal {
    match why {
        NotSaved::Refused(why) => rule_refusal(why),
        NotSaved::Stopped => refused.unwrap_or_else(|| Refusal::new("withdrawn")),
        NotSaved::Failed | NotSaved::Unconfirmed => Refusal::new("rule_not_saved"),
    }
}

/// From here on the email needs one of these permissions. The card's answer counts only while
/// a pause keeps them from counting.
fn rely_on(evaluation: &mut Evaluation, permissions: Vec<String>) {
    let answered = std::mem::replace(&mut evaluation.path, Path::Covered(permissions));
    if let Path::Review(review) = answered {
        evaluation.answered = Some(review);
    }
}

/// Whether the call may still make the message.
fn still_live(context: &Context, cutoff: Instant) -> Result<(), Refusal> {
    context
        .check_before_write()
        .and_then(|()| context.check_pre_make())
        .and_then(|()| check_cutoff(cutoff))
}

/// The checks before a signed permission is taken in, the same as before a save. The review
/// is answered then. A refusal comes with its form for an answer without a permission.
async fn accept(
    context: &Arc<Context>,
    services: &Services,
    scope: SendScope<'_>,
    evaluation: &mut Evaluation,
    cutoff: Instant,
    signed: &Signed,
) -> Result<Option<crate::ability_grants::mail_limit::CommandReservation>, (Refusal, WithoutOne)> {
    let rule_save = context
        .terminal
        .rule_save()
        .ok_or_else(|| (Refusal::new("cancelled"), as_it_is as WithoutOne))?;
    let locked = services.lock_rules(context, cutoff).await;
    let (rules, current_self) = locked.map_err(|why| (why, as_it_is as WithoutOne))?;
    let mut refused = None;
    let mut reservation = None;
    let grants = &services.grants;
    let accepted = Store::accept_signed_from_card(
        rules,
        scope,
        evaluation,
        current_self.as_ref(),
        &grants.revoke_drain,
        signed.permission(),
        || {
            // Before the check, as in `save`.
            rule_save.begin();
            match reserve_rule(context, cutoff) {
                Ok(reserved) => {
                    reservation = reserved;
                    true
                }
                Err(why) => {
                    refused = Some(Refusal {
                        retryable: false,
                        ..why
                    });
                    false
                }
            }
        },
    );
    accepted.map(|()| reservation).map_err(|why| {
        rule_save.failed();
        if why == NotSaved::Failed {
            // The rules of this computer can't be read. What was signed isn't one of them.
            let unsaved: WithoutOne = |_| Refusal::new("rule_not_saved");
            return (Refusal::new("rules_unavailable"), unsaved);
        }
        (why_not(why, refused), as_it_is)
    })
}

fn reserve_rule(
    context: &Context,
    cutoff: Instant,
) -> Result<Option<crate::ability_grants::mail_limit::CommandReservation>, Refusal> {
    #[cfg(all(any(test, ability_fixtures), mail_reviewed))]
    if let Some(before) = &context.test_checks.before_rule_reservation {
        before();
    }
    let reservation = context.reserve_rule(cutoff)?;
    #[cfg(all(any(test, ability_fixtures), mail_reviewed))]
    if let Some(after) = &context.test_checks.after_rule_reservation {
        after();
    }
    Ok(reservation)
}

/// Take in what the person's device signed, in place of saving a rule.
///
/// If it's the right permission but can't count yet, this email goes as after "Send": the
/// person has read it and approved it. `evaluation` then keeps the answered review.
async fn take_in(
    context: &Context,
    services: &Services,
    evaluation: &mut Evaluation,
    signed: &Signed,
) -> Result<(), Refusal> {
    let rule_save = context
        .terminal
        .rule_save()
        .ok_or_else(|| Refusal::new("cancelled"))?;
    let grants = &services.grants;
    let taken = grants.take_in_mail_answer(&signed.containers, signed.choice.as_ref());
    match Box::pin(taken).await {
        EnclosedMail::InForce(ids) => {
            if !ids.is_empty() {
                rule_save.saved();
            }
            rely_on(evaluation, ids);
        }
        EnclosedMail::Later => rule_save.pending(),
        EnclosedMail::Refused => {
            rule_save.failed();
            return Err(Refusal::new("rule_not_saved"));
        }
    }
    Ok(())
}
