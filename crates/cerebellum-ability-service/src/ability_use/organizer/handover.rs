//! The last steps of an admitted change: the card, the final check against
//! facts read in the session that then sends the change, and the one `apply`.
//!
//! The change turn and the helper session are held from the final check until
//! the `apply` can no longer save, so no other change and no read can come in
//! between. The commit runs under the locks that a withdrawal of the permission
//! takes. A withdrawal therefore either refuses the change or waits for it.
//!
//! A change is refused only if no byte of its `apply` was written or the helper
//! said that it saved nothing. It is never sent again.

use cerebellum_ability::helper_server::pim_changes::ExpectedResult;
use cerebellum_core::activity::{Begun, Code};
use cerebellum_core::call::MutationDenied;

use super::{
    approval::{refusal_of_stop, Finalized},
    source::{ApplyChange, OpenChange},
    *,
};
#[cfg(any(test, ability_fixtures))]
use crate::ability_helper::change_turn::ApplyOutcome;
use crate::{
    ability_grants::organizer::{ChangeHandoff, HandoffError},
    ability_helper::change_turn::NotSent,
};

pub(super) async fn finish(admitted: Admitted) -> Outcome {
    // Nobody is asked about a change that is too large to send.
    let sendable = admitted
        .admission
        .apply_frame(admitted.expected.clone(), &admitted.inspection);
    if let Err(refusal) = sendable {
        return Outcome::ChangeRefused(refusal);
    }
    let approved = match admitted.ask().await {
        Ok(approved) => approved,
        Err(refusal) => return Outcome::ChangeRefused(refusal),
    };
    let (session, fresh) = match approved.admission().look_again().await {
        Ok(opened) => opened,
        Err(refusal) => return approved.refused(refusal),
    };
    match approved.finalize(fresh) {
        Ok(finalized) => finalized.send(session).await,
        Err(refusal) => Outcome::ChangeRefused(refusal),
    }
}

impl Finalized {
    #[cfg(any(test, ability_fixtures))]
    pub(crate) async fn apply_for_test(self, run: impl FnOnce() -> ApplyOutcome) -> Outcome {
        use crate::ability_grants::organizer::HandoffEnd;

        let mut begun = None;
        let handoff = match self.admission.commit(self.by_rule, &mut begun).await {
            Ok(handoff) => handoff,
            Err(refusal) => return self.completion.refused(refusal),
        };
        let applied = run();
        handoff.ended(match applied {
            ApplyOutcome::Done { .. } => HandoffEnd::Done,
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            ApplyOutcome::NotesAppended { .. } => HandoffEnd::Done,
            ApplyOutcome::Refused(_) => HandoffEnd::Refused,
            ApplyOutcome::Uncertain => HandoffEnd::Uncertain,
        });
        let outcome = self.completion.applied(applied);
        if let Some(begun) = begun {
            begun.end(Code::new(outcome.code()));
        }
        outcome
    }

    async fn send(self, session: OpenChange) -> Outcome {
        let Self {
            admission,
            inspection,
            expected,
            by_rule,
            completion,
        } = self;
        let _running = admission.route.in_flight.clone();
        // The helper compares every fact it gets, so it gets the fresh ones.
        let frame = match admission.apply_frame(expected, &inspection) {
            Ok(frame) => frame,
            Err(refusal) => return completion.refused(refusal),
        };
        let mut begun = None;
        let reply = match session
            .apply(frame, admission.commit(by_rule, &mut begun))
            .await
        {
            Ok(outcome) => completion.applied(outcome),
            Err(NotSent::Commit(refusal)) => completion.refused(refusal),
            Err(NotSent::Stopped(stop)) => completion.refused(Refusal::new(match stop {
                ChangeStop::Cancelled => "cancelled",
                ChangeStop::Expired => "expired",
                ChangeStop::HelperUnavailable => "helper_unavailable",
                #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
                ChangeStop::SourceRefused(code) => code,
            })),
        };
        if let Some(begun) = begun {
            begun.end(Code::new(reply.code()));
        }
        reply
    }
}

impl Admission {
    /// The complete `apply`. No fact is left out to make it fit.
    fn apply_frame(
        &self,
        expected: ExpectedResult,
        approved: &Inspection,
    ) -> Result<ApplyChange, Refusal> {
        let token = self.token().ok_or(Refusal::new("internal_error"))?;
        self.turns
            .apply_frame(self.request(token, self.picks(token)), expected, approved)
            .map_err(refused_frame)
    }

