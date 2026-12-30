use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use cerebellum_core::activity::Begun;
use tokio::time::{timeout_at, Instant};

use crate::ability::call::AbilityCall;
use crate::{
    ability_grants::GuardRefusal, email_rules::matching::SendHandoff, mail_handoffs::Token,
    AcceptedBindFacts, RouteBindings, TerminalCause,
};
use cerebellum_core::call::MutationDenied;

use super::{super::Context, Refusal};

/// Bind the exact admitted route, not another route with the same agent or session.
/// The request identity and validated key stay with this invocation.
pub(in super::super) struct Bind {
    routes: Arc<RouteBindings>,
    sequence: Option<u64>,
    facts: AcceptedBindFacts,
}

impl Bind {
    pub(in super::super) fn new(call: &super::super::Call<'_, '_>) -> Self {
        Self {
            routes: Arc::clone(call.planes.routes),
            sequence: call
                .planes
                .routes
                .bind_sequence(call.frame.header.channel, call.frame.header.epoch),
            facts: call.facts.clone(),
        }
    }

    fn present(&self, channel: u16, epoch: u32) -> bool {
        self.routes.get(channel, epoch).is_some_and(|mut current| {
            // These are per-request annotations, not authority from route.bind.
            current.identity.witness = self.facts.identity.witness.clone();
            current.identity.origin = self.facts.identity.origin.clone();
            current == self.facts
        }) && self.sequence.is_some()
            && self.routes.bind_sequence(channel, epoch) == self.sequence
    }
}

impl Context {
    pub(in super::super) fn check_pre_make(&self) -> Result<(), Refusal> {
        self.check_running()?;
        self.check_bind()
    }

    fn check_bind(&self) -> Result<(), Refusal> {
        if self.route.is_none() || !self.bind.present(self.request.0, self.request.1) {
            return Err(Refusal::new("withdrawn"));
        }
        Ok(())
    }

    /// Also refuse once the ability is off, so building a message stops at the
    /// next event after a withdrawal.
    pub(in super::super) fn check_before_write(&self) -> Result<(), Refusal> {
        self.check_running()?;
        self.guard.check_grant().map_err(grant_refusal)
    }

    pub(super) fn check_running(&self) -> Result<(), Refusal> {
        if self.terminal.request_identity() != self.request {
            return Err(Refusal::new("withdrawn"));
        }
        match self.terminal.stop_cause() {
            Some(TerminalCause::Deadline) => return Err(Refusal::new("expired")),
            Some(TerminalCause::RouteClosed) => return Err(Refusal::new("withdrawn")),
            Some(_) => return Err(Refusal::new("cancelled")),
            None => {}
        }
        if self
            .cancel
            .as_ref()
            .is_some_and(crate::CancelHandle::is_cancelled)
        {
            return Err(Refusal::new("cancelled"));
        }
        if self.deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(Refusal::new("expired"));
        }
        Ok(())
    }
}

#[derive(Default)]
pub(in super::super) struct Commit {
    claimed: AtomicBool,
}

pub(super) struct MarkedCommit(Arc<dyn AbilityCall>);
pub(super) struct AuthorizedCommit(Arc<Context>);
pub(super) struct IssueCommit(Arc<Context>);

impl Commit {
    pub(super) async fn mark(
        &self,
        context: &Arc<Context>,
        cutoff: Instant,
        check_sender: impl FnOnce() -> Result<(), Refusal>,
    ) -> Result<MarkedCommit, Refusal> {
        self.check_call(context, cutoff).await?;
        check_sender()?;
        self.claim_and_mark(context, cutoff, || Ok(())).await
    }

    pub(super) async fn check_call(
        &self,
        context: &Arc<Context>,
        cutoff: Instant,
    ) -> Result<(), Refusal> {
        if self.claimed.load(Ordering::Acquire) {
            return Err(Refusal::new("cancelled"));
        }
        let before = Arc::clone(context);
        bounded_read(cutoff, move || {
            #[cfg(all(test, any_app_commands_reviewed))]
            if let Some(hook) = &before.test_checks.read_grant {
                hook();
            }
            before.guard.check_grant().map_err(grant_refusal)?;
            before.check_bind()
        })
        .await?;
        context.check_running()
    }

