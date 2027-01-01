//! Owns the guarded worker and activity log lifetime for a host application
//! command or an organizer change.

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
    #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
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
        #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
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

#[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
#[cfg_attr(
    all(test, not(app_commands_reviewed)),
    allow(dead_code, reason = "the tests of drafts and sends need their own key")
)]
pub mod mail;
#[cfg(any(
    target_os = "macos",
    all(
        unix,
        photoshop_export_reviewed,
        any(test, ability_fixtures, app_commands_test_support)
    )
))]
use crate::photoshop_export::command as photoshop;

// Spawned tasks do not inherit task-locals. Pass the original call so the
// worker records whether the action went ahead on the same dispatch witness
// used to settle the keyed call record.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "Mail events run only on macOS")
)]
pub struct Context {
    pub(crate) key: Option<String>,
    pub(crate) deadline: Option<Instant>,
    pub(crate) route: Option<Arc<cerebellum_core::dispatch::InFlightGuard>>,
    pub(crate) cancel: Option<CancelHandle>,
    pub(crate) request: (u16, u32, u64),
    pub(crate) terminal: Arc<dyn AbilityCall>,
    pub(crate) guard: Arc<InvocationGuard>,
    _mail_lifetime: Option<crate::ability_grants::invocation::CommandMailLifetime>,
    #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
    activity: Arc<CommandActivity>,
    #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
    bind: Box<dyn crate::ability::routes::BindProof>,
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    commit: mail::Commit,
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    handoff: crate::mail_handoffs::Signal,
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    handoffs: Arc<crate::mail_handoffs::Registry>,
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    send: Option<mail::SendServices>,
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    temporary: Arc<mail::Temporary>,
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    restarts: Arc<crate::mail_restart::MailRestarts>,
    /// When an automation stops waiting for this call. It only matters if Mail
    /// has to be restarted, because nothing else here takes that long without
    /// a person.
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    automation_end: Option<Instant>,
    /// Releasing the agent to another computer waits for this. The native Mail
    /// work owns the context, so it is held after an early uncertain reply.
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    _running: Box<dyn crate::ability::call::MoveHold>,
    /// Only an export uses this.
    #[cfg(any(
        target_os = "macos",
        all(
            unix,
            photoshop_export_reviewed,
            any(test, ability_fixtures, app_commands_test_support)
        )
    ))]
    pub(crate) mark_right: Arc<photoshop::MarkRight>,
    #[cfg(all(any(test, ability_fixtures), any_app_commands_reviewed))]
    pub(crate) test_checks: mail::TestChecks,
}

#[cfg(any(
    target_os = "macos",
    all(
        unix,
        photoshop_export_reviewed,
        any(test, ability_fixtures, app_commands_test_support)
    )
))]
impl Context {
    /// Check the permission, route, cancellation, and deadline. Return the
    /// refusal code if any of them has ended the call.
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

#[cfg(all(any(test, ability_fixtures), app_commands_reviewed, mail_reviewed))]
impl Context {
    pub fn take_over_activity_for_test(&self) {
        assert!(self.activity.take_over());
    }
}

#[cfg(any(test, ability_fixtures, app_commands_test_support))]
impl Context {
    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub fn set_deadline_for_test(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }

    pub fn has_route(&self) -> bool {
        self.route.is_some()
    }

    pub fn cancel_handle(&self) -> Option<&CancelHandle> {
        self.cancel.as_ref()
    }

