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

use cerebellum_ability::helper_server::pim_changes::{ApplyArgs, ExpectedResult};
use tokio::time::timeout_at;

use super::{approval::Finalized, *};
use crate::{
    ability_changes::store::withdrawals::ChangeHandoff,
    ability_helper::change_turn::{ApplyFrame, ChangeSession, NotSent},
    journal::store::JournalStore,
    terminal_arbiter::MutationDenied,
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
    async fn send(self, session: ChangeSession) -> Outcome {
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
        match session.apply(frame, admission.commit(by_rule)).await {
            Ok(outcome) => completion.applied(outcome),
            Err(NotSent::Commit(refusal)) => completion.refused(refusal),
            Err(NotSent::Stopped(stop)) => completion.refused(Refusal::new(match stop {
                ChangeStop::Cancelled => "cancelled",
                ChangeStop::Expired => "expired",
                ChangeStop::HelperUnavailable => "helper_unavailable",
            })),
        }
    }
}

impl Admission {
    /// The complete `apply`. No fact is left out to make it fit.
    fn apply_frame(
        &self,
        expected: ExpectedResult,
        approved: &Inspection,
    ) -> Result<ApplyFrame, Refusal> {
        let token = self.token().ok_or(Refusal::new("internal_error"))?;
        ApplyFrame::new(&PimChangeRequest::Apply {
            token,
            op: self.action.clone(),
            args: Box::new(ApplyArgs {
                input: self.input.clone(),
                expected,
                approved: approved.clone(),
            }),
            scope: json!({token.info().scope_key: self.picks(token)}),
        })
        .map_err(refused_frame)
    }

    /// Wait for the turn, take the helper from its readers and read the facts
    /// for the final check.
    async fn look_again(&self) -> Result<(ChangeSession, Box<Inspection>), Refusal> {
        let looked = async {
            let token = self.token().ok_or(Refusal::new("internal_error"))?;
            let frame = self.inspect_frame(token, &self.picks(token))?;
            let turn = tokio::select! {
                biased;
                _ = self.attempt.withdrawn() => return Err(Refusal::new("withdrawn")),
                turn = self.turns.take(self.deadline, &self.terminal) => turn,
            };
            let stopped = |stop| self.stopped_by(stop);
            let turn = turn.map_err(stopped)?;
            let mut session = turn.open_session(&self.terminal).await.map_err(stopped)?;
            let reply = session.inspect(&frame, &self.terminal).await;
            Ok((session, read(reply.map_err(stopped)?)?))
        };
        looked.await.map_err(|refusal| {
            // Whatever else went wrong, the person has ended the permission.
            if self.attempt.is_withdrawn() {
                Refusal::new("withdrawn")
            } else {
                refusal
            }
        })
    }

    /// Record the change and hand it over. The first byte of the `apply` must
    /// follow at once.
    async fn commit(self, by_rule: bool) -> Result<ChangeHandoff, Refusal> {
        #[cfg(test)]
        if let Some(hold) = &self.management.ability_access_fixture.before_change_commit {
            hold().await;
        }
        let cutoff = self.deadline.last_start();
        let browser = Arc::clone(&self.journal.browser);
        // Wait for the journal before taking the store locks, because nothing
        // may be awaited while they are held.
        let commit = browser
            .with_ability_journal(|journal| Ok(self.commit_under_locks(journal, by_rule, cutoff)));
        match timeout_at(cutoff, commit).await {
            Ok(Ok(committed)) => committed,
            Ok(Err(_)) => Err(Refusal::new("internal_error")),
            Err(_) => Err(Refusal::new("expired")),
        }
    }

    fn commit_under_locks(
        self,
        journal: Option<&mut JournalStore>,
        by_rule: bool,
        cutoff: Instant,
    ) -> Result<ChangeHandoff, Refusal> {
        let live = || !self.terminal.gate.stopped();
        let (changes, grant) = lock_permitted(&self.management, &self.grant, &self.attempt, &live)?;
        self.check_call(cutoff)?;
        let withdrawn = || Refusal::new("withdrawn");
        // A removal from another device may still be on its way here.
        let drain = &self.management.agent_grants().revoke_drain;
        let revocations_are_current = |ready: bool| {
            if by_rule && !ready {
                Err(withdrawn())
            } else {
                Ok(())
            }
        };
        revocations_are_current(drain.ready())?;
        // From here on, a stop of the call answers that the change may have
        // been made.
        self.terminal
            .gate
            .begin_mutation_checked()
            .map_err(|denied| match denied {
                MutationDenied::OrdinaryGrant | MutationDenied::Invocation => withdrawn(),
                MutationDenied::Desk | MutationDenied::Stopped => self.stopped(),
            })?;

        let Journal {
            identity,
            mut row,
            change,
            ..
        } = self.journal;
        change.add_to(&mut row);
        if !by_rule {
            row["review_id"] = json!(self.review_id.get());
        }
        let grants = self.management.ability_grants.as_ref();
        let (agent, ability) = (&self.grant.agent_id, &self.grant.ability);
        grants
            .ok_or(Refusal::new("changes_unavailable"))?
            .with_current_stamp(agent, ability, self.stamp, |unchanged| {
                if !unchanged {
                    return Err(withdrawn());
                }
                if let Some(journal) = journal {
                    journal
                        .commit_policy_event(super::super::journal_row(
                            identity,
                            row,
                            "dispatch_committed",
                        ))
                        .map_err(|_| Refusal::new("internal_error"))?;
                }
                self.terminal.witness.mark_committed();
                #[cfg(test)]
                if let Some(run) = &self.management.ability_access_fixture.after_change_commit {
                    run();
                }
                drain.while_checking_ready(|ready| {
                    revocations_are_current(ready)?;
                    // Writing the row took time.
                    if Instant::now() >= cutoff {
                        return Err(Refusal::new("expired"));
                    }
                    changes
                        .hand_over(self.attempt, Some(&grant))
                        .map_err(refused_attempt)
                })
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
        if self.route.in_flight.is_none()
            || !self.route.bind.present(channel, epoch)
            || self.guard.check_grant().is_err()
        {
            return Err(Refusal::new("withdrawn"));
        }
        Ok(())
    }
}
