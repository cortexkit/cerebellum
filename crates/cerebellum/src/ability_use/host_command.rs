//! Owns the guarded worker and audit lifetime for work the host does itself:
//! an application command, or a change to Calendar, Reminders or Contacts.

use std::{
    future::Future,
    sync::{Arc, OnceLock},
};

use cerebellum_ability::{app_command::CommandArgs, package::CheckedCommand};
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::{ability_grants::InvocationGuard, call_context, CancelHandle, TerminalArbiter};

use super::{audit_identity, refusal, Audit, Call, Failure};

#[cfg(any(mail_command_worker, test, organizer_changes_reviewed))]
pub(super) mod bind;
#[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
pub(crate) mod mail;
#[cfg(any(mail_command_worker, test, organizer_changes_reviewed))]
pub(crate) mod preview_card;

// Spawned tasks do not inherit task-locals. Pass the original arbiter so the
// worker marks the dispatch witness that the keyed call record observes.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "Mail events run only on macOS")
)]
pub(crate) struct Context {
    pub(crate) key: Option<String>,
    pub(crate) deadline: Option<Instant>,
    pub(crate) route: Option<Arc<cerebellum_core::dispatch::InFlightGuard>>,
    pub(crate) cancel: Option<CancelHandle>,
    pub(crate) request: (u16, u32, u64),
    pub(crate) terminal: Arc<TerminalArbiter>,
    pub(crate) guard: Arc<InvocationGuard>,
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    bind: bind::Bind,
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    commit: mail::Commit,
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    handoff: crate::mail_handoffs::Signal,
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    handoffs: Arc<crate::mail_handoffs::Registry>,
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    send: Option<mail::SendServices>,
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    temporary: Arc<mail::Temporary>,
    /// Releasing the agent to another computer waits for this. The native Mail
    /// work owns the context, so it is held after an early uncertain reply.
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    _running: crate::agent_data::released::Hold,
    #[cfg(all(test, app_commands_reviewed))]
    pub(crate) test_checks: mail::TestChecks,
}

