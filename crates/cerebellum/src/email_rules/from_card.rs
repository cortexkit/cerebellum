//! Save the rule a person chose on the card that asked about one email.
//!
//! The write itself is `Store::add_locked`, which the Permissions pages use
//! too. This module only decides whether the choice may still become a rule.
//! A choice that the person's device signed for all of their computers goes
//! through the same checks, and then `fleet_permissions` saves it.

use cerebellum_ability::app_command::address_eq;

use super::{
    matching::{CommitRules, Evaluation, Path, Refusal, ReviewState, SendScope},
    settle, Add, AddError, ComputerId, Effect, Error, RecipientScope, ReviewedAccount, Rule, Store,
};
use crate::grant_revokes::FirstDrain;

#[derive(Debug)]
pub(crate) struct SavedRule {
    pub(crate) id: String,
    /// False when the same rule was there already.
    pub(crate) created: bool,
    /// False while the shared records pause: no permission lets an email go then, not even
    /// one of this computer. So the answer itself has to.
    pub(crate) counts: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotSaved {
    /// The choice may not become a rule any more. Nothing was written.
    Refused(Refusal),
    /// The caller's own last check failed. Nothing was written.
    Stopped,
    /// The write failed and the rule isn't there.
    Failed,
    /// The write failed so late that the rule may be there.
    Unconfirmed,
}

/// The rule for exactly the sender and the one recipient of an email.
struct Exact<'a> {
    scope: SendScope<'a>,
    recipient: &'a str,
    recipients: RecipientScope,
}

impl<'a> Exact<'a> {
    fn new(scope: SendScope<'a>) -> Option<Self> {
        let [recipient] = scope.recipients else {
            return None;
        };
        let recipients = RecipientScope::parse("exact", Some(recipient)).ok()?;
        Some(Self {
            scope,
            recipient,
            recipients,
        })
    }

    fn account(&self) -> ReviewedAccount {
        ReviewedAccount {
            mail_account_id: self.scope.mail_account_id.into(),
            addresses: vec![self.scope.sender.into()],
        }
    }

    fn is(&self, row: &Rule, computer: &ComputerId) -> bool {
        row.effect == Effect::Allow
            && row.agent_id == self.scope.agent_id
            && row.computer == *computer
            && row.account.mail_account_id == self.scope.mail_account_id
            && matches!(&row.from[..], [from] if address_eq(from, self.scope.sender))
            && matches!(&row.recipients, RecipientScope::Exact { value }
                if address_eq(value, self.recipient))
    }
}

impl CommitRules<'_> {
    /// Accept the card's answer if the choice may still become a permission, and mark the
    /// review as answered. Nothing is saved here.
    fn accept(
        &self,
        scope: SendScope<'_>,
        evaluation: &Evaluation,
        current_self: Option<&ComputerId>,
        drain: &FirstDrain,
    ) -> Result<(), NotSaved> {
        let withdrawn = NotSaved::Refused(Refusal::Withdrawn);
        let computer = &evaluation.computer;
        self.live_allows(scope, computer, current_self)
            .map_err(refused)?;
        let Path::Review(review) = &evaluation.path else {
            return Err(withdrawn);
        };
        let pending = self
            .pending_review(scope, computer, review.id())
            .map_err(refused)?;
        if !review.belongs_to(pending) || !drain.ready() {
            return Err(withdrawn);
        }
        // Saving a rule withdraws the open reviews of its account. This one
        // has its answer, so it must not be among them.
        let accepted = pending.state.send_if_modified(|state| {
            let open = *state == ReviewState::Open;
            if open {
                *state = ReviewState::Approved;
            }
            open
        });
        accepted.then_some(()).ok_or(withdrawn)
    }
}

fn refused(reason: Refusal) -> NotSaved {
    match reason {
        Refusal::RulesUnavailable => NotSaved::Failed,
        reason => NotSaved::Refused(reason),
    }
}

