use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use cerebellum_core::activity::Begun;
use tokio::time::{timeout_at, Instant};

use crate::ability::call::{AbilityCall, MailReservation};
use crate::{
    ability_grants::GuardRefusal, email_rules::matching::SendHandoff, mail_handoffs::Token,
    AcceptedBindFacts, RouteBindings, TerminalCause,
};
use cerebellum_core::call::MutationDenied;

use super::{super::Context, Refusal};
use crate::ability_grants::{invocation::GrantIssue, mail_limit::CommandReservation};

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
        self.guard.check_lifetime().map_err(grant_refusal)?;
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
        self.check_local_before(self.deadline.unwrap_or_else(Instant::now))
    }

    pub(super) fn check_local_before(&self, cutoff: Instant) -> Result<(), Refusal> {
        self.check_local(cutoff, false)
    }

    fn check_local(&self, cutoff: Instant, marked: bool) -> Result<(), Refusal> {
        let running = || {
            if marked {
                self.terminal
                    .stop_cause()
                    .map_or(Ok(()), |cause| Err(terminal_refusal(cause)))
            } else {
                self.check_running()
            }
        };
        running()?;
        self.guard
            .with_checked_issue(wait_for_grant(cutoff), |_, _| {
                running()?;
                check_cutoff(cutoff)
            })
            .map_err(grant_refusal)?
    }

    /// Recheck Mail authority outside the store lock if the watch marker
    /// changed, then check it under the lock at dispatch.
    pub(super) fn check_question(&self, cutoff: Instant, marked: bool) -> Result<(), Refusal> {
        loop {
            let checked = self.check_local(cutoff, marked);
            if !checked.as_ref().is_err_and(|why| why.retryable) || Instant::now() >= cutoff {
                return checked;
            }
            tokio::runtime::Handle::current().block_on(self.prepare_mail(cutoff, false, marked))?;
        }
    }

    pub(super) fn answer_restart(
        &self,
        cutoff: Instant,
        question: tokio::sync::oneshot::Sender<bool>,
    ) -> Result<(), Refusal> {
        self.guard
            .with_checked_issue(wait_for_grant(cutoff), |_, _| {
                self.check_pre_make()?;
                check_cutoff(cutoff)?;
                let _ = question.send(true);
                Ok(())
            })
            .map_err(grant_refusal)?
    }

    pub(super) async fn prepare_mail(
        &self,
        cutoff: Instant,
        fresh: bool,
        marked: bool,
    ) -> Result<(), Refusal> {
        if marked {
            if let Some(cause) = self.terminal.stop_cause() {
                return Err(terminal_refusal(cause));
            }
        } else {
            self.check_running()?;
        }
        self.guard
            .prepare_mail_command(cutoff, fresh, marked)
            .await
            .map_err(|why| {
                self.deadline
                    .filter(|end| Instant::now() >= *end)
                    .map_or_else(|| grant_refusal(why), |_| Refusal::deadline())
            })
    }

    pub(super) fn reserve_make(
        &self,
        cutoff: Instant,
    ) -> Result<Option<CommandReservation>, Refusal> {
        self.check_pre_make()?;
        self.guard
            .with_checked_issue(wait_for_grant(cutoff), |_, grant| {
                self.check_pre_make()?;
                self.reserve_event(grant, cutoff, MailReservation::Make)
            })
            .map_err(grant_refusal)?
    }

    pub(super) fn reserve_rule(
        &self,
        cutoff: Instant,
    ) -> Result<Option<CommandReservation>, Refusal> {
        self.guard
            .with_checked_issue(wait_for_grant(cutoff), |_, grant| {
                self.check_pre_make()?;
                self.reserve_event(grant, cutoff, MailReservation::Rule)
            })
            .map_err(grant_refusal)?
    }

    fn reserve_event(
        &self,
        grant: GrantIssue<'_>,
        cutoff: Instant,
        kind: MailReservation,
    ) -> Result<Option<CommandReservation>, Refusal> {
        let mut grant = Some(grant);
        let mut reservation = None;
        let final_event = matches!(kind, MailReservation::Final);
        self.terminal
            .reserve_mail_event(cutoff, kind, &mut || {
                reservation = grant
                    .take()
                    .expect("one Mail reservation")
                    .reserve(final_event)?;
                Ok(())
            })
            .map_err(terminal_refusal)?
            .map_err(grant_refusal)?;
        Ok(reservation)
    }

    pub(super) fn native_returned(&self, reservation: Option<CommandReservation>) {
        if let Some(reservation) = reservation {
            if self.key.is_some() {
                self.guard.command_native_returned(reservation);
            } else {
                // The admission still holds the count until the keyless reply
                // leaves or is dropped. There is no terminal row to await.
                reservation.finish(true);
            }
        }
    }

    pub(super) fn check_running(&self) -> Result<(), Refusal> {
        if self.terminal.request_identity() != self.request {
            return Err(Refusal::new("withdrawn"));
        }
        if let Some(cause) = self.terminal.stop_cause() {
            return Err(terminal_refusal(cause));
        }
        if self
            .cancel
            .as_ref()
            .is_some_and(crate::CancelHandle::is_cancelled)
        {
            return Err(Refusal::new("cancelled"));
        }
        if self.deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(Refusal::deadline());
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
            before.guard.check_ordinary_grant().map_err(grant_refusal)?;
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
            context
                .guard
                .check_ordinary_grant()
                .map_err(grant_refusal)?;
            Ok(AuthorizedCommit(context))
        })
        .await
    }
}