    pub fn request(&self) -> (u16, u32, u64) {
        self.request
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn terminal_for_test(&self) -> &dyn AbilityCall {
        self.terminal.as_ref()
    }

    pub fn terminal(&self) -> &Arc<dyn AbilityCall> {
        &self.terminal
    }

    pub fn guard(&self) -> &Arc<InvocationGuard> {
        &self.guard
    }
}

#[cfg(any(test, ability_fixtures, app_commands_test_support))]
pub type TestAdapter = Arc<
    dyn Fn(
            Context,
            CommandArgs,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Outcome> + Send>>
        + Send
        + Sync,
>;

#[allow(dead_code, reason = "Mail events run only on macOS")]
pub enum Outcome {
    Created,
    Sent,
    Uncertain,
    Refused(&'static str),
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    DraftUncertain,
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    SendUncertain,
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    MailRefused(mail::Refusal),
    #[cfg(any(
        target_os = "macos",
        all(
            unix,
            photoshop_export_reviewed,
            any(test, ability_fixtures, app_commands_test_support)
        )
    ))]
    Photoshop(photoshop::Answer),
    /// Mail's settings added the sender to the Cc or Bcc of the email that was
    /// sent or saved.
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    Copied {
        outcome: Box<Outcome>,
        sender: String,
    },
    #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
    ChangeDone(super::organizer::replies::Done),
    /// The change may have been saved.
    #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
    ChangeUncertain(super::organizer::replies::Uncertain),
    #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
    ChangeRefused(super::organizer::replies::Refusal),
    /// The call ended with `outcome`, and the text of its email may still be in
    /// Mail's list of signatures under the name `signature`. Without a name, it
    /// is the text of an earlier email.
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    TextMayRemain {
        outcome: Box<Outcome>,
        signature: Option<String>,
    },
    /// The call ended with this after it had waited for a restart of Mail.
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    AfterRestart(Box<Outcome>),
}

impl Outcome {
    fn disclosure_text(&self, sends: bool) -> crate::ability_use::release::mail::CommandText {
        use crate::ability_use::release::mail::CommandText;
        match self {
            #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
            Self::TextMayRemain { outcome, .. } => CommandText {
                signature_may_remain: true,
                ..outcome.disclosure_text(sends)
            },
            #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
            Self::AfterRestart(outcome) | Self::Copied { outcome, .. } => {
                outcome.disclosure_text(sends)
            }
            Self::Created => CommandText {
                sentence: Some("The draft was created."),
                ..Default::default()
            },
            Self::Sent => CommandText {
                sentence: Some("The email was sent."),
                ..Default::default()
            },
            Self::Uncertain => CommandText::uncertain(sends),
            #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
            Self::DraftUncertain => CommandText::uncertain(false),
            #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
            Self::SendUncertain => CommandText::uncertain(true),
            #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
            Self::MailRefused(refusal) => CommandText {
                sentence: refusal.disclosure_sentence(),
                residual_warning: refusal.residual_warning(),
                ..Default::default()
            },
            _ => CommandText::default(),
        }
    }

    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Sent => "sent",
            Self::Uncertain => "uncertain",
            Self::Refused(code) => code,
            #[cfg(any(
                mail_command_worker,
                all(any(test, ability_fixtures), any_app_commands_reviewed)
            ))]
            Self::DraftUncertain | Self::SendUncertain => "uncertain",
            #[cfg(any(
                mail_command_worker,
                all(any(test, ability_fixtures), any_app_commands_reviewed)
            ))]
            Self::MailRefused(refusal) => refusal.code,
            #[cfg(any(
                target_os = "macos",
                all(
                    unix,
                    photoshop_export_reviewed,
                    any(test, ability_fixtures, app_commands_test_support)
                )
            ))]
            Self::Photoshop(answer) => answer.code(),
            #[cfg(any(
                mail_command_worker,
                all(any(test, ability_fixtures), any_app_commands_reviewed)
            ))]
            Self::Copied { outcome, .. }
            | Self::TextMayRemain { outcome, .. }
            | Self::AfterRestart(outcome) => outcome.code(),
            #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
            Self::ChangeDone(_) => "done",
            #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
            Self::ChangeUncertain(_) => "uncertain",
            #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
            Self::ChangeRefused(refusal) => refusal.code(),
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
            #[cfg(any(
                mail_command_worker,
                all(any(test, ability_fixtures), any_app_commands_reviewed)
            ))]
            Self::DraftUncertain => (
                json!({"result": {"status": code}, "effect_status": "effect_indeterminate", "message": "A draft may exist in Apple Mail."}),
                false,
            ),
            #[cfg(any(
                mail_command_worker,
                all(any(test, ability_fixtures), any_app_commands_reviewed)
            ))]
            Self::SendUncertain => (
                json!({"result": {"status": code}, "effect_status": "effect_indeterminate", "message": crate::mail_rule_save::MAY_HAVE_GONE}),
                false,
            ),
            #[cfg(any(
                mail_command_worker,
                all(any(test, ability_fixtures), any_app_commands_reviewed)
            ))]
            Self::MailRefused(refusal) => (refusal.reply(), true),
            #[cfg(any(
                target_os = "macos",
                all(
                    unix,
                    photoshop_export_reviewed,
                    any(test, ability_fixtures, app_commands_test_support)
                )
            ))]
            Self::Photoshop(answer) => answer.reply(),
            #[cfg(any(
                mail_command_worker,
                all(any(test, ability_fixtures), any_app_commands_reviewed)
            ))]
            Self::Copied { outcome, sender } => {
                let (mut reply, refused) = outcome.body();
                mail::add_copy(&mut reply, code, &sender);
                (reply, refused)
            }
            #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
            Self::ChangeDone(done) => (done.reply(), false),
            #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
            Self::ChangeUncertain(uncertain) => (uncertain.reply(), false),
            #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
            Self::ChangeRefused(refusal) => (refusal.reply(), true),
            #[cfg(any(
                mail_command_worker,
                all(any(test, ability_fixtures), any_app_commands_reviewed)
            ))]
            Self::TextMayRemain { outcome, signature } => {
                let (mut reply, refused) = outcome.body();
                mail::add_text_may_remain(&mut reply, code, signature.as_deref());
                (reply, refused)
            }
            #[cfg(any(
                mail_command_worker,
                all(any(test, ability_fixtures), any_app_commands_reviewed)
            ))]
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
    let platform = call.planes.lookup.abilities.abilities.platform;
    if !crate::ability::app_command_reviewed(platform, command.command()) {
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
    #[cfg(any(test, ability_fixtures, app_commands_test_support))]
    let adapter = {
        let fixture = &call.planes.lookup.abilities.ability_access_fixture;
        fixture.invoke_app_command.clone()
    };
    let run = move |context| async move {
        #[cfg(any(test, ability_fixtures, app_commands_test_support))]
        if let Some(adapter) = adapter {
            return adapter(context, args).await;
        }
        run_adapter(context, args).await
    };
    start(
        call,
        sends,
        command.command().only_reads(),
        guard,
        audit,
        run,
    )
    .await
}

