//! Owns the guarded worker and activity log lifetime for a host application command.

use std::{
    future::Future,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc,
    },
};

use cerebellum_ability::{app_command::CommandArgs, package::CheckedCommand};
use cerebellum_core::activity::Code;
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::ability::call::AbilityCall;
use crate::{ability_grants::InvocationGuard, call_context, CancelHandle};

use super::{refusal, Audit, Call, Failure};

const HANDLER: u8 = 0;
const WORKER: u8 = 1;
const LOGGED: u8 = 2;

struct CommandActivity {
    owner: AtomicU8,
    log: cerebellum_core::activity::CallLog,
}

impl CommandActivity {
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    fn take_over(&self) -> bool {
        matches!(
            self.owner
                .compare_exchange(HANDLER, WORKER, Ordering::AcqRel, Ordering::Acquire),
            Ok(_) | Err(WORKER)
        )
    }

    fn finish(&self, owner: u8, outcome: &str) {
        if self
            .owner
            .compare_exchange(owner, LOGGED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.log.finish(Code::new(outcome), &[]);
        }
    }
}

pub(super) struct HandlerActivity {
    activity: Arc<CommandActivity>,
    terminal: Arc<dyn AbilityCall>,
}

impl HandlerActivity {
    pub(super) fn new(
        log: cerebellum_core::activity::CallLog,
        terminal: Arc<dyn AbilityCall>,
    ) -> Self {
        Self {
            activity: Arc::new(CommandActivity {
                owner: AtomicU8::new(HANDLER),
                log,
            }),
            terminal,
        }
    }

    pub(super) fn finish(&self, outcome: &str) {
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        let outcome = if self.terminal.stop_cause().is_some() {
            "stopped"
        } else {
            outcome
        };
        self.activity.finish(HANDLER, outcome);
    }
}

impl Drop for HandlerActivity {
    fn drop(&mut self) {
        // A terminal can drop the handler while the native worker is still
        // returning. Its row then belongs to that worker, not to the stop.
        if !self.terminal.witness().committed() {
            self.activity.finish(HANDLER, "stopped");
        }
    }
}

#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
#[cfg_attr(
    all(test, not(app_commands_reviewed)),
    allow(dead_code, reason = "the tests of drafts and sends need their own key")
)]
pub(crate) mod mail;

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
    pub(crate) terminal: Arc<dyn AbilityCall>,
    pub(crate) guard: Arc<InvocationGuard>,
    _mail_lifetime: Option<crate::ability_grants::invocation::CommandMailLifetime>,
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    activity: Arc<CommandActivity>,
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    bind: mail::Bind,
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    commit: mail::Commit,
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    handoff: crate::mail_handoffs::Signal,
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    handoffs: Arc<crate::mail_handoffs::Registry>,
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    send: Option<mail::SendServices>,
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    temporary: Arc<mail::Temporary>,
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    restarts: Arc<crate::mail_restart::MailRestarts>,
    /// When an automation stops waiting for this call. It only matters if Mail
    /// has to be restarted, because nothing else here takes that long without
    /// a person.
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    automation_end: Option<Instant>,
    /// Releasing the agent to another computer waits for this. The native Mail
    /// work owns the context, so it is held after an early uncertain reply.
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    _running: crate::agent_data::released::Hold,
    #[cfg(all(test, mail_reviewed))]
    pub(crate) test_checks: mail::TestChecks,
}