#[cfg(any(test, app_commands_test_support))]
pub(crate) type TestAdapter = Arc<
    dyn Fn(
            Context,
            CommandArgs,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Outcome> + Send>>
        + Send
        + Sync,
>;

#[allow(dead_code, reason = "Mail events run only on macOS")]
pub(crate) enum Outcome {
    Created,
    Sent,
    Uncertain,
    Refused(&'static str),
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    DraftUncertain,
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    SendUncertain,
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    MailRefused(mail::Refusal),
    #[cfg(any(test, organizer_changes_reviewed))]
    ChangeDone(super::organizer::replies::Done),
    /// The change may have been saved.
    #[cfg(any(test, organizer_changes_reviewed))]
    ChangeUncertain(super::organizer::replies::Uncertain),
    #[cfg(any(test, organizer_changes_reviewed))]
    ChangeRefused(super::organizer::replies::Refusal),
    /// The call ended with `outcome`, and the text of its email may still be in
    /// Mail's list of signatures under the name `signature`. Without a name, it
    /// is the text of an earlier email.
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    TextMayRemain {
        outcome: Box<Outcome>,
        signature: Option<String>,
    },
}

impl Outcome {
    fn code(&self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Sent => "sent",
            Self::Uncertain => "uncertain",
            Self::Refused(code) => code,
            #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
            Self::DraftUncertain | Self::SendUncertain => "uncertain",
            #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
            Self::MailRefused(refusal) => refusal.code,
            #[cfg(any(test, organizer_changes_reviewed))]
            Self::ChangeDone(_) => "done",
            #[cfg(any(test, organizer_changes_reviewed))]
            Self::ChangeUncertain(_) => "uncertain",
            #[cfg(any(test, organizer_changes_reviewed))]
            Self::ChangeRefused(refusal) => refusal.code(),
            #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
            Self::TextMayRemain { outcome, .. } => outcome.code(),
        }
    }

    fn residual_message(&self) -> bool {
        #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
        match self {
            Self::MailRefused(refusal) => return refusal.residual_message(),
            Self::TextMayRemain { outcome, .. } => return outcome.residual_message(),
            _ => {}
        }
        false
    }

    /// The reply, and whether it is a refusal.
    fn body(self) -> (Value, bool) {
        let code = self.code();
        match self {
            Self::Refused(_) => (json!({"outcome": code}), true),
            Self::Uncertain => (
                json!({"result": {"status": code}, "effect_status": "effect_indeterminate"}),
                false,
            ),
            Self::Created | Self::Sent => (json!({"result": {"status": code}}), false),
            #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
            Self::DraftUncertain => (
                json!({"result": {"status": code}, "effect_status": "effect_indeterminate", "message": "A draft may exist in Apple Mail."}),
                false,
            ),
            #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
            Self::SendUncertain => (
                json!({"result": {"status": code}, "effect_status": "effect_indeterminate", "message": "The email may have gone out from Apple Mail."}),
                false,
            ),
            #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
            Self::MailRefused(refusal) => (refusal.reply(), true),
            #[cfg(any(test, organizer_changes_reviewed))]
            Self::ChangeDone(done) => (done.reply(), false),
            #[cfg(any(test, organizer_changes_reviewed))]
            Self::ChangeUncertain(uncertain) => (uncertain.reply(), false),
            #[cfg(any(test, organizer_changes_reviewed))]
            Self::ChangeRefused(refusal) => (refusal.reply(), true),
            #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
            Self::TextMayRemain { outcome, signature } => {
                let (mut reply, refused) = outcome.body();
                mail::add_text_may_remain(&mut reply, code, signature.as_deref());
                (reply, refused)
            }
        }
    }

    fn reply(self, recorded: bool) -> Result<Value, Failure> {
        let (mut reply, refused) = self.body();
        if !recorded {
            reply["recorded"] = json!(false);
        }
        if refused {
            Err(Failure::Reply(reply))
        } else {
            Ok(reply)
        }
    }
}

pub(super) async fn invoke(
    call: &Call<'_>,
    command: &CheckedCommand,
    args: CommandArgs,
    guard: &Arc<InvocationGuard>,
    audit: &mut Audit,
) -> Result<Value, Failure> {
    if !crate::ability::app_commands_reviewed(call.planes.management.abilities.platform) {
        guard.end("ability_unknown");
        return Err(refusal("ability_unknown"));
    }
    if let Err(reason) = guard.check() {
        guard.end(reason.code());
        return Err(reason.into());
    }
    if !guard.reach().app_commands().is_ok_and(|commands| {
        commands.iter().any(|granted| {
            granted.operation == command.operation() && granted.matches(command.command())
        })
    }) {
        guard.end("ability_out_of_reach");
        return Err(refusal("ability_out_of_reach"));
    }

    #[cfg(any(test, app_commands_test_support))]
    let fixture = &call.planes.management.ability_access_fixture;
    #[cfg(test)]
    if fixture.fail_app_command_spawn {
        guard.end("internal_error");
        return Err(refusal("internal_error"));
    }
    #[cfg(any(test, app_commands_test_support))]
    let adapter = fixture.invoke_app_command.clone();

    let h = &call.frame.header;
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    let send = matches!(&args, CommandArgs::MailSend(_)).then(|| mail::SendServices::new(call));
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    let review_id = send.as_ref().map(|send| Arc::clone(&send.review_id));
    #[cfg(not(any(mail_command_worker, all(test, app_commands_reviewed))))]
    let review_id = None;
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    let temporary = Arc::new(mail::Temporary::new(Arc::clone(
        &call.planes.management.email_rules.leftovers,
    )));
    let context = Context {
        key: call.ingress.key.map(str::to_owned),
        deadline: call.deadline,
        route: call_context::ROUTE_GUARD.try_with(Arc::clone).ok(),
        cancel: call.cancel.clone(),
        request: (h.channel, h.epoch, h.corr),
        terminal: Arc::clone(&call.gate),
        guard: Arc::clone(guard),
        #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
        bind: bind::Bind::new(call),
        #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
        commit: Default::default(),
        #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
        handoff: Default::default(),
        #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
        handoffs: Arc::clone(&call.planes.management.email_rules.handoffs),
        #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
        send,
        #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
        temporary: Arc::clone(&temporary),
        #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
        _running: call.planes.agent_data.extend_call(call.facts),
        #[cfg(all(test, app_commands_reviewed))]
        test_checks: Default::default(),
    };
    run_worker(
        call,
        guard,
        audit,
        review_id,
        || Outcome::Uncertain,
        async move {
            #[cfg(any(test, app_commands_test_support))]
            let outcome = match adapter {
                Some(adapter) => adapter(context, args).await,
                None => run_adapter(context, args).await,
            };
            #[cfg(not(any(test, app_commands_test_support)))]
            let outcome = run_adapter(context, args).await;
            #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
            let outcome = temporary.end(outcome);
            outcome
        },
    )
    .await
}

/// Run `work` on a task of its own, which ends the guard and writes the audit
/// row even if the call has already been answered. `review_id` is read once the
/// work has ended. `lost` makes the answer if `work` fails after it recorded its
/// commit.
pub(super) async fn run_worker(
    call: &Call<'_>,
    guard: &Arc<InvocationGuard>,
    audit: &mut Audit,
    review_id: Option<Arc<OnceLock<String>>>,
    lost: impl FnOnce() -> Outcome,
    work: impl Future<Output = Outcome> + Send + 'static,
) -> Result<Value, Failure> {
    let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
        guard.end("internal_error");
        refusal("internal_error")
    })?;
    let browser = Arc::clone(&call.planes.browser);
    let identity = audit_identity(call.facts);
    let started = call.started;
    let guard = Arc::clone(guard);
    // Nothing awaitable separates the ownership transfer from spawning. Dropping
    // the join handle then leaves the worker responsible for ending and auditing.
    let handler_audit = Audit {
        command: audit.command,
        #[cfg(any(test, organizer_changes_reviewed))]
        change: audit.change,
        worker_owns: true,
        grant: audit.grant.clone(),
        ..Audit::default()
    };
    let worker_audit = std::mem::replace(audit, handler_audit);
    let reply = runtime
        .spawn(async move {
            let outcome = work.await;
            guard.end(outcome.code());
            let worker_audit = Audit {
                residual_message: outcome.residual_message(),
                review_id: review_id.and_then(|id| id.get().cloned()),
                ..worker_audit
            };
            let recorded = worker_audit
                .record(&browser, identity, outcome.code(), started)
                .await
                .is_ok();
            outcome.reply(recorded)
        })
        .await;
    match reply {
        Ok(reply) => reply,
        // A failed worker cannot say a write never happened after it marked
        // the witness. Report the unknown effect even without its audit row.
        Err(_) if call.gate.witness.committed() => lost().reply(false),
        Err(_) => Err(refusal("internal_error")),
    }
}

async fn run_adapter(_context: Context, _args: CommandArgs) -> Outcome {
    #[cfg(target_os = "macos")]
    {
        // A unit test that installs no fake adapter gets the same answer here
        // as on a host without Mail, and never reaches the real one.
        if cfg!(test) {
            return Outcome::Refused("internal_error");
        }
        match _args {
            CommandArgs::MailCreateDraft(draft) => mail::native_draft(_context, draft).await,
            CommandArgs::MailSend(draft) => mail::native_send(_context, draft).await,
        }
    }
    #[cfg(not(target_os = "macos"))]
    Outcome::Refused("internal_error")
}