/// `sends` says whether the person has a say in each email, by a rule or on a
/// card.
async fn start<F>(
    call: &Call<'_, '_>,
    sends: bool,
    only_reads: bool,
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
    #[cfg(any(test, ability_fixtures))]
    if call
        .planes
        .lookup
        .abilities
        .ability_access_fixture
        .fail_app_command_spawn
    {
        guard.end("internal_error");
        return Err(refusal("internal_error"));
    }

    let h = &call.frame.header;
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    let send = sends.then(|| mail::SendServices::new(call));
    #[cfg(not(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    )))]
    let _ = sends;
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), any_app_commands_reviewed)
    ))]
    let temporary = Arc::new(mail::Temporary::new(Arc::clone(
        &call.planes.lookup.abilities.email_rules.leftovers,
    )));
    let activity = Arc::clone(
        &audit
            .command_activity
            .as_ref()
            .expect("recognized Mail command")
            .activity,
    );
    let is_mail = audit.mail.is_some();
    if !is_mail {
        // The worker continues logging dispatched non-Mail work after a terminal reply.
        let _ =
            activity
                .owner
                .compare_exchange(HANDLER, WORKER, Ordering::AcqRel, Ordering::Acquire);
    }
    let context = Context {
        key: call.ingress.key.map(str::to_owned),
        deadline: call.deadline,
        route: call_context::ROUTE_GUARD.try_with(Arc::clone).ok(),
        cancel: call.cancel.clone(),
        request: (h.channel, h.epoch, h.corr),
        terminal: Arc::clone(&call.gate),
        guard: Arc::clone(guard),
        _mail_lifetime: audit.command_mail_lifetime.take(),
        #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
        activity: Arc::clone(&activity),
        #[cfg(any(
            mail_command_worker,
            all(any(test, ability_fixtures), any_app_commands_reviewed)
        ))]
        bind: call.bind_proof().map_err(|_| refusal("withdrawn"))?,
        #[cfg(any(
            mail_command_worker,
            all(any(test, ability_fixtures), any_app_commands_reviewed)
        ))]
        commit: Default::default(),
        #[cfg(any(
            mail_command_worker,
            all(any(test, ability_fixtures), any_app_commands_reviewed)
        ))]
        handoff: Default::default(),
        #[cfg(any(
            mail_command_worker,
            all(any(test, ability_fixtures), any_app_commands_reviewed)
        ))]
        handoffs: Arc::clone(&call.planes.lookup.abilities.email_rules.handoffs),
        #[cfg(any(
            mail_command_worker,
            all(any(test, ability_fixtures), any_app_commands_reviewed)
        ))]
        send,
        #[cfg(any(
            mail_command_worker,
            all(any(test, ability_fixtures), any_app_commands_reviewed)
        ))]
        temporary: Arc::clone(&temporary),
        #[cfg(any(
            mail_command_worker,
            all(any(test, ability_fixtures), any_app_commands_reviewed)
        ))]
        restarts: Arc::clone(&call.planes.lookup.abilities.email_rules.restarts),
        #[cfg(any(
            mail_command_worker,
            all(any(test, ability_fixtures), any_app_commands_reviewed)
        ))]
        automation_end: (call.facts.flow_id.as_ref()).map(|_| call.started + mail::AUTOMATION_TIME),
        #[cfg(any(
            mail_command_worker,
            all(any(test, ability_fixtures), any_app_commands_reviewed)
        ))]
        _running: (call
            .planes
            .hold_move
            .as_ref()
            .ok_or_else(|| refusal("withdrawn"))?)(call.facts),
        #[cfg(any(
            target_os = "macos",
            all(
                unix,
                photoshop_export_reviewed,
                any(test, ability_fixtures, app_commands_test_support)
            )
        ))]
        mark_right: Default::default(),
        #[cfg(all(any(test, ability_fixtures), any_app_commands_reviewed))]
        test_checks: Default::default(),
    };
    #[cfg(any(
        target_os = "macos",
        all(
            unix,
            photoshop_export_reviewed,
            any(test, ability_fixtures, app_commands_test_support)
        )
    ))]
    let mark_right = Arc::clone(&context.mark_right);
    let guard = Arc::clone(guard);
    let terminal = Arc::clone(&context.terminal);
    let copy_hold = audit._copy_hold.take();
    let reply = runtime
        .spawn(async move {
            let _copy_hold = copy_hold;
            let outcome = run(context).await;
            #[cfg(any(
                mail_command_worker,
                all(any(test, ability_fixtures), any_app_commands_reviewed)
            ))]
            let outcome = temporary.end(
                outcome,
                is_mail && activity.owner.load(Ordering::Acquire) == WORKER,
            );
            let mut code = outcome.code();
            if only_reads && code == "ok" {
                // Reads are withheld if their permission ended before delivery.
                if let Err(ended) = guard.check_grant() {
                    code = ended.code();
                }
            }
            guard.end(code);
            #[cfg(any(test, ability_fixtures))]
            if terminal.witness().committed() {
                let _ = activity.owner.compare_exchange(
                    HANDLER,
                    WORKER,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
            let _ = terminal;
            activity.finish(WORKER, code);
            (outcome.disclosure_text(sends), outcome.reply())
        })
        .await;
    match reply {
        Ok((text, reply)) => {
            audit.command_text = text;
            reply
        }
        // The thread that saves a picture can outlive the worker. If it hasn't
        // committed yet, this keeps it from ever doing so. No other command
        // uses this right, so taking it away changes nothing for them.
        #[cfg(any(
            target_os = "macos",
            all(
                unix,
                photoshop_export_reviewed,
                any(test, ability_fixtures, app_commands_test_support)
            )
        ))]
        Err(_) if !mark_right.take_away() => {
            Outcome::Photoshop(photoshop::Answer::Uncertain).reply()
        }
        // A failed worker cannot say a write never happened after it marked
        // the witness. Report the unknown effect.
        Err(_) if call.gate.witness().committed() => {
            audit.command_text = Outcome::Uncertain.disclosure_text(sends);
            Outcome::Uncertain.reply()
        }
        Err(_) => Err(refusal("internal_error")),
    }
}