impl Store {
    /// Whether a rule for this email could be saved now. The answer comes
    /// minutes later, so [`Self::save_from_card`] checks everything again.
    pub(crate) fn can_save_from_card(
        &self,
        rules: &CommitRules<'_>,
        scope: SendScope<'_>,
        expected: &ComputerId,
        current_self: Option<&ComputerId>,
    ) -> bool {
        Exact::new(scope).is_some()
            && rules.live_allows(scope, expected, current_self).is_ok()
            && self.storage.writable()
    }

    /// Accept the card's answer and save no rule: the person's device signed the choice,
    /// and the signed permission is taken in next. That step takes the lock of these rules
    /// itself, so they are released here. What is withdrawn or forbidden from then on
    /// stops the email in the checks before the send.
    ///
    /// `permission` is the id that the signed one will have on the Permissions page. If it
    /// can't count yet, the approval lets this email go, until the person takes the
    /// permission back. That is noted here and not once it was taken in, so that no removal
    /// can come in between.
    ///
    /// `live` is the caller's last check, as for [`Self::save_from_card`].
    pub(crate) fn accept_signed_from_card(
        mut rules: CommitRules<'_>,
        scope: SendScope<'_>,
        evaluation: &Evaluation,
        current_self: Option<&ComputerId>,
        drain: &FirstDrain,
        permission: Option<String>,
        live: impl FnOnce() -> bool,
    ) -> Result<(), NotSaved> {
        rules.accept(scope, evaluation, current_self, drain)?;
        if let (Path::Review(review), Some(permission)) = (&evaluation.path, permission) {
            rules.state.tie(review.id(), permission);
        }
        live().then_some(()).ok_or(NotSaved::Stopped)
    }

    /// Save the rule and accept the card's answer in the same lock hold.
    ///
    /// `live` is the caller's last check. It runs when everything else has
    /// passed, right before the write. A withdrawal that lands during the
    /// write finds the rule saved, and the checks before the send refuse.
    pub(crate) async fn save_from_card(
        &self,
        mut rules: CommitRules<'_>,
        scope: SendScope<'_>,
        evaluation: &Evaluation,
        current_self: Option<&ComputerId>,
        drain: &FirstDrain,
        live: impl FnOnce() -> bool,
    ) -> Result<SavedRule, NotSaved> {
        let computer = &evaluation.computer;
        let exact = Exact::new(scope).ok_or(NotSaved::Failed)?;
        rules.accept(scope, evaluation, current_self, drain)?;
        let existing = rules
            .rows
            .as_ref()
            .map_err(|reason| refused(*reason))?
            .iter()
            .find(|row| exact.is(row, computer))
            .map(|row| row.rule_id.clone());
        let live = || drain.ready() && live();
        let counts = !rules.state.shared.paused();
        let tie = |state: &mut super::State, id: &str| {
            // Also if the rule counts now: a pause can begin before the email leaves.
            if let Path::Review(review) = &evaluation.path {
                state.tie(review.id(), id.to_owned());
            }
        };
        if let Some(id) = existing {
            return if live() {
                tie(&mut rules.state, &id);
                Ok(SavedRule {
                    id,
                    created: false,
                    counts,
                })
            } else {
                Err(NotSaved::Stopped)
            };
        }
        let saved = self.add_locked(
            &mut rules.state,
            Add {
                agent_id: scope.agent_id,
                computer,
                accounts: &[exact.account()],
                recipients: &exact.recipients,
                effect: Effect::Allow,
                replaces: None,
            },
            live,
        );
        if let Ok(([rule], _)) = saved.as_ref().map(|(created, drain)| (&created[..], drain)) {
            tie(&mut rules.state, &rule.rule_id);
        }
        drop(rules);
        let (created, handoffs) = saved.map_err(|error| match error {
            AddError::Normal(Error::Stopped) => NotSaved::Stopped,
            AddError::Normal(_) => NotSaved::Failed,
            AddError::SaveUnconfirmed => NotSaved::Unconfirmed,
        })?;
        settle(handoffs).await.map_err(|_| NotSaved::Unconfirmed)?;
        let [rule] = &created[..] else {
            return Err(NotSaved::Unconfirmed);
        };
        Ok(SavedRule {
            id: rule.rule_id.clone(),
            created: true,
            counts,
        })
    }
}
