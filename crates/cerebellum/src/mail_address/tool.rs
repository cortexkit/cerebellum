//! `mail_address_new`: an automation asks whether new mail arrived for the
//! address the person gave its Fonso.
//!
//! The person's permission for the ability is all the tool needs. Without one it
//! answers `mail_address_off` and never a missing-permission code, because
//! Automations would react to such a code by switching the automation off and
//! asking the person for a permission.

use std::sync::Arc;

use cerebellum_ability::{
    package::{mail_address_texts::NEW_MAIL_TOOL, MAIL_ADDRESS},
    tokens::Platform,
};
use cerebellum_core::activity::Place;
use serde_json::{json, Value};
use subc_protocol::{
    call_mode::CallMode,
    manifest::{ExecutionMode, Tool},
    ErrorBody, Frame,
};
use tokio::{
    sync::mpsc,
    time::{Duration, Instant},
};

use crate::{
    ability::{self, host_builtin, host_builtin_reviewed},
    ability_catalog::{lookup, reconcile::retryable_error},
    ability_grants::{
        mail_limit, turn_on::AbilityVersion, GuardRefusal, InvocationGuard, StoreError,
    },
    ability_runtime::{refusal, Failure},
    ability_use::{self, KeptGrant},
    AcceptedBindFacts, ModuleError, Planes, TerminalArbiter,
};

use super::{
    cursor::GrantDigest,
    notice::{self, NewMail},
    reads::{Limits, ReadError, Reader},
    SourceError,
};

pub(crate) const NAME: &str = "mail_address_new";
/// Tells other modules, such as Automations, that this one serves the tool.
const CAPABILITY: &str = "cap-mail-address/v1";
const MAX_CURSOR_BYTES: usize = 16 * 1024;
const CALL_LIMIT: Duration = Duration::from_millis(crate::budgets::MAIL_ADDRESS_NEW_ENVELOPE_MS);

/// A build serves the tool exactly when it offers the ability.
pub(crate) fn served(platform: Platform) -> bool {
    host_builtin(MAIL_ADDRESS).is_some_and(|builtin| host_builtin_reviewed(builtin, platform))
}

/// The daemon manifest and the catalog row are both made from this, so they
/// carry the same description.
pub(crate) fn definition() -> Tool {
    Tool {
        name: NAME.into(),
        description: Some(NEW_MAIL_TOOL.into()),
        execution_mode: ExecutionMode::Pure,
        schema: json!({
            "type": "object",
            "properties": {"cursor": {"type": "string", "maxLength": MAX_CURSOR_BYTES}},
            "additionalProperties": false
        }),
    }
}

/// The tool's row in the daemon manifest.
pub(crate) fn declared(platform: Platform) -> Option<Tool> {
    served(platform).then(definition)
}

pub(crate) fn capability(platform: Platform) -> Option<String> {
    served(platform).then(|| CAPABILITY.into())
}

/// The Fonso an automation's route acts for. None on any other route, even one
/// on which `ability_use` would find a Fonso.
fn agent(facts: &AcceptedBindFacts) -> Option<&str> {
    let automation = facts.call_mode == CallMode::Flow
        && facts.flow_id.is_some()
        && crate::tool_dispatch::flow_parent_refusal(facts).is_none();
    automation.then(|| ability_use::agent(facts)).flatten()
}

/// The answer to a route that may not call this tool. Ask before a call reads a
/// permission, starts a call record or replays one. The route's call mode is
/// checked separately, from the catalog row, and before this.
pub(crate) fn route_refusal(
    name: Option<&str>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
) -> Option<Value> {
    (name == Some(NAME)
        && served(planes.management.abilities.abilities.platform)
        && agent(facts).is_none())
    .then(|| json!({"outcome": "ability_agent_required"}))
}

