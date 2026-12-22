//! The card's answer that saves a rule for this sender and recipient, and then
//! sends the email.
//!
//! The rule widens what the agent may do later, so it is saved only when it
//! could also be saved on the Permissions page at that moment. It is saved
//! before the message is made. From then on the send relies on the rule and no
//! longer on the card: whatever ends the rule also stops this email.

use std::sync::Arc;

use tokio::{task::spawn_blocking, time::Instant};

use crate::email_rules::{
    from_card::NotSaved,
    matching::{Evaluation, Path},
    ComputerId,
};

use super::{
    super::{Adapter, Context, MailDraft, Refusal, Sender, Work},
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
/// it wasn't.
fn not_saved(why: Refusal) -> Refusal {
    if why.code == "expired" {
        return why;
    }
    Refusal {
        cause: Some(why.code),
        ..Refusal::new("rule_not_saved")
    }
}

/// Save the rule. On success `evaluation` relies on it, and the caller goes on
/// to make and send the message.
pub(super) async fn save<A: Adapter>(
    context: &Arc<Context>,
    services: &Services,
    mut work: Work<A>,
    sender: &Sender,
    evaluation: &mut Evaluation,
    cutoff: Instant,
) -> Result<Work<A>, Refusal> {
    let read_context = Arc::clone(context);
    let (work, accounts) = spawn_blocking(move || {
        let accounts = read_context
            .check_before_write()
            .and_then(|()| work.reread_accounts().map_err(not_saved));
        (work, accounts)
    })
    .await
    .map_err(|_| Refusal::new("rule_not_saved"))?;
    let accounts = accounts?;
    if !sender.may_have_rule(&accounts) {
        return Err(not_saved(Refusal::new("email_scope_changed")));
    }
    sender.check(&accounts).map_err(not_saved)?;

    let rule_save = &context.terminal.rule_save;
    let (rules, current_self) = services.lock_rules(context, cutoff).await?;
    let mut refused = None;
    let saved = services
        .management
        .email_rules
        .save_from_card(
            rules,
            services.scope(sender, &work.draft),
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
    let _ = services.card_rule.set((rule.id.clone(), source));
    let answered = std::mem::replace(&mut evaluation.path, Path::Covered(vec![rule.id]));
    if let Path::Review(review) = answered {
        services.management.email_rules.remove_review(&review).await;
    }
    Ok(work)
}
