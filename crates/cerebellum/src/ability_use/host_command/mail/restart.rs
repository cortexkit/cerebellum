//! How a call deals with a Mail that has to be restarted before it can make an
//! email. [`MailRestarts`](crate::mail_restart::MailRestarts) does the restart.
//!
//! Only an email that the person allowed restarts Mail, never a draft. The
//! restart doesn't widen what the email may do: afterwards everything is checked
//! again before the email is made.

use std::{future::Future, sync::Arc, time::Duration};

use cerebellum_ability::package::mail_address_texts as texts;
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use crate::{
    email_rules::mail_threads::{LONGEST_CHECK, RESTART_NEEDED},
    mail_address::MAIL_UNAVAILABLE,
    mail_restart::{Ended, MailRestarts, NOT_REOPENED, RESTARTING},
};

use super::{
    kind::Kind, text::CLEAN_UP_TIMEOUT, Adapter, Command, Context, MailDraft, Outcome, Refusal,
    Sender, Work,
};

/// An automation waits about 25 s for a call.
pub(in super::super) const AUTOMATION_TIME: Duration = Duration::from_secs(25);

/// How long a restart looks at Mail and the computer before it asks Mail to quit.
/// Mail answers each of the few questions within milliseconds.
const LOOKS_BEFORE_QUIT: Duration = Duration::from_secs(2);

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

impl<A: Adapter, K: Kind> Work<A, K> {
    /// What comes before the message once Mail is back.
    const BEFORE_MAKE: Duration = A::ACCOUNTS_TIMEOUT
        .saturating_add(LONGEST_CHECK)
        .saturating_add(CLEAN_UP_TIMEOUT)
        .saturating_add(K::BEFORE_MAKE_TIMEOUT)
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
        self.budget.remaining = Self::BUDGET;
        sender.check(&self.reread_accounts()?)
    }

    /// Have Mail restarted, or join the restart that is under way. The caller
    /// has checked that the email is allowed, and checks it again afterwards.
    /// `still_wanted` checks it right before Mail is asked to quit.
    pub(super) async fn restart_mail<'a, Asked>(
        &'a mut self,
        context: &Arc<Context>,
        still_wanted: impl Fn(&'a MailDraft, tokio::sync::oneshot::Sender<bool>, Instant) -> Asked,
    ) -> Result<(), Refusal>
    where
        Asked: Future<Output = Result<(), Refusal>>,
    {
        let until = stop_waiting(context, self.make_cutoff(), Self::BEFORE_MAKE);
        // Otherwise this call would stop waiting before Mail is asked to quit, and
        // say that Mail is being restarted when it isn't.
        let asked_in = context.restarts.left_for_the_last_email() + LOOKS_BEFORE_QUIT;
        if Instant::now() + asked_in >= until {
            return Err(Refusal::restart_needed());
        }
        let wait = context.restarts.restart(self.runs_seen);
        let draft = &self.draft;
        let ended = tokio::select! {
            biased;
            reason = context.guard.wait_for_mail_end(until) => return Err(super::authority::grant_refusal(reason)),
            ended = timeout_at(until, wait.answer_with(|question| still_wanted(draft, question, until))) => ended,
        };
        match ended.unwrap_or(Ok(Ended::Slow))? {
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
    let ended = timeout_at(until, wait.ended()).await;
    match ended.unwrap_or(Ended::Slow) {
        Ended::Slow => Err(Refusal::restarting()),
        Ended::NotReopened => Err(Refusal::not_reopened()),
        // The call finds out itself in which state Mail is.
        Ended::Restarted | Ended::NotAllowed | Ended::NotQuit => Ok(()),
    }
}

#[cfg(all(test, mail_reviewed))]
mod tests {
    use super::*;
    use crate::mail_restart::tests::{Act, Desk};

    fn at_the_end_of(refusal: Refusal, restarts: &MailRestarts) -> Value {
        match at_the_end(Outcome::MailRefused(refusal), restarts) {
            Outcome::MailRefused(refusal) => refusal.reply(),
            _ => panic!("a refusal stays one"),
        }
    }

    /// Everything that a call can be refused with because Mail is restarted.
    fn due_to_a_restart() -> Vec<Refusal> {
        let codes = [
            MAIL_UNAVAILABLE,
            "expired",
            "mail_not_running",
            "mail_identity_refused",
            "mail_failed",
        ];
        let mut refusals: Vec<_> = codes.into_iter().map(Refusal::new).collect();
        refusals.push(Refusal::restart_needed());
        refusals
    }

    #[tokio::test]
    async fn only_a_refusal_that_left_nothing_behind_says_that_mail_is_restarting() {
        let (asked, wait_for_it) = std::sync::mpsc::channel();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let desk = Desk::new(|_| {}).with(Arc::default(), move |act, _| {
            if act == Act::AskedToQuit {
                asked.send(()).unwrap();
                let _ = gate.lock().unwrap().recv();
            }
        });
        let restarts = Arc::<MailRestarts>::default();
        Arc::new(desk).connect(&restarts);
        for refusal in due_to_a_restart() {
            let own = refusal.reply();
            assert_eq!(at_the_end_of(refusal, &restarts), own, "no restart");
        }

        let wait = restarts.restart(0);
        let wait = tokio::spawn(wait.unless(|| async { Ok::<_, Refusal>(()) }));
        // The runtime has only this thread, and it has to answer first.
        while wait_for_it.try_recv().is_err() {
            tokio::task::yield_now().await;
        }
        let restarting = json!({"outcome": RESTARTING, "message": texts::RESTARTING});
        for refusal in due_to_a_restart() {
            let own = refusal.reply();
            assert_eq!(at_the_end_of(refusal, &restarts), restarting, "{own}");
        }
        // Mail may have the message of these. "Nothing was sent, try again" would
        // hide that a draft is left.
        for command in [Command::Send, Command::CreateDraft] {
            for refusal in due_to_a_restart() {
                let refusal = Refusal {
                    residual: Some(command),
                    ..refusal
                };
                let own = refusal.reply();
                assert_eq!(own["residual_message"], true);
                assert_eq!(at_the_end_of(refusal, &restarts), own);
            }
        }
        // And this one has another reason.
        let withdrawn = at_the_end_of(Refusal::new("withdrawn"), &restarts);
        assert_eq!(withdrawn["outcome"], "withdrawn");
        drop(go);
        assert!(matches!(wait.await.unwrap(), Ok(Ended::Restarted)));
    }
}