impl AuthorizedCommit {
    pub(super) async fn prepare_issue(self, cutoff: Instant) -> Result<IssueCommit, Refusal> {
        check_cutoff(cutoff)?;
        self.0.prepare_mail(cutoff, true, true).await?;
        Ok(IssueCommit(self.0))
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
    ) -> Result<(Token, Begun, Option<CommandReservation>), Refusal> {
        self.0
            .guard
            .with_checked_issue(
                wait.min(cutoff.saturating_duration_since(Instant::now())),
                |agent, grant| {
                    check_cutoff(cutoff)?;
                    let _held = hold()?;
                    let reserved = self
                        .0
                        .reserve_event(grant, cutoff, MailReservation::Final)?;
                    let signal = self.0.handoff.clone();
                    let handoffs = &self.0.handoffs;
                    let handoff =
                        handoffs.register_for(self.0.guard.ability(), agent, signal, send);
                    Ok((handoff, reserved))
                },
            )
            .map_err(grant_refusal)?
            .map(|(handoff, reserved)| (handoff, self.0.activity.log.begin(), reserved))
    }
}

/// A store that can't be read says nothing about what the person decided.
pub(super) fn grant_refusal(why: GuardRefusal) -> Refusal {
    let mut refusal = Refusal::new(match why {
        GuardRefusal::StoreUnavailable
        | GuardRefusal::MailLimited
        | GuardRefusal::MailLimitUnknown { .. } => why.code(),
        GuardRefusal::Deadline => "expired",
        _ => "withdrawn",
    });
    refusal.retryable = matches!(why, GuardRefusal::MailLimitUnknown { retryable: true });
    refusal
}

fn terminal_refusal(cause: TerminalCause) -> Refusal {
    match cause {
        TerminalCause::Deadline => Refusal::deadline(),
        TerminalCause::RouteClosed => Refusal::new("withdrawn"),
        _ => Refusal::new("cancelled"),
    }
}

fn wait_for_grant(cutoff: Instant) -> Duration {
    super::PERMISSIONS_WAIT.min(cutoff.saturating_duration_since(Instant::now()))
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
    pub(crate) before_rule_reservation: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) after_rule_reservation: Option<Arc<dyn Fn() + Send + Sync>>,
}