#[cfg(all(test, app_commands_reviewed, mail_reviewed))]
impl Context {
    pub(crate) fn take_over_activity_for_test(&self) {
        assert!(self.activity.take_over());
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

/// The same for a reply to an email.
#[cfg(all(mail_address_reviewed, any(test, app_commands_test_support)))]
pub(crate) type TestReplyAdapter = Arc<
    dyn Fn(
            Context,
            mail::ReplyRequest,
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
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    DraftUncertain,
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    SendUncertain,
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    MailRefused(mail::Refusal),
    /// Mail's settings added the sender to the Cc or Bcc of the email that was
    /// sent or saved.
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    Copied {
        outcome: Box<Outcome>,
        sender: String,
    },
    /// The call ended with `outcome`, and the text of its email may still be in
    /// Mail's list of signatures under the name `signature`. Without a name, it
    /// is the text of an earlier email.
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    TextMayRemain {
        outcome: Box<Outcome>,
        signature: Option<String>,
    },
    /// The call ended with this after it had waited for a restart of Mail.
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    AfterRestart(Box<Outcome>),
}

impl Outcome {
    fn disclosure_text(&self) -> crate::ability_use::release::mail::CommandText {
        use crate::ability_use::release::mail::CommandText;
        match self {
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::TextMayRemain { outcome, .. } => CommandText {
                signature_may_remain: true,
                ..outcome.disclosure_text()
            },
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::AfterRestart(outcome) | Self::Copied { outcome, .. } => outcome.disclosure_text(),
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::DraftUncertain => CommandText {
                sentence: Some("A draft may exist in Apple Mail."),
                ..Default::default()
            },
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::SendUncertain => CommandText {
                sentence: Some(crate::mail_rule_save::MAY_HAVE_GONE),
                ..Default::default()
            },
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::MailRefused(refusal) => CommandText {
                sentence: refusal.disclosure_sentence(),
                residual_warning: refusal.residual_warning(),
                ..Default::default()
            },
            _ => CommandText::default(),
        }
    }

    fn code(&self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Sent => "sent",
            Self::Uncertain => "uncertain",
            Self::Refused(code) => code,
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::DraftUncertain | Self::SendUncertain => "uncertain",
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::MailRefused(refusal) => refusal.code,
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::Copied { outcome, .. }
            | Self::TextMayRemain { outcome, .. }
            | Self::AfterRestart(outcome) => outcome.code(),
        }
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
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::DraftUncertain => (
                json!({"result": {"status": code}, "effect_status": "effect_indeterminate", "message": "A draft may exist in Apple Mail."}),
                false,
            ),
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::SendUncertain => (
                json!({"result": {"status": code}, "effect_status": "effect_indeterminate", "message": crate::mail_rule_save::MAY_HAVE_GONE}),
                false,
            ),
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::MailRefused(refusal) => (refusal.reply(), true),
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::Copied { outcome, sender } => {
                let (mut reply, refused) = outcome.body();
                mail::add_copy(&mut reply, code, &sender);
                (reply, refused)
            }
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::TextMayRemain { outcome, signature } => {
                let (mut reply, refused) = outcome.body();
                mail::add_text_may_remain(&mut reply, code, signature.as_deref());
                (reply, refused)
            }
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            Self::AfterRestart(outcome) => {
                let (mut reply, refused) = outcome.body();
                // A refusal says itself what to do, and its text may be a fixed
                // one of its outcome.
                if !refused {
                    mail::add_restarted_first(&mut reply);
                }
                (reply, refused)
            }
        }
    }

    fn reply(self) -> Result<Value, Failure> {
        let (reply, refused) = self.body();
        if refused {
            Err(Failure::Reply(reply))
        } else {
            Ok(reply)
        }
    }
}

