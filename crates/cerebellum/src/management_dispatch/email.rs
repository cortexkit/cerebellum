//! Operator settings for Apple Mail sender inventory and durable sending rules.
//!
//! A "Don't allow" for every account that the page lists counts on all of the person's
//! computers, wherever that is possible. "Always allow" does so if the person's device has
//! signed it ([`signed`]). In every other case the page writes a rule of this computer.

mod accounts;
mod params;
mod signed;

use std::sync::Arc;

use serde_json::{json, Map, Value};
use subc_protocol::Frame;
use tokio::{sync::mpsc, time::Instant};

use crate::email_rules::{
    self, Add, ComputerId, DenialCheck, Effect, RecipientScope, Rule, ScopeError,
};
use crate::fleet_permissions::Forbidden;
use crate::{AcceptedBindFacts, ModuleError, Planes, TerminalArbiter};

use self::{
    accounts::Reader,
    params::{AddParams, Params},
};
use super::{ability_access, operator_confirmation};

pub(crate) const SENDERS_LIST: &str = "email_senders.list";
pub(crate) const RULES_ADD: &str = "email_rules.add";
pub(crate) const RULES_PREPARE: &str = "email_rules.prepare";

pub(crate) fn is_operation(method: &str) -> bool {
    matches!(method, SENDERS_LIST | RULES_ADD | RULES_PREPARE)
}

pub(crate) fn advertised() -> bool {
    cfg!(target_os = "macos")
        && crate::ability::app_commands_reviewed(cerebellum_ability::Platform::MacOs)
}

pub(super) async fn handle(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    method: &str,
    request: &Map<String, Value>,
) -> Result<(), ModuleError> {
    let gate =
        TerminalArbiter::current().unwrap_or_else(|| Arc::new(TerminalArbiter::new(frame.clone())));
    let call = Call {
        frame,
        writer,
        facts,
        planes,
        gate,
    };
    let reply = if !ability_access::admits_settings_write(facts) {
        Some(refusal("operator_authority_required"))
    } else {
        let reviewed = advertised();
        #[cfg(test)]
        let reviewed = planes.management.email_fixture.reviewed.unwrap_or(reviewed);
        if reviewed {
            match Params::parse(method, request) {
                Err(reply) => Some(reply),
                Ok(params) => match call.run(params).await {
                    Ok(reply) => Some(reply),
                    Err(Failure::Reply(reply)) => Some(reply),
                    Err(Failure::Stopped) => None,
                },
            }
        } else {
            Some(refusal("route_not_reviewed"))
        }
    };
    if let Some(reply) = reply.filter(|_| call.live()) {
        let h = &frame.header;
        crate::send_tool_response(writer, h.ver, h.channel, h.epoch, h.corr, reply).await?;
    }
    Ok(())
}

/// A request to save a rule that nothing speaks against so far.
struct Checked {
    recipients: RecipientScope,
    computer: ComputerId,
    /// What Mail has at this moment.
    accounts: Vec<accounts::MailAccount>,
    replaced: Option<Rule>,
}

struct Call<'a> {
    frame: &'a Frame,
    writer: &'a mpsc::Sender<Frame>,
    facts: &'a AcceptedBindFacts,
    planes: &'a Planes,
    gate: Arc<TerminalArbiter>,
}

