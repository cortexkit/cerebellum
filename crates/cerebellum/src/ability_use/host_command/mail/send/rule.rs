//! The card's answer that saves a rule for this sender and recipient, and then
//! sends the email.
//!
//! The rule widens what the agent may do later, so it is saved only when it
//! could also be saved on the Permissions page at that moment. It is saved
//! before the message is made. From then on the send relies on the rule and no
//! longer on the card: whatever ends the rule also stops this email. While the shared
//! permissions pause, no rule lets an email go, so the send still relies on the card.
//!
//! Before that, the call waits until no other one uses Mail's signatures, which
//! can take many seconds. Every check of the save comes after the wait, so a
//! withdrawal, a block or a cancel during it prevents both the rule and the
//! email. The call keeps its turn until the message has its text, so nothing
//! has to be waited for between the save and the message.
//!
//! The thread that has the turn asks Mail and makes the message
//! ([`BeforeMake`]). The task of the call saves the rule meanwhile ([`Save`]).

use std::sync::Arc;

use tokio::{sync::oneshot, time::Instant};

use crate::{
    email_rules::{
        from_card::NotSaved,
        matching::{Evaluation, Path, SendScope},
        ComputerId,
    },
    mail_threads::RESTART_NEEDED,
};

use super::{
    super::{
        authority::check_cutoff, Account, Adapter, Context, Kind, MailDraft, Refusal, Sender, Work,
    },
    card, rule_refusal, Services,
};

pub(super) struct Offer {
    pub(super) label: String,
    /// The answer must come by then. This is earlier than for a card without
    /// the offer, because Mail's accounts are read once more before the save.
    pub(super) cutoff: Instant,
}

impl Services {
    /// Decide whether the card may offer the rule. `None` files the card
    /// without it, so anything unreadable or too slow ends here.
    ///
    /// The caller has a live call to file the card for, which an automation
    /// never has.
    pub(super) async fn offer_rule(
        &self,
        draft: &MailDraft,
        sender: &Sender,
        computer: &ComputerId,
        cutoff: Option<Instant>,
    ) -> Option<Offer> {
        let cutoff = cutoff?;
        let [recipient] = draft.to() else {
            return None;
        };
        if !sender.can_have_rule {
            return None;
        }
        let label = card::always_label(recipient)?;
        let store = &self.management.email_rules;
        let rules = store.lock_commit_rules(cutoff).await.ok()?;
        let current_self = tokio::time::timeout_at(cutoff, self.computer())
            .await
            .ok()?;
        store
            .can_save_from_card(
                &rules,
                self.scope(sender, draft),
                computer,
                current_self.as_ref(),
            )
            .then_some(Offer { label, cutoff })
    }
}

/// Mail's own refusal names why the rule wasn't saved, but the outcome is that
/// it wasn't. Not so for a call without time or a Mail that has to be restarted:
/// both say what to do, whether or not a rule was to be saved.
fn not_saved(why: Refusal) -> Refusal {
    if matches!(why.code, "expired" | RESTART_NEEDED) {
        return why;
    }
    Refusal {
        cause: Some(why.code),
        ..Refusal::new("rule_not_saved")
    }
}

/// What the thread that makes the message does before it makes one.
pub(super) struct BeforeMake {
    accounts: oneshot::Sender<Vec<Account>>,
    saved: oneshot::Receiver<()>,
}

impl BeforeMake {
    /// Read Mail's accounts once more and wait until the rule is saved.
    pub(super) fn wait<A: Adapter, K: Kind>(self, work: &mut Work<A, K>) -> Result<(), Refusal> {
        let accounts = work.reread_accounts().map_err(not_saved)?;
        // Now and not after the save: no rule may be saved for an email that
        // can't be made.
        work.check_can_make()?;
        work.check_time_for_make()?;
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
    accounts: oneshot::Receiver<Vec<Account>>,
    saved: oneshot::Sender<()>,
    /// Says that the card's answer was applied.
    applied: oneshot::Sender<()>,
}

pub(super) enum Saved {
    /// The card's answer asked for no rule.
    NotAsked,
    /// The other thread ended before the save. It has the reason, unless it
    /// panicked. The channel says that the card's answer was applied, for a call
    /// that tries once more.
    NotReached(oneshot::Sender<()>),
    Refused(Refusal),
    Done,
}

/// The two sides of one save.
pub(super) fn steps(
    recipients: &[String],
    sender: &Sender,
    applied: oneshot::Sender<()>,
) -> (BeforeMake, Save) {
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
        applied,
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
    ) -> Saved {
        let Ok(accounts) = self.accounts.await else {
            return Saved::NotReached(self.applied);
        };
        let scope = SendScope {
            agent_id: &services.agent,
            mail_account_id: &self.sender.account_id,
            sender: &self.sender.address,
            recipients: &self.recipients,
        };
        let checked = check_accounts(&self.sender, &accounts);
        let saved = match checked {
            Ok(()) => save(context, services, scope, evaluation, cutoff).await,
            Err(refusal) => Err(refusal),
        };
        if let Err(refusal) = saved {
            return Saved::Refused(refusal);
        }
        let _ = self.applied.send(());
        let _ = self.saved.send(());
        Saved::Done
    }
}

fn check_accounts(sender: &Sender, accounts: &[Account]) -> Result<(), Refusal> {
    if !sender.may_have_rule(accounts) {
        return Err(not_saved(Refusal::new("email_scope_changed")));
    }
    sender.check(accounts).map_err(not_saved)
}

async fn save(
    context: &Arc<Context>,
    services: &Services,
    scope: SendScope<'_>,
    evaluation: &mut Evaluation,
    cutoff: Instant,
) -> Result<(), Refusal> {
    let rule_save = &context.terminal.rule_save;
    let (rules, current_self) = services.lock_rules(context, cutoff).await?;
    let mut refused = None;
    let saved = services
        .management
        .email_rules
        .save_from_card(
            rules,
            scope,
            evaluation,
            current_self.as_ref(),
            &services.management.agent_grants().revoke_drain,
            || {
                // Before the check: a stop that arrives between the two then
                // answers that the rule may be saved, never that it isn't.
                rule_save.begin();
                refused = context
                    .check_before_write()
                    .and_then(|()| context.check_pre_make())
                    .and_then(|()| check_cutoff(cutoff))
                    .err();
                refused.is_none()
            },
        )
        .await;
    let rule = match saved {
        Ok(rule) => rule,
        Err(NotSaved::Unconfirmed) => return Err(Refusal::new("save_unconfirmed")),
        Err(why) => {
            rule_save.failed();
            return Err(match why {
                NotSaved::Refused(why) => rule_refusal(why),
                NotSaved::Stopped => refused.unwrap_or_else(|| Refusal::new("withdrawn")),
                NotSaved::Failed | NotSaved::Unconfirmed => Refusal::new("rule_not_saved"),
            });
        }
    };
    rule_save.saved();
    let source = if rule.created {
        "card_answer"
    } else {
        "already_saved"
    };
    let _ = services.card.rule.set((rule.id.clone(), source));
    if !rule.counts {
        return Ok(());
    }
    let answered = std::mem::replace(&mut evaluation.path, Path::Covered(vec![rule.id]));
    if let Path::Review(review) = answered {
        services.management.email_rules.remove_review(&review).await;
    }
    Ok(())
}