pub(super) async fn invoke(
    call: &Call<'_, '_>,
    command: &CheckedCommand,
    args: CommandArgs,
    guard: &Arc<InvocationGuard>,
    audit: &mut Audit,
) -> Result<Value, Failure> {
    if !crate::ability::app_commands_reviewed(call.planes.management.abilities.abilities.platform) {
        guard.end("ability_unknown");
        return Err(refusal("ability_unknown"));
    }
    if let Err(reason) = guard.check_read().await {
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

    let sends = matches!(args, CommandArgs::MailSend(_));
    #[cfg(any(test, app_commands_test_support))]
    let adapter = {
        let fixture = &call.planes.management.abilities.ability_access_fixture;
        fixture.invoke_app_command.clone()
    };
    let run = move |context| async move {
        #[cfg(any(test, app_commands_test_support))]
        if let Some(adapter) = adapter {
            return adapter(context, args).await;
        }
        run_adapter(context, args).await
    };
    start(call, sends, guard, audit, run).await
}

/// Reply to one email in the mail that this permission lets the Fonso read. The
/// permission names no command, so what is asked for here isn't in its reach.
#[cfg(mail_address_reviewed)]
pub(super) async fn reply(
    call: &Call<'_, '_>,
    id: String,
    text: String,
    guard: &Arc<InvocationGuard>,
    audit: &mut Audit,
) -> Result<Value, Failure> {
    let refused = |code| {
        guard.end(code);
        refusal(code)
    };
    if let Err(reason) = guard.check_read().await {
        guard.end(reason.code());
        return Err(reason.into());
    }
    let address = guard
        .reach()
        .mail_address()
        .map_err(|error| refused(error.code()))?;
    let worker = call
        .planes
        .mail_address
        .as_ref()
        .ok_or_else(|| refused("internal_error"))?;
    #[cfg(any(mail_command_worker, test))]
    {
        let request = mail::ReplyRequest {
            worker: Arc::clone(worker),
            replies: Arc::clone(&call.planes.management.abilities.email_rules.replies),
            address: address.to_owned(),
            id,
            text,
        };
        #[cfg(any(test, app_commands_test_support))]
        let adapter = {
            let fixture = &call.planes.management.abilities.ability_access_fixture;
            fixture.reply_to_mail.clone()
        };
        let run = move |context| async move {
            #[cfg(any(test, app_commands_test_support))]
            if let Some(adapter) = adapter {
                return adapter(context, request).await;
            }
            run_reply(context, request).await
        };
        start(call, true, guard, audit, run).await
    }
    // Mail runs only on macOS.
    #[cfg(not(any(mail_command_worker, test)))]
    {
        let _ = (worker, address, id, text, audit);
        Err(refused("internal_error"))
    }
}

/// `sends` says whether the person has a say in each email, by a rule or on a
/// card.
async fn start<F>(
    call: &Call<'_, '_>,
    sends: bool,
    guard: &Arc<InvocationGuard>,
    audit: &mut Audit,
    run: impl FnOnce(Context) -> F + Send + 'static,
) -> Result<Value, Failure>
where
    F: Future<Output = Outcome> + Send,
{
    let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
        guard.end("internal_error");
        refusal("internal_error")
    })?;
    #[cfg(test)]
    if call
        .planes
        .management
        .abilities
        .ability_access_fixture
        .fail_app_command_spawn
    {
        guard.end("internal_error");
        return Err(refusal("internal_error"));
    }

    let h = &call.frame.header;
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    let send = sends.then(|| mail::SendServices::new(call));
    #[cfg(not(any(mail_command_worker, all(test, mail_reviewed))))]
    let _ = sends;
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    let temporary = Arc::new(mail::Temporary::new(Arc::clone(
        &call.planes.management.abilities.email_rules.leftovers,
    )));
    let activity = Arc::clone(
        &audit
            .command_activity
            .as_ref()
            .expect("recognized Mail command")
            .activity,
    );
    let context = Context {
        key: call.ingress.key.map(str::to_owned),
        deadline: call.deadline,
        route: call_context::ROUTE_GUARD.try_with(Arc::clone).ok(),
        cancel: call.cancel.clone(),
        request: (h.channel, h.epoch, h.corr),
        terminal: Arc::clone(&call.gate),
        guard: Arc::clone(guard),
        _mail_lifetime: audit.command_mail_lifetime.take(),
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        activity: Arc::clone(&activity),
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        bind: mail::Bind::new(call),
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        commit: Default::default(),
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        handoff: Default::default(),
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        handoffs: Arc::clone(&call.planes.management.abilities.email_rules.handoffs),
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        send,
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        temporary: Arc::clone(&temporary),
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        restarts: Arc::clone(&call.planes.management.abilities.email_rules.restarts),
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        automation_end: (call.facts.flow_id.as_ref()).map(|_| call.started + mail::AUTOMATION_TIME),
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        _running: call.planes.agent_data.extend_call(call.facts),
        #[cfg(all(test, mail_reviewed))]
        test_checks: Default::default(),
    };
    let guard = Arc::clone(guard);
    let terminal = Arc::clone(&context.terminal);
    let copy_hold = audit._copy_hold.take();
    let reply = runtime
        .spawn(async move {
            let _copy_hold = copy_hold;
            let outcome = run(context).await;
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            let outcome = temporary.end(outcome, activity.owner.load(Ordering::Acquire) == WORKER);
            guard.end(outcome.code());
            #[cfg(test)]
            if terminal.witness().committed() {
                let _ = activity.owner.compare_exchange(
                    HANDLER,
                    WORKER,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
            let _ = terminal;
            activity.finish(WORKER, outcome.code());
            (outcome.disclosure_text(), outcome.reply())
        })
        .await;
    #[allow(unused_mut, reason = "only a build with the Mail worker changes it")]
    let mut reply = match reply {
        Ok((text, reply)) => {
            audit.command_text = text;
            reply
        }
        // A failed worker cannot say a write never happened after it marked
        // the witness. Report the unknown effect.
        Err(_) if call.gate.witness().committed() => Outcome::Uncertain.reply(),
        Err(_) => Err(refusal("internal_error")),
    };
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    if let Ok(body) | Err(Failure::Reply(body)) = &mut reply {
        call.gate.rule_save().disclose(body);
        if (body["rule_saved"] == true
            || body["rule_pending"] == true
            || body["residual_message"] == true)
            && body.get("outcome").is_some()
        {
            if let Some(object) = body.as_object_mut() {
                object.remove("retryable");
                object.remove("remedy");
            }
        }
    }
    reply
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

#[cfg(all(mail_address_reviewed, any(mail_command_worker, test)))]
async fn run_reply(_context: Context, _request: mail::ReplyRequest) -> Outcome {
    #[cfg(target_os = "macos")]
    if !cfg!(test) {
        return mail::native_reply(_context, _request).await;
    }
    Outcome::Refused("internal_error")
}