    pub(super) async fn claim_and_mark(
        &self,
        context: &Arc<Context>,
        cutoff: Instant,
        check_at_mark: impl FnOnce() -> Result<(), Refusal>,
    ) -> Result<MarkedCommit, Refusal> {
        if self.claimed.swap(true, Ordering::AcqRel) {
            return Err(Refusal::new("cancelled"));
        }
        let terminal = Arc::clone(&context.terminal);
        #[cfg(all(test, any_app_commands_reviewed))]
        let before_mark_check = context.test_checks.before_mark_check.clone();
        let checked = bounded_read(cutoff, move || {
            #[cfg(all(test, any_app_commands_reviewed))]
            if let Some(hook) = before_mark_check {
                hook();
            }
            check_cutoff(cutoff)?;
            Ok(terminal.check_mutation(cutoff))
        })
        .await?;
        #[cfg(all(test, any_app_commands_reviewed))]
        if let Some(hook) = &context.test_checks.after_mark_check {
            hook();
        }
        context.check_running()?;
        check_at_mark()?;
        let mark = MarkedCommit(Arc::clone(&context.terminal));
        if let Err(cause) = checked.begin_mutation_checked(cutoff) {
            check_cutoff(cutoff)?;
            context.check_running()?;
            return Err(mark_failure(cause));
        }
        Ok(mark)
    }
}

impl MarkedCommit {
    pub(super) async fn recheck_grants(
        self,
        context: &Arc<Context>,
        cutoff: Instant,
    ) -> Result<AuthorizedCommit, Refusal> {
        let context = Arc::clone(context);
        bounded_read(cutoff, move || {
            #[cfg(all(test, any_app_commands_reviewed))]
            if let Some(hook) = &context.test_checks.after_mark {
                hook();
            }
            // After the mark, cancellation cannot invalidate the grant snapshot.
            if !self.0.ordinary_grants_live() {
                return Err(Refusal::new("withdrawn"));
            }
            context.guard.check_grant().map_err(grant_refusal)?;
            Ok(AuthorizedCommit(context))
        })
        .await
    }
}

impl AuthorizedCommit {
    pub(super) async fn prepare_issue(self, cutoff: Instant) -> Result<IssueCommit, Refusal> {
        bounded_read(cutoff, move || {
            self.0.guard.check_grant().map_err(grant_refusal)?;
            Ok(IssueCommit(self.0))
        })
        .await
    }
}

impl IssueCommit {
    /// The last decision before the Save or Send. It blocks the thread for up to
    /// `wait` until no other call holds the store of permissions. `hold` runs
    /// after that wait, and what it returns is kept until the handoff is
    /// registered.
    pub(super) fn issue<T>(
        self,
        cutoff: Instant,
        wait: Duration,
        send: Option<SendHandoff>,
        hold: impl FnOnce() -> Result<T, Refusal>,
    ) -> Result<(Token, Begun), Refusal> {
        self.0
            .guard
            .with_checked_grant(wait, |agent| {
                check_cutoff(cutoff)?;
                let _held = hold()?;
                self.0.terminal.witness().mark_committed();
                let signal = self.0.handoff.clone();
                let handoffs = &self.0.handoffs;
                let handoff = handoffs.register_for(self.0.guard.ability(), agent, signal, send);
                Ok((handoff, self.0.activity.begin()))
            })
            .map_err(grant_refusal)?
    }
}

/// A store that can't be read says nothing about what the person decided.
fn grant_refusal(why: GuardRefusal) -> Refusal {
    Refusal::new(match why {
        GuardRefusal::StoreUnavailable => why.code(),
        _ => "withdrawn",
    })
}

fn mark_failure(cause: MutationDenied) -> Refusal {
    Refusal::new(match cause {
        MutationDenied::OrdinaryGrant | MutationDenied::Invocation => "withdrawn",
        MutationDenied::Desk | MutationDenied::Stopped => "cancelled",
    })
}

pub(super) fn check_cutoff(cutoff: Instant) -> Result<(), Refusal> {
    if Instant::now() >= cutoff {
        Err(Refusal::new("expired"))
    } else {
        Ok(())
    }
}

async fn bounded_read<T: Send + 'static>(
    cutoff: Instant,
    read: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    check_cutoff(cutoff)?;
    // A timed-out read can finish on the blocking pool, but it never owns the
    // message or the right to take the mark. The caller can delete immediately.
    let mut read = tokio::task::spawn_blocking(move || {
        check_cutoff(cutoff)?;
        read()
    });
    match timeout_at(cutoff, &mut read).await {
        Ok(result) => {
            check_cutoff(cutoff)?;
            result.map_err(|_| Refusal::new("internal_error"))?
        }
        Err(_) => {
            read.abort();
            Err(Refusal::new("expired"))
        }
    }
}

#[cfg(all(test, any_app_commands_reviewed))]
#[derive(Clone, Default)]
pub(crate) struct TestChecks {
    pub(crate) read_grant: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) before_mark_check: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) after_mark_check: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) after_mark: Option<Arc<dyn Fn() + Send + Sync>>,
}