pub(crate) async fn handle(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    arguments: Option<&Value>,
) -> Result<(), ModuleError> {
    let h = &frame.header;
    let started = Instant::now();
    let request_deadline = crate::call_context::CALL_DEADLINE.try_with(|end| *end).ok();
    let began_ms = crate::wall_clock_ms();
    #[cfg(test)]
    let began_ms = planes
        .management
        .abilities
        .ability_access_fixture
        .mail_notice_clock_ms
        .as_ref()
        .map_or(began_ms, |clock| {
            clock.load(std::sync::atomic::Ordering::Relaxed)
        });
    let call = Call {
        frame,
        facts,
        planes,
        gate: TerminalArbiter::current()
            .unwrap_or_else(|| Arc::new(TerminalArbiter::new(frame.clone()))),
        started,
        deadline: request_deadline.unwrap_or(started + CALL_LIMIT),
        began_second: (began_ms / 1_000).try_into().unwrap_or(i64::MAX),
    };
    let mut permission = None;
    let mut admission = None;
    let result = call.run(arguments, &mut permission, &mut admission).await;
    let ready = Instant::now();
    if let Some(permission) = &permission {
        permission.end(if result.is_ok() { "ok" } else { "refused" });
    }
    #[cfg(test)]
    if let Some(hook) = &planes
        .management
        .abilities
        .ability_access_fixture
        .audit_written
    {
        hook();
    }
    if call.gate.gate.stopped() || planes.routes.get(h.channel, h.epoch).is_none() {
        if admission.is_some() {
            record(planes, facts, &Err(Failure::Stopped));
        }
        return Ok(());
    }
    // The address, the count and the cursor don't leave without the permission.
    // Kept with a refusal too: once the permission changes, a resend of any
    // reply that was given under it answers that the address is off.
    let kept = permission
        .as_ref()
        .map(|permission| KeptGrant::new(MAIL_ADDRESS, permission.stamp()));
    let key = crate::call_context::current_call_key();
    if let (Some(kept), Some(key)) = (&kept, &key) {
        planes.calls.bind_ability_grant(
            crate::journal::call_records::principal_label(facts.principal.as_ref()),
            key.clone(),
            kept.clone(),
        );
    }
    let activity = if admission.is_some() {
        let (outcome, count) = reading_outcome(&result);
        Some(ability_use::release::mail::Activity::new(
            &planes.activity,
            ability::activity::who(facts),
            NAME,
            Place::ability(MAIL_ADDRESS),
            outcome,
            count,
        ))
    } else {
        record(planes, facts, &result);
        None
    };
    let mut wire_error = None;
    let reply = match result {
        Ok(new) => serde_json::to_value(new).map_err(ModuleError::Json)?,
        Err(Failure::Reply(reply)) => reply,
        Err(Failure::Stopped) => return Ok(()),
        Err(Failure::CommitInProgress) if admission.is_some() => {
            wire_error = Some(retryable_error());
            Value::Null
        }
        Err(Failure::CommitInProgress) => {
            return crate::tool_provider::send_error(
                retryable_error(),
                (h.ver, h.channel, h.epoch, h.corr),
                writer,
            )
            .await;
        }
    };
    let address = (h.ver, h.channel, h.epoch, h.corr);
    if let Some(mail) = admission {
        use ability_use::release::mail;
        let recorded = mail.recorded();
        let policy = mail::Policy::notice().preserves_refusal(&reply);
        let store = planes
            .management
            .abilities
            .ability_grants
            .as_ref()
            .expect("admitted Mail store");
        let record = key.map(|key| {
            (
                Arc::clone(&planes.calls),
                (
                    crate::journal::call_records::principal_label(facts.principal.as_ref()),
                    key,
                ),
            )
        });
        if let Some((calls, key)) = &record {
            calls.bind_mail_reply_policy(key, &recorded, policy.clone());
        }
        let frame = match wire_error {
            Some(error) => mail::error_frame(address, error)?,
            None => crate::tool_response_frame(h.ver, h.channel, h.epoch, h.corr, reply)?,
        };
        return Box::pin(
            crate::egress::StoredReply {
                frame,
                check: crate::egress::Disclosure::Mail(Box::new(mail::Delivery {
                    store: Arc::clone(store),
                    call: recorded,
                    cutoff: mail::cutoff(ready, request_deadline, false),
                    policy,
                    grant: permission
                        .as_ref()
                        .map(|guard| (MAIL_ADDRESS.into(), guard.stamp())),
                    grant_precheck: None,
                    record,
                    activity,
                    admission: Some(mail),
                    replay: None,
                    content_v1: mail::content_v1(),
                })),
            }
            .send(writer, planes),
        )
        .await;
    }
    send(planes, facts, writer, address, reply, kept, key).await
}