impl Call<'_> {
    fn live(&self) -> bool {
        let h = &self.frame.header;
        !self.gate.gate.stopped() && self.planes.routes.get(h.channel, h.epoch).is_some()
    }

    fn deadline(&self) -> Instant {
        crate::call_context::CALL_DEADLINE
            .try_with(|end| *end)
            .unwrap_or_else(|_| Instant::now())
    }

    async fn read(&self, reader: &mut Reader) -> Result<Vec<accounts::MailAccount>, Failure> {
        if !self.live() {
            return Err(Failure::Stopped);
        }
        let result = reader.read(self.planes, self.deadline()).await;
        if !self.live() {
            return Err(Failure::Stopped);
        }
        result.map_err(Failure::code)
    }

    async fn run(&self, params: Params<'_>) -> Result<Value, Failure> {
        // The page with the senders and the save of a rule can both be on a phone or
        // another computer. Only at this computer the person sees the question that
        // macOS then asks.
        let here = ability_access::desktop_operator(self.facts);
        let mut reader = Reader::which_may_ask(here);
        let params = match params {
            Params::List => {
                let accounts = self.read(&mut reader).await?;
                return Ok(json!({"result": {"accounts": accounts}}));
            }
            Params::Prepare(params) => {
                return Box::pin(self.prepare(&params, &mut reader)).await;
            }
            Params::Add(params) => params,
        };
        if let Some(container) = params.container {
            return Box::pin(self.add_signed(&params, container, &mut reader)).await;
        }
        let Checked {
            recipients,
            computer,
            mut accounts,
            replaced,
        } = self.checked(&params, &mut reader).await?;
        let unblock = replaced.is_some_and(|rule| rule.effect == Effect::Block);
        if params.effect == Effect::Allow || unblock {
            accounts = self.confirmed(&params, unblock, &mut reader).await?;
        }
        let no_from_any_account = params.effect == Effect::Block
            && accounts::names_every_sender(&params.accounts, &accounts);
        if no_from_any_account {
            let shared = self.forbid_everywhere(&params, &recipients);
            if let Some(reply) = Box::pin(shared).await? {
                return Ok(reply);
            }
        }

        // Check the route and gate again inside the store lock, even after a
        // successful read or confirmation. The replacement id is checked there too.
        let store = &self.planes.management.email_rules;
        let rules = store
            .add_for_settings(
                Add {
                    agent_id: params.agent_id,
                    computer: &computer,
                    accounts: &params.accounts,
                    recipients: &recipients,
                    effect: params.effect,
                    replaces: params.replaces,
                },
                || self.live(),
            )
            .await
            .map_err(|error| match error {
                email_rules::AddError::Normal(error) => Failure::from(error),
                email_rules::AddError::SaveUnconfirmed => Failure::unconfirmed(),
            })?;
        if no_from_any_account {
            // Only now, so that there is no moment without either. If this fails, both stand.
            let grants = self.planes.management.agent_grants();
            let ended = grants.end_same_no_of_this_computer(params.agent_id, &recipients);
            ended.await.map_err(|_| Failure::unconfirmed())?;
        }
        Ok(json!({"result": {"rules": rules}}))
    }

    /// Everything that is refused before the person is asked anything. What they could
    /// sign for a rule is refused for the same reasons.
    async fn checked(
        &self,
        params: &AddParams<'_>,
        reader: &mut Reader,
    ) -> Result<Checked, Failure> {
        if !params.valid_account_structure() {
            return Err(Failure::code("accounts_invalid"));
        }
        let recipients = RecipientScope::parse(params.kind, params.value).map_err(|error| {
            Failure::code(match error {
                ScopeError::RecipientsInvalid => "recipients_invalid",
                ScopeError::DomainPublic => "domain_public",
            })
        })?;
        let computer = email_rules::computer_self(self.planes)
            .await
            .map_err(|_| Failure::code("computer_unknown"))?;
        let accounts = self.read(reader).await?;
        accounts::check_reviewed(&params.accounts, &accounts)?;
        let replaced = match params.replaces {
            Some(id) => self.rule_to_replace(params, &recipients, id).await?,
            None => None,
        };
        Ok(Checked {
            recipients,
            computer,
            accounts,
            replaced,
        })
    }

    /// Ask the person. The answer can take minutes, so Mail's accounts are read again.
    async fn confirmed(
        &self,
        params: &AddParams<'_>,
        unblock: bool,
        reader: &mut Reader,
    ) -> Result<Vec<accounts::MailAccount>, Failure> {
        self.confirm(params.agent_id, unblock).await?;
        let accounts = self.read(reader).await?;
        accounts::check_reviewed(&params.accounts, &accounts)?;
        Ok(accounts)
    }

    /// Say this "Don't allow" for every account and on all of the person's computers.
    /// `None` when that can't be done now, or when it has already stopped counting here
    /// again. Then the rule that it replaces is still there, and the "Don't allow" becomes a
    /// rule of this computer in its place.
    async fn forbid_everywhere(
        &self,
        params: &AddParams<'_>,
        recipients: &RecipientScope,
    ) -> Result<Option<Value>, Failure> {
        let grants = self.planes.management.agent_grants();
        // Without the second one nobody could see such a "Don't allow" or take it back.
        if !grants.can_share_a_no() || !crate::permissions::can_offer_a_signature(self.planes).await
        {
            return Ok(None);
        }
        let said = grants
            .forbid_emails(params.agent_id, recipients, || self.live())
            .await;
        let row = match said {
            Forbidden::NotShared => return Ok(None),
            Forbidden::Stopped => return Err(Failure::Stopped),
            // The person's word on this page is newer than whatever ended that one.
            Forbidden::Everywhere(None) => return Ok(None),
            Forbidden::Everywhere(Some(row)) => row,
        };
        // Only now, so that there is no moment without either. If this fails, both stand.
        if let Some(old) = params.replaces {
            #[cfg(test)]
            grants.fleet.let_happen("before a rule is replaced").await;
            let store = &self.planes.management.email_rules;
            let removed = store.remove_replaced(old, &row.deny_id).await;
            if removed.map_err(Failure::after_the_save)?.is_none() {
                return Ok(None);
            }
        }
        if !grants.withdrawn_sends_ended().await {
            return Err(email_rules::Error::HandoffOutstanding.into());
        }
        let row = crate::permissions::describe_shared_deny(&row);
        let row = row.ok_or_else(Failure::unconfirmed)?;
        Ok(Some(json!({"result": {"rules": [row]}})))
    }

    /// Remove a rule that a new one, which counts already, takes the place of.
    async fn remove_old(&self, id: &str, check: DenialCheck) -> Result<(), Failure> {
        let store = &self.planes.management.email_rules;
        let removed = store.revoke_checked(id, check).await;
        removed.map_err(Failure::after_the_save)?;
        Ok(())
    }

    async fn agent_name(&self, agent_id: &str) -> Option<String> {
        let fleet = self.planes.management.ability_fleet_identity()?;
        fleet.name(agent_id).await
    }

    /// `unblock` is true when the save removes a Block rule. That asks for the
    /// same device check Approvals asks before it removes a "Don't allow"
    /// row, naming the rule; otherwise the save asks to widen sending.
    async fn confirm(&self, agent_id: &str, unblock: bool) -> Result<(), Failure> {
        if !self.live() {
            return Err(Failure::Stopped);
        }
        let (summary, daemon_operation) = if unblock {
            (
                crate::permissions::email_rule_unblock_summary(),
                Some(crate::permissions::UNBLOCK),
            )
        } else {
            let name = self.agent_name(agent_id).await;
            // The summary text is provisional. Keep account and recipient data
            // out of the OS confirmation prompt.
            const SUMMARY_PREFIX: &str = "Change Apple Mail sending permissions for ";
            let summary = format!(
                "{SUMMARY_PREFIX}{}",
                name.as_deref().unwrap_or("this Fonso")
            );
            (summary, None)
        };
        match operator_confirmation::confirm_as(
            self.frame,
            self.writer,
            self.facts,
            self.planes,
            RULES_ADD,
            &summary,
            daemon_operation,
        )
        .await
        {
            operator_confirmation::Check::Confirmed => Ok(()),
            operator_confirmation::Check::Refused(reply) => Err(Failure::Reply(reply)),
            operator_confirmation::Check::Stopped => Err(Failure::Stopped),
        }
    }
}

