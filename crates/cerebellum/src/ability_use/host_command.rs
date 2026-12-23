//! Owns the guarded worker and audit lifetime for a host application command.

use std::sync::Arc;

use cerebellum_ability::{app_command::CommandArgs, package::CheckedCommand};
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::{ability_grants::InvocationGuard, call_context, CancelHandle, TerminalArbiter};

use super::{audit_identity, refusal, Audit, Call, Failure};

#[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
pub(crate) mod mail;
#[cfg(any(
    target_os = "macos",
    all(unix, photoshop_export_reviewed, any(test, app_commands_test_support))
))]
use crate::photoshop_export::command as photoshop;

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
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    bind: mail::Bind,
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    commit: mail::Commit,
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    handoff: crate::mail_handoffs::Signal,
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    handoffs: Arc<crate::mail_handoffs::Registry>,
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    send: Option<mail::SendServices>,
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    temporary: Arc<mail::Temporary>,
    /// Releasing the agent to another computer waits for this. The native Mail
    /// work owns the context, so it is held after an early uncertain reply.
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    _running: crate::agent_data::released::Hold,
    /// Only an export uses this.
    #[cfg(any(
        target_os = "macos",
        all(unix, photoshop_export_reviewed, any(test, app_commands_test_support))
    ))]
    pub(crate) mark_right: Arc<photoshop::MarkRight>,
    #[cfg(all(test, any_app_commands_reviewed))]
    pub(crate) test_checks: mail::TestChecks,
}

