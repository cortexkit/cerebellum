//! Save the rule a person chose on the card that asked about one email.
//!
//! The write itself is `Store::add_locked`, which the Permissions pages use
//! too. This module only decides whether the choice may still become a rule.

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
    /// False while the shared permissions pause: then no rule lets an email go, and this
    /// one goes by the answer to its card.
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
        let refused = |reason| match reason {
            Refusal::RulesUnavailable => NotSaved::Failed,
            reason => NotSaved::Refused(reason),
        };
        let withdrawn = NotSaved::Refused(Refusal::Withdrawn);
        let computer = &evaluation.computer;
        let exact = Exact::new(scope).ok_or(NotSaved::Failed)?;
        rules
            .live_allows(scope, computer, current_self)
            .map_err(refused)?;
        let Path::Review(review) = &evaluation.path else {
            return Err(withdrawn);
        };
        let existing = rules
            .rows
            .as_ref()
            .map_err(|reason| refused(*reason))?
            .iter()
            .find(|row| exact.is(row, computer))
            .map(|row| row.rule_id.clone());
        let pending = rules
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
        if !accepted {
            return Err(withdrawn);
        }
        let live = || drain.ready() && live();
        let counts = !rules.state.shared.paused();
        if let Some(id) = existing {
            return if live() {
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
