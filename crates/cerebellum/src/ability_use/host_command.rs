//! Owns the guarded worker and audit lifetime for a host application command.

use std::sync::Arc;

use cerebellum_ability::{app_command::CommandArgs, package::CheckedCommand};
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::{ability_grants::InvocationGuard, call_context, CancelHandle, TerminalArbiter};

use super::{audit_identity, refusal, Audit, Call, Failure};

// Spawned tasks do not inherit task-locals. Pass the original arbiter so the
// worker marks the dispatch witness that the keyed call record observes.
#[allow(
    dead_code,
    reason = "the fail-closed adapter seam does not yet issue events"
)]
pub(crate) struct Context {
    pub(crate) key: Option<String>,
    pub(crate) deadline: Option<Instant>,
    pub(crate) route: Option<Arc<cerebellum_core::dispatch::InFlightGuard>>,
    pub(crate) cancel: Option<CancelHandle>,
    pub(crate) request: (u16, u32, u64),
    pub(crate) terminal: Arc<TerminalArbiter>,
    pub(crate) guard: Arc<InvocationGuard>,
}

#[cfg(test)]
pub(crate) type TestAdapter = Arc<
    dyn Fn(
            Context,
            CommandArgs,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Outcome> + Send>>
        + Send
        + Sync,
>;

#[allow(
    dead_code,
    reason = "the fail-closed adapter seam cannot produce a Mail result yet"
)]
pub(crate) enum Outcome {
    Created,
    Sent,
    Uncertain,
    Refused(&'static str),
}

impl Outcome {
    fn code(&self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Sent => "sent",
            Self::Uncertain => "uncertain",
            Self::Refused(code) => code,
        }
    }

    fn reply(self, recorded: bool) -> Result<Value, Failure> {
        let code = self.code();
        let mut reply = match self {
            Self::Refused(_) => json!({"outcome": code}),
            Self::Uncertain => {
                json!({"result": {"status": code}, "effect_status": "effect_indeterminate"})
            }
            Self::Created | Self::Sent => json!({"result": {"status": code}}),
        };
        if !recorded {
            reply["recorded"] = json!(false);
        }
        match self {
            Self::Refused(_) => Err(Failure::Reply(reply)),
            _ => Ok(reply),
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

    let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
        guard.end("internal_error");
        refusal("internal_error")
    })?;
    #[cfg(test)]
    let fixture = &call.planes.management.ability_access_fixture;
    #[cfg(test)]
    if fixture.fail_app_command_spawn {
        guard.end("internal_error");
        return Err(refusal("internal_error"));
    }
    #[cfg(test)]
    let adapter = fixture.invoke_app_command.clone();

    let h = &call.frame.header;
    let context = Context {
        key: call.ingress.key.map(str::to_owned),
        deadline: call.deadline,
        route: call_context::ROUTE_GUARD.try_with(Arc::clone).ok(),
        cancel: call.cancel.clone(),
        request: (h.channel, h.epoch, h.corr),
        terminal: Arc::clone(&call.gate),
        guard: Arc::clone(guard),
    };
    let browser = Arc::clone(&call.planes.browser);
    let identity = audit_identity(call.facts);
    let started = call.started;
    let guard = Arc::clone(guard);
    // Nothing awaitable separates the ownership transfer from spawning. Dropping
    // the join handle then leaves the worker responsible for ending and auditing.
    let handler_audit = Audit {
        command: audit.command,
        worker_owns: true,
        stamp: audit.stamp,
        ..Audit::default()
    };
    let worker_audit = std::mem::replace(audit, handler_audit);
    let reply = runtime
        .spawn(async move {
            #[cfg(test)]
            let outcome = match adapter {
                Some(adapter) => adapter(context, args).await,
                None => run_adapter(context, args).await,
            };
            #[cfg(not(test))]
            let outcome = run_adapter(context, args).await;
            guard.end(outcome.code());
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
        Err(_) if call.gate.witness.committed() => Outcome::Uncertain.reply(false),
        Err(_) => Err(refusal("internal_error")),
    }
}

async fn run_adapter(_context: Context, _args: CommandArgs) -> Outcome {
    // Until a host adapter is available, a command must never fall back to the
    // personal-store reader or execute a guest module.
    Outcome::Refused("internal_error")
}