fn refusal(outcome: &str) -> Value {
    if outcome == "automation_permission_required" {
        json!({"outcome": outcome, "message": email_rules::AUTOMATION_PERMISSION_REMEDY})
    } else {
        json!({"outcome": outcome})
    }
}

#[derive(Debug)]
enum Failure {
    Reply(Value),
    Stopped,
}

impl Failure {
    fn code(code: &str) -> Self {
        Self::Reply(refusal(code))
    }

    /// The old rule couldn't be removed, but the new one counts already. So nobody may be
    /// told that nothing happened.
    fn after_the_save(error: email_rules::Error) -> Self {
        match error {
            email_rules::Error::HandoffOutstanding => error.into(),
            _ => Self::unconfirmed(),
        }
    }

    fn unconfirmed() -> Self {
        Self::Reply(json!({
            "outcome":"save_unconfirmed",
            "message":"Mail couldn’t confirm the change. Check Permissions before trying again."
        }))
    }
}

impl From<email_rules::Error> for Failure {
    fn from(error: email_rules::Error) -> Self {
        match error {
            email_rules::Error::Unavailable => Self::code("rules_unavailable"),
            email_rules::Error::RuleUnknown => Self::code("rule_unknown"),
            email_rules::Error::Stopped => Self::Stopped,
            email_rules::Error::HandoffOutstanding => {
                Self::Reply(crate::mail_handoffs::unconfirmed_rule())
            }
        }
    }
}

#[cfg(any(test, app_commands_test_support))]
#[derive(Default)]
pub(crate) struct Fixture {
    #[cfg(test)]
    reviewed: Option<bool>,
    pub(crate) self_id: Option<email_rules::ComputerId>,
    /// What this computer's id is from now on, in place of `self_id`.
    #[cfg(test)]
    pub(crate) self_now: std::sync::Mutex<Option<Option<email_rules::ComputerId>>>,
    #[cfg(test)]
    read: Option<accounts::TestRead>,
}

#[cfg(test)]
pub(crate) mod tests;
