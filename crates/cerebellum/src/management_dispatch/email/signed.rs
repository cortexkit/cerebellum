//! "Always allow" on the Permissions page for all of the person's computers: what their
//! device can sign, and the signed permission when it comes back.
//!
//! The signature takes the place of the question that the save of a rule of this computer
//! asks. It says yes to one thing only, though: what stands in the record.

use serde_json::{json, Value};

use crate::email_rules::{self, DenialCheck, Effect, RecipientScope, Rule};
use crate::fleet_permissions::{MailChoice, NotTaken, Signed};
use crate::permissions;

use super::super::ability_access::invalid;
use super::accounts::Reader;
use super::params::{AddParams, CONTAINER_FIELD};
use super::{Call, Failure};

/// Another computer is there, but this rule can't count on it.
const STAYS_HERE: &str = "stays_here";
/// There is no other computer.
const THIS_COMPUTER_ONLY: &str = "this_computer_only";

const CHANGED: &str =
    "This isn't what you signed any more. Read it again and confirm it once more.";
const SIGNER_UNKNOWN: &str =
    "This computer doesn't know the device yet that you confirmed with. Try again in a moment.";
const CATCHING_UP: &str =
    "This computer is still catching up with your other computers. Try again in a moment.";

fn choice(params: &AddParams<'_>, recipients: &RecipientScope) -> Option<MailChoice> {
    let accounts = params.accounts.iter();
    let senders = accounts.flat_map(|account| &account.addresses);
    MailChoice::from_each(params.agent_id, senders.map(String::as_str), recipients)
}

fn nothing_to_sign(reason: &str) -> Value {
    json!({"result": {"records": [], "reason": reason}})
}

impl Call<'_> {
    /// What the person can sign, so that this rule counts on all of their computers.
    /// Nothing is stored, and nobody is asked.
    pub(super) async fn prepare(
        &self,
        params: &AddParams<'_>,
        reader: &mut Reader,
    ) -> Result<Value, Failure> {
        let checked = self.checked(params, reader).await?;
        let grants = self.planes.management.agent_grants();
        if !grants.in_a_group() {
            return Ok(nothing_to_sign(THIS_COMPUTER_ONLY));
        }
        // An older Approvals couldn't hand the signed permission on to the other computers.
        let choice = choice(params, &checked.recipients);
        let (Some(choice), true) = (
            choice,
            permissions::can_offer_a_signature(self.planes).await,
        ) else {
            return Ok(nothing_to_sign(STAYS_HERE));
        };
        let name = self.agent_name(params.agent_id).await;
        let offer = grants.prepare_emails(&choice, name).await;
        Ok(offer.map_or_else(
            || nothing_to_sign(STAYS_HERE),
            |offer| json!({"result": offer}),
        ))
    }

    /// The rule that an edit replaces. The request with a signed permission can come a
    /// second time, because its answer got lost. The old rule is gone then, and nothing
    /// is left to replace. A "Don't allow" that isn't a rule of the page can never be
    /// replaced, so it's an unknown rule also then.
    pub(super) async fn rule_to_replace(
        &self,
        params: &AddParams<'_>,
        recipients: &RecipientScope,
        id: &str,
    ) -> Result<Option<Rule>, Failure> {
        let store = &self.planes.management.email_rules;
        let missing = match store.rule_to_replace(params.agent_id, id).await {
            Ok(rule) => return Ok(Some(rule)),
            Err(error) => error,
        };
        if let (email_rules::Error::RuleUnknown, Some(container)) = (missing, params.container) {
            let grants = self.planes.management.agent_grants();
            let choice = choice(params, recipients).filter(|_| email_rules::is_rule_id(id));
            if let Some(choice) = choice {
                if let Ok(signed) = Signed::read(container, Some(&choice)) {
                    if grants.given_by(&signed, &choice).await.is_some() {
                        return Ok(None);
                    }
                }
            }
        }
        Err(missing.into())
    }

    /// Take in the permission that the person's device signed, and then remove the rules
    /// of this computer that it takes the place of.
    pub(super) async fn add_signed(
        &self,
        params: &AddParams<'_>,
        container: &str,
        reader: &mut Reader,
    ) -> Result<Value, Failure> {
        let checked = self.checked(params, reader).await?;
        let choice = choice(params, &checked.recipients);
        let signed = Signed::read(container, choice.as_ref())?;
        // It was compared with the choice, so there is one.
        let choice = choice.ok_or(NotTaken::Changed)?;
        // If the rules can't be read, this is found out before anything is written.
        let store = &self.planes.management.email_rules;
        let mut old = store.list(Some(params.agent_id)).await?;
        old.retain(|rule| {
            rule.effect == Effect::Allow
                && rule.computer == checked.computer
                && rule.is_within(&params.accounts, &checked.recipients)
        });

        if let Some(no) = &checked.replaced {
            // The person has signed a yes to exactly what they had said no to before.
            // Everything else that this "Don't allow" refuses isn't in the record, and one
            // that is newer than the record can't be what they meant. So then they are
            // asked.
            let taken_back = signed.is_newer_than(no.created_at)
                && no.is_within(&params.accounts, &checked.recipients);
            if no.effect == Effect::Block && !taken_back {
                self.confirmed(params, true, reader).await?;
            }
        }
        let grants = self.planes.management.agent_grants();
        grants
            .take_in_emails(&signed, &choice, || self.live())
            .await?;

        // Only now, so that there is no moment without either. If this fails, the new one
        // stays, and the same request again finishes the rest.
        let mut removed = Ok(());
        let is_old = |id: &&str| old.iter().any(|rule| rule.rule_id == *id);
        if let Some(id) = params.replaces.filter(|id| !is_old(id)) {
            removed = self.remove_old(id, DenialCheck::Device).await;
        }
        for rule in &old {
            let next = store.revoke_checked(&rule.rule_id, DenialCheck::Absent);
            match next.await {
                // An email that this rule let go is allowed by the new one as well, so
                // nobody has to know whether Mail still has it in hand.
                Ok(_) | Err(email_rules::Error::HandoffOutstanding) => {}
                Err(_) => removed = removed.and(Err(Failure::unconfirmed())),
            }
        }
        removed?;
        let given = grants.given_by(&signed, &choice).await;
        let (allows, listed) = given.ok_or_else(Failure::unconfirmed)?;
        let rules = allows.iter();
        let rules: Vec<_> = rules
            .map(|allow| permissions::describe_listed_allow(allow, &listed))
            .collect();
        Ok(json!({"result": {"rules": rules}}))
    }
}

impl From<NotTaken> for Failure {
    fn from(why: NotTaken) -> Self {
        let again_later = |code: &str, message: &str| {
            Self::Reply(json!({"outcome": code, "message": message, "retryable": true}))
        };
        match why {
            NotTaken::Changed => {
                Self::Reply(json!({"outcome": "grant_changed", "message": CHANGED}))
            }
            NotTaken::Invalid => Self::Reply(invalid(CONTAINER_FIELD, "invalid_value")),
            // As for a rule of this computer.
            NotTaken::NoSuchFonso => Self::code("rules_unavailable"),
            NotTaken::SignerUnknown => again_later("signer_unknown", SIGNER_UNKNOWN),
            NotTaken::CatchingUp => again_later("resync_pending", CATCHING_UP),
            NotTaken::Full(message) => again_later("state_full", message),
            NotTaken::StoreUnavailable(message) => again_later("store_unavailable", message),
            NotTaken::Stopped => Self::Stopped,
        }
    }
}