/// Send the reply, or that the address is off if the permission it was found
/// under has ended by the time the reply enters the connection's queue.
/// Refusals are fixed texts and need no such check.
pub(crate) async fn send(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    writer: &mpsc::Sender<Frame>,
    address: (u8, u16, u32, u64),
    reply: Value,
    kept: Option<KeptGrant>,
    key: Option<String>,
) -> Result<(), ModuleError> {
    let Some(kept) = kept.filter(|_| reply.get("outcome").is_none()) else {
        let (ver, channel, epoch, corr) = address;
        return crate::send_tool_response(writer, ver, channel, epoch, corr, reply).await;
    };
    let Failure::Reply(refusal) = off() else {
        unreachable!("an address that is off is a reply")
    };
    let principal = crate::journal::call_records::principal_label(facts.principal.as_ref());
    let record = key.map(|key| (principal, key));
    let send = |reply: crate::egress::StoredReply| -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), ModuleError>> + Send + '_>,
    > { Box::pin(reply.send(writer, planes)) };
    ability_use::release::send_or(
        ability_use::release::Services {
            grants: planes.management.abilities.ability_grants.as_ref(),
            send: &send,
        },
        facts,
        writer,
        address,
        reply,
        refusal,
        kept,
        record,
    )
    .await
}

/// What a resend with the call key of a finished check gets from its held
/// reply. `None` when that reply may not leave again.
///
/// A count, a cursor and the address leave only while the permission they were
/// found under is still in force. A successful reply doesn't name its ability,
/// so without a kept grant nothing says which permission that was.
pub(crate) fn replay(
    planes: &Planes,
    agent: &str,
    held: &Value,
    kept: Option<&KeptGrant>,
) -> Result<Option<Value>, ErrorBody> {
    let result = held.get("structuredContent").unwrap_or(held);
    let refusal = match kept.map(|kept| kept.still_covers(planes.ability_lookup(), agent)) {
        None if result.get("outcome").is_none() => return Ok(None),
        None | Some(Ok(true)) => return Ok(Some(result.clone())),
        Some(Ok(false)) => off(),
        Some(Err(error)) => error.into(),
    };
    ability_use::replay_refusal(refusal).map(Some)
}

struct Call<'a> {
    frame: &'a Frame,
    facts: &'a AcceptedBindFacts,
    planes: &'a Planes,
    gate: Arc<TerminalArbiter>,
    started: Instant,
    deadline: Instant,
    /// By this computer's clock, which mail's received times are compared with.
    began_second: i64,
}