    /// Wait for the turn, take the helper from its readers and read the facts
    /// for the final check.
    async fn look_again(&self) -> Result<(OpenChange, Box<Inspection>), Refusal> {
        let looked = async {
            let token = self.token().ok_or(Refusal::new("internal_error"))?;
            let frame = self.inspect_frame(token, &self.picks(token))?;
            let turn = tokio::select! {
                biased;
                _ = self.permission.withdrawn() => return Err(Refusal::new("withdrawn")),
                turn = self.turns.take(self.deadline, self.terminal.as_ref()) => turn,
            };
            let stopped = |stop| self.stopped_by(stop);
            let turn = turn.map_err(stopped)?;
            let mut session = turn
                .open_session(self.terminal.as_ref())
                .await
                .map_err(stopped)?;
            let reply = session.inspect(&frame, &self.terminal).await;
            Ok((session, read(reply.map_err(stopped)?)?))
        };
        looked.await.map_err(|refusal| {
            // Whatever else went wrong, the person has ended the permission.
            if self.permission.is_withdrawn() {
                Refusal::new("withdrawn")
            } else {
                refusal
            }
        })
    }

    /// Hand off with the current permission and no audit write in the way.
    async fn commit(
        self,
        by_rule: bool,
        begun: &mut Option<Begun>,
    ) -> Result<ChangeHandoff, Refusal> {
        #[cfg(any(test, ability_fixtures))]
        if let Some(hold) = &self.fixture.before_change_commit {
            hold().await;
        }
        let cutoff = self.deadline.last_start();
        self.check_call(cutoff)?;
        if self.guard.check_grant().is_err() {
            return Err(Refusal::new("withdrawn"));
        }
        // Checking the ordinary grants and the desk may read their stores.
        // Only consuming the checked mutation belongs inside the change locks.
        let checked = Arc::clone(&self.terminal)
            .check_mutation(cutoff)
            .map_err(|denied| match denied {
                MutationDenied::OrdinaryGrant | MutationDenied::Invocation => {
                    Refusal::new("withdrawn")
                }
                MutationDenied::Desk | MutationDenied::Stopped => {
                    Refusal::new(self.stop_code().unwrap_or("cancelled"))
                }
            })?;
        let terminal = &self.terminal;
        let route = &self.route;
        let stopped = || refusal_of_stop(terminal.as_ref(), self.cancel.as_ref());
        self.grants
            .hand_over(
                self.permission,
                by_rule,
                &self.agent_grants,
                || !terminal.stopped(),
                || {
                    if let Some(code) = stopped() {
                        return Err(Refusal::new(code));
                    }
                    let (channel, epoch) = route.address;
                    if route.in_flight.is_none() || !route.bind.present(channel, epoch) {
                        return Err(Refusal::new("withdrawn"));
                    }
                    checked.begin(cutoff).map_err(|denied| match denied {
                        MutationDenied::OrdinaryGrant | MutationDenied::Invocation => {
                            Refusal::new("withdrawn")
                        }
                        MutationDenied::Desk | MutationDenied::Stopped => {
                            Refusal::new(stopped().unwrap_or("cancelled"))
                        }
                    })?;
                    *begun = Some(self.activity.begin());
                    terminal.witness().mark_committed();
                    #[cfg(any(test, ability_fixtures))]
                    if let Some(run) = &self.fixture.after_change_commit {
                        run();
                    }
                    if Instant::now() >= cutoff {
                        return Err(Refusal::new("expired"));
                    }
                    Ok(())
                },
            )
            .map_err(|error| match error {
                HandoffError::Permission(error) => change_error(error),
                HandoffError::LastCheck(refusal) => refusal,
            })
    }

    /// Whether the call is still the one the change was admitted for.
    fn check_call(&self, cutoff: Instant) -> Result<(), Refusal> {
        if let Some(code) = self.stop_code() {
            return Err(Refusal::new(code));
        }
        if Instant::now() >= cutoff {
            return Err(Refusal::new("expired"));
        }
        let (channel, epoch) = self.route.address;
        if self.route.in_flight.is_none() || !self.route.bind.present(channel, epoch) {
            return Err(Refusal::new("withdrawn"));
        }
        Ok(())
    }
}
