//! How a call deals with a Mail that has to be restarted before it can make an
//! email. [`MailRestarts`](crate::mail_restart::MailRestarts) does the restart.
//!
//! Only an email that the person allowed restarts Mail, never a draft. The
//! restart doesn't widen what the email may do: afterwards everything is checked
//! again before the email is made.

use std::{sync::Arc, time::Duration};

use cerebellum_ability::package::mail_address_texts as texts;
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use crate::{
    mail_address::MAIL_UNAVAILABLE,
    mail_restart::{Ended, MailRestarts, Wait, NOT_REOPENED, RESTARTING},
    mail_threads::{LONGEST_CHECK, RESTART_NEEDED},
};

use super::{
    kind::Kind, text::CLEAN_UP_TIMEOUT, Adapter, Command, Context, Outcome, Refusal, Sender, Work,
    ADAPTER_BUDGET,
};

/// An automation waits about 25 s for a call.
pub(in super::super) const AUTOMATION_TIME: Duration = Duration::from_secs(25);

/// Say that Mail was restarted before the call ended as `reply` says.
pub(in super::super) fn add_restarted_first(reply: &mut Value) {
    let first = reply["message"].as_str();
    reply["message"] = json!(first.map_or(texts::RESTARTED_FIRST.to_owned(), |message| {
        format!("{message} {}", texts::RESTARTED_FIRST)
    }));
}

impl Refusal {
    fn restarting() -> Self {
        Self {
            told: Some(texts::RESTARTING),
            ..Self::new(RESTARTING)
        }
    }

    fn not_reopened() -> Self {
        Self {
            told: Some(texts::NOT_REOPENED),
            ..Self::new(NOT_REOPENED)
        }
    }

    /// While Mail is being restarted, a call that finds it at its limit, closed
    /// or replaced, or that waited too long for its turn, has this one reason.
    /// Not so once it may have made a message.
    fn while_restarting(self, restarts: &MailRestarts) -> Self {
        let due_to_it = matches!(
            self.code,
            RESTART_NEEDED
                | MAIL_UNAVAILABLE
                | "expired"
                | "mail_not_running"
                | "mail_identity_refused"
                | "mail_failed"
        );
        if due_to_it && self.residual.is_none() && restarts.running().is_some() {
            Self::restarting()
        } else {
            self
        }
    }
}

/// The outcome of a call, given the restart that may be under way at its end.
pub(super) fn at_the_end(outcome: Outcome, restarts: &MailRestarts) -> Outcome {
    match outcome {
        Outcome::MailRefused(refusal) => Outcome::MailRefused(refusal.while_restarting(restarts)),
        outcome => outcome,
    }
}

/// When a call has to stop waiting for a restart, so that everything up to the
/// message still fits behind it.
fn stop_waiting(context: &Context, make_cutoff: Instant, before_make: Duration) -> Instant {
    let automation = context.automation_end.zip(context.deadline);
    // The call's own end is later than the automation's.
    let earlier = automation.map_or(Duration::ZERO, |(automation, end)| {
        end.saturating_duration_since(automation)
    });
    make_cutoff
        .checked_sub(earlier + before_make)
        .unwrap_or_else(Instant::now)
}

async fn ended(wait: Wait, until: Instant) -> Ended {
    timeout_at(until, wait.ended()).await.unwrap_or(Ended::Slow)
}

impl<A: Adapter, K: Kind> Work<A, K> {
    /// What comes before the message once Mail is back.
    const BEFORE_MAKE: Duration = A::ACCOUNTS_TIMEOUT
        .saturating_add(LONGEST_CHECK)
        .saturating_add(CLEAN_UP_TIMEOUT)
        .saturating_add(K::LOOK_AGAIN_TIMEOUT);

    /// Whether this call can go on although Mail is at its limit, because the
    /// email would restart it. This asks Mail, so it blocks.
    pub(super) fn may_restart(&mut self, context: &Context, refusal: &Refusal) -> bool {
        self.restart_expected = matches!(self.command, Command::Send)
            && refusal.code == RESTART_NEEDED
            && context.restarts.possible().is_ok();
        self.restart_expected
    }

    /// With the lock that every Mail command holds. If Mail was restarted since
    /// this call looked for it, go on with the new one, and with its accounts.
    pub(super) fn follow_restart(
        &mut self,
        context: &Context,
        sender: &Sender,
    ) -> Result<(), Refusal> {
        let runs = context.restarts.ended_runs();
        if runs == self.runs_seen {
            return Ok(());
        }
        self.runs_seen = runs;
        self.adapter.rebind();
        self.budget.remaining = ADAPTER_BUDGET;
        sender.check(&self.reread_accounts()?)
    }

    /// Have Mail restarted, or join the restart that is under way. The caller
    /// has checked that the email is allowed, and checks it again afterwards.
    pub(super) async fn restart_mail(&mut self, context: &Context) -> Result<(), Refusal> {
        let until = stop_waiting(context, self.make_cutoff(), Self::BEFORE_MAKE);
        let wait = context.restarts.restart(self.runs_seen);
        match ended(wait, until).await {
            Ended::Restarted => {}
            Ended::NotAllowed | Ended::NotQuit => return Err(Refusal::restart_needed()),
            Ended::Slow => return Err(Refusal::restarting()),
            Ended::NotReopened => return Err(Refusal::not_reopened()),
        }
        // What is left has to fit into the automation's time, too.
        if let Some(end) = context.automation_end {
            self.budget.deadline = self.budget.deadline.min(end);
        }
        Ok(())
    }
}

/// Before a call looks for Mail: wait for a restart that is under way.
pub(super) async fn wait_for_running<A: Adapter, K: Kind>(
    context: &Arc<Context>,
    deadline: Instant,
) -> Result<(), Refusal> {
    let Some(wait) = context.restarts.running() else {
        return Ok(());
    };
    let make_cutoff = deadline
        .checked_sub(Work::<A, K>::COMMIT_RESERVE + A::MAKE_TIMEOUT)
        .unwrap_or_else(Instant::now);
    let until = stop_waiting(context, make_cutoff, Work::<A, K>::BEFORE_MAKE);
    match ended(wait, until).await {
        Ended::Slow => Err(Refusal::restarting()),
        Ended::NotReopened => Err(Refusal::not_reopened()),
        // The call finds out itself in which state Mail is.
        Ended::Restarted | Ended::NotAllowed | Ended::NotQuit => Ok(()),
    }
}