#[cfg(any(
    target_os = "macos",
    all(unix, photoshop_export_reviewed, any(test, app_commands_test_support))
))]
impl Context {
    /// The permission, the connection, a stop and the call's own time. An error
    /// is the code to refuse with.
    pub(crate) fn check_live(&self) -> Result<(), &'static str> {
        self.check_before_write().map_err(|refusal| refusal.code)?;
        // Reading the permission can take a while, so the rest comes last.
        self.check_connected()
    }

    /// The same without the permission. This reads no file.
    pub(crate) fn check_connected(&self) -> Result<(), &'static str> {
        // The worker that would have answered is gone.
        if self.mark_right.is_taken_away() {
            return Err("internal_error");
        }
        self.check_pre_make().map_err(|refusal| refusal.code)
    }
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
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    DraftUncertain,
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    SendUncertain,
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    MailRefused(mail::Refusal),
    #[cfg(any(
        target_os = "macos",
        all(unix, photoshop_export_reviewed, any(test, app_commands_test_support))
    ))]
    Photoshop(photoshop::Answer),
    /// The call ended with `outcome`, and the text of its email may still be in
    /// Mail's list of signatures under the name `signature`. Without a name, it
    /// is the text of an earlier email.
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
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
            #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
            Self::DraftUncertain | Self::SendUncertain => "uncertain",
            #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
            Self::MailRefused(refusal) => refusal.code,
            #[cfg(any(
                target_os = "macos",
                all(unix, photoshop_export_reviewed, any(test, app_commands_test_support))
            ))]
            Self::Photoshop(answer) => answer.code(),
            #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
            Self::TextMayRemain { outcome, .. } => outcome.code(),
        }
    }

    fn residual_message(&self) -> bool {
        #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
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
            #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
            Self::DraftUncertain => (
                json!({"result": {"status": code}, "effect_status": "effect_indeterminate", "message": "A draft may exist in Apple Mail."}),
                false,
            ),
            #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
            Self::SendUncertain => (
                json!({"result": {"status": code}, "effect_status": "effect_indeterminate", "message": "The email may have gone out from Apple Mail."}),
                false,
            ),
            #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
            Self::MailRefused(refusal) => (refusal.reply(), true),
            #[cfg(any(
                target_os = "macos",
                all(unix, photoshop_export_reviewed, any(test, app_commands_test_support))
            ))]
            Self::Photoshop(answer) => answer.reply(),
            #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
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
    let platform = call.planes.management.abilities.platform;
    if !crate::ability::app_command_reviewed(platform, command.command()) {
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

    let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
        guard.end("internal_error");
        refusal("internal_error")
    })?;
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
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    let send = matches!(&args, CommandArgs::MailSend(_)).then(|| mail::SendServices::new(call));
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
    let review_id = send.as_ref().map(|send| Arc::clone(&send.review_id));
    #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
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
        #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
        bind: mail::Bind::new(call),
        #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
        commit: Default::default(),
        #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
        handoff: Default::default(),
        #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
        handoffs: Arc::clone(&call.planes.management.email_rules.handoffs),
        #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
        send,
        #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
        temporary: Arc::clone(&temporary),
        #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
        _running: call.planes.agent_data.extend_call(call.facts),
        #[cfg(any(
            target_os = "macos",
            all(unix, photoshop_export_reviewed, any(test, app_commands_test_support))
        ))]
        mark_right: Default::default(),
        #[cfg(all(test, any_app_commands_reviewed))]
        test_checks: Default::default(),
    };
    #[cfg(any(
        target_os = "macos",
        all(unix, photoshop_export_reviewed, any(test, app_commands_test_support))
    ))]
    let mark_right = Arc::clone(&context.mark_right);
    let browser = Arc::clone(&call.planes.browser);
    let identity = audit_identity(call.facts);
    let started = call.started;
    let guard = Arc::clone(guard);
    let only_reads = command.command().only_reads();
    // Nothing awaitable separates the ownership transfer from spawning. Dropping
    // the join handle then leaves the worker responsible for ending and auditing.
    let handler_audit = Audit {
        command: audit.command,
        worker_owns: true,
        grant: audit.grant.clone(),
        ..Audit::default()
    };
    let worker_audit = std::mem::replace(audit, handler_audit);
    let reply = runtime
        .spawn(async move {
            #[cfg(any(test, app_commands_test_support))]
            let outcome = match adapter {
                Some(adapter) => adapter(context, args).await,
                None => run_adapter(context, args).await,
            };
            #[cfg(not(any(test, app_commands_test_support)))]
            let outcome = run_adapter(context, args).await;
            #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
            let outcome = temporary.end(outcome);
            let mut code = outcome.code();
            if only_reads && code == "ok" {
                // The handler withholds what was read under a permission that
                // has ended since, so the audit row names that refusal.
                if let Err(ended) = guard.check_grant() {
                    code = ended.code();
                }
            }
            guard.end(code);
            let worker_audit = Audit {
                residual_message: outcome.residual_message(),
                #[cfg(any(mail_command_worker, all(test, any_app_commands_reviewed)))]
                review_id: review_id.and_then(|id| id.get().cloned()),
                ..worker_audit
            };
            let recorded = worker_audit
                .record(&browser, identity, code, started)
                .await
                .is_ok();
            outcome.reply(recorded)
        })
        .await;
    match reply {
        Ok(reply) => reply,
        // The thread that saves a picture can outlive the worker. If it hasn't
        // committed yet, this keeps it from ever doing so. No other command
        // uses this right, so taking it away changes nothing for them.
        #[cfg(any(
            target_os = "macos",
            all(unix, photoshop_export_reviewed, any(test, app_commands_test_support))
        ))]
        Err(_) if !mark_right.take_away() => {
            Outcome::Photoshop(photoshop::Answer::Uncertain).reply(false)
        }
        // A failed worker cannot say a write never happened after it marked
        // the witness. Report the unknown effect even without its audit row.
        Err(_) if call.gate.witness.committed() => Outcome::Uncertain.reply(false),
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
            CommandArgs::PhotoshopDocuments => {
                Outcome::Photoshop(photoshop::native_documents(_context).await)
            }
            CommandArgs::PhotoshopExport(export) => {
                Outcome::Photoshop(photoshop::native_export(_context, export).await)
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    Outcome::Refused("internal_error")
}