/// A dispatched change can finish after the caller received its terminal reply.
#[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
pub(super) async fn run_change_worker(
    call: &Call<'_, '_>,
    guard: &Arc<InvocationGuard>,
    audit: &mut Audit,
    activity: Arc<cerebellum_core::activity::CallLog>,
    lost: impl FnOnce() -> Outcome,
    work: impl Future<Output = Outcome> + Send + 'static,
) -> Result<Value, Failure> {
    let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
        guard.end("internal_error");
        refusal("internal_error")
    })?;
    let guard = Arc::clone(guard);
    audit.worker_owns = true;
    match runtime
        .spawn(async move {
            let outcome = work.await;
            let code = outcome.code();
            guard.end(code);
            activity.finish(Code::new(code), &[]);
            outcome.reply()
        })
        .await
    {
        Ok(reply) => reply,
        Err(_) if call.gate.witness().committed() => lost().reply(),
        Err(_) => Err(refusal("internal_error")),
    }
}

/// A test that installs no fake adapter gets the same answer as on a host without
/// Mail, and never reaches the real one. That includes the tests of other crates,
/// for which this crate isn't compiled as a test. The attended Photoshop check is
/// built with the fixtures too. It says first where its pictures go.
#[cfg(target_os = "macos")]
fn reaches_real_apps(_args: &CommandArgs) -> bool {
    #[cfg(all(feature = "desk-probe", not(test)))]
    if matches!(
        _args,
        CommandArgs::PhotoshopDocuments | CommandArgs::PhotoshopExport(_)
    ) && crate::photoshop_export::desk::PICTURES_HOME.get().is_some()
    {
        return true;
    }
    !cfg!(any(test, ability_fixtures))
}

async fn run_adapter(_context: Context, _args: CommandArgs) -> Outcome {
    #[cfg(target_os = "macos")]
    {
        if !reaches_real_apps(&_args) {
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