impl Call<'_> {
    /// Sets `permission` once Mail is about to be asked under it. Whatever the
    /// check finds may leave only while that permission is still live.
    async fn run(
        &self,
        arguments: Option<&Value>,
        permission: &mut Option<Arc<InvocationGuard>>,
        admission: &mut Option<Arc<mail_limit::AdmittedCall>>,
    ) -> Result<NewMail, Failure> {
        let agent = agent(self.facts).ok_or_else(|| refusal("ability_agent_required"))?;
        let cursor = cursor(arguments)?;
        let guard = self.permission(agent, admission).await?;
        let Some(worker) = self.planes.mail_address.as_ref() else {
            return Err(refusal("internal_error"));
        };
        let address = guard.reach().mail_address().map_err(|_| off())?;
        *permission = Some(Arc::clone(&guard));
        let reader = Reader {
            worker,
            guard: Some(&guard),
            address,
            grant: GrantDigest::new(guard.agent_id(), address, guard.granted_at_ms()),
            call_end: Some(self.deadline.into_std()),
            limits: Limits::of_a_check(),
        };
        // Dropping the check also gives up its place in front of Mail, so an
        // ended call or a permission taken away never starts another question.
        let refusal = guard.wait_for_refusal();
        tokio::pin!(refusal);
        let result = tokio::select! {
            biased;
            _ = self.gate.watch_reply() => return Err(Failure::Stopped),
            reason = &mut refusal => return Err(ended(reason)),
            result = notice::check(&reader, cursor, self.began_second) => result,
        };
        if let Err(ReadError::Guard(reason)) = result {
            return Err(ended(reason));
        }
        result.map_err(|error| Failure::Reply(error.reply()))
    }

    async fn permission(
        &self,
        agent: &str,
        admission: &mut Option<Arc<mail_limit::AdmittedCall>>,
    ) -> Result<Arc<InvocationGuard>, Failure> {
        let store = self
            .planes
            .management
            .abilities
            .ability_grants
            .as_ref()
            .ok_or(StoreError::DataHomeUnavailable)?;
        let found = lookup::find(
            self.planes.catalog.as_deref(),
            &self.planes.management.abilities,
            MAIL_ADDRESS,
        )
        .available()
        .ok_or_else(|| refusal("internal_error"))?;
        let version = AbilityVersion::from_package(found.package());
        let cutoff = mail_limit::hold_cutoff(self.started, Some(self.deadline));
        let mail = tokio::select! {
            biased;
            _ = self.gate.watch_reply() => return Err(Failure::Stopped),
            mail = store.admit_mail(agent, cutoff) => mail.map_err(ended)?,
        };
        if let Some(key) = crate::call_context::current_call_key() {
            self.planes.calls.bind_mail_admission(
                crate::journal::call_records::principal_label(self.facts.principal.as_ref()),
                key,
                mail.recorded(),
            );
        }
        *admission = Some(Arc::clone(&mail));
        let current = store.snapshot(agent, MAIL_ADDRESS)?;
        let row = current
            .row
            .filter(|row| row.covers(&version.reach, version.acts))
            .ok_or_else(off)?;
        let h = &self.frame.header;
        let guard = InvocationGuard::bind_call(
            store,
            &row,
            current.stamp,
            version,
            Some(self.deadline),
            self.planes.cancellations.get((h.channel, h.epoch, h.corr)),
            Some(mail),
        )
        .await
        .map_err(ended)?;
        crate::grant_enforcement::track_invocation(&guard);
        Ok(guard)
    }
}

fn off() -> Failure {
    refusal("mail_address_off")
}

/// Why a check can't go on, as this tool says it.
fn ended(reason: GuardRefusal) -> Failure {
    if reason.code() == GuardRefusal::GrantChanged.code() {
        off()
    } else if reason == GuardRefusal::Deadline {
        Failure::Reply(SourceError::Deadline.reply())
    } else {
        reason.into()
    }
}

/// The cursor text, or a refusal that repeats nothing of what was sent.
fn cursor(arguments: Option<&Value>) -> Result<Option<&str>, Failure> {
    let read = || {
        let arguments = arguments?.as_object()?;
        match (arguments.len(), arguments.get("cursor")) {
            (0, None) => Some(None),
            (1, Some(Value::String(cursor))) if cursor.len() <= MAX_CURSOR_BYTES => {
                Some(Some(cursor.as_str()))
            }
            _ => None,
        }
    };
    read().ok_or_else(|| Failure::Reply(ability::args_invalid()))
}

fn record(planes: &Planes, facts: &AcceptedBindFacts, result: &Result<NewMail, Failure>) {
    let (outcome, count) = reading_outcome(result);
    ability::activity::note(
        &planes.activity,
        facts,
        NAME,
        Place::ability(MAIL_ADDRESS),
        outcome,
        count,
    );
}

fn reading_outcome(result: &Result<NewMail, Failure>) -> (&str, Option<usize>) {
    let outcome = match result {
        Ok(_) => "ok",
        Err(Failure::Reply(reply)) => reply["outcome"].as_str().expect("typed refusal"),
        Err(Failure::CommitInProgress) => "unavailable",
        Err(Failure::Stopped) => "stopped",
    };
    let count = result
        .as_ref()
        .ok()
        .and_then(|new| usize::try_from(new.count).ok());
    (outcome, count)
}
