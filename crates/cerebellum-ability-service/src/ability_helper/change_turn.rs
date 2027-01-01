//! One organizer change at a time for this computer.
//!
//! A change to Calendar, Reminders or Contacts takes the turn, then the PIM
//! helper session, and keeps both until its `apply` can no longer save. The
//! first `inspect`, the one a card is built from, takes no turn, so an open
//! card never holds up another change.
//!
//! Locks are always taken in this order: change turn, helper session,
//! `ability-changes` store, grant store. The types here enforce the first
//! part: only a [`ChangeTurn`] opens a [`ChangeSession`], and the store locks
//! belong in the `commit` passed to [`ChangeSession::apply`]. Saving or
//! removing a permission takes only the store locks, so it never waits here.

use std::{future::Future, io, pin::pin, sync::Arc, time::Duration};

use cerebellum_ability::{
    changes::Operation,
    helper_server::pim_changes::{
        ApplyReply, ChangeRefusal, InspectReply, PimChangeRequest, CHANGE_REQUEST_MAX,
    },
    ids::validate_id,
};
use tokio::{
    io::AsyncWriteExt,
    sync::{oneshot, watch, Mutex, OwnedMutexGuard},
    time::{sleep, sleep_until, timeout_at, Instant},
};

use super::{
    read_frame, receive, stop_process, terminate, until, Channel, ExchangeGuard, Failure, Manager,
    Process, Reply, Session, REPLY_MAX, STOP_POLL,
};
use crate::{
    ability::call::AbilityCall,
    ability_source::{UnitKind, SOURCE_LIMIT},
};

#[cfg(test)]
mod tests;

/// A helper left behind by a crashed host can still be saving, and this host
/// can't watch it. It gives up on its store after 8 seconds and then exits.
const STARTUP_HOLD: Duration = Duration::from_secs(10);
const _: () =
    assert!(STARTUP_HOLD.as_secs() > cerebellum_ability::helper_server::STORE_LIMIT.as_secs());

/// The pause before trying again to observe an exit after a failed attempt.
const EXIT_RETRY: Duration = Duration::from_secs(1);

/// When the call must have been answered. An `apply` may take the whole source
/// limit, so it has to start that much earlier.
#[derive(Clone, Copy)]
pub(crate) struct ChangeDeadline {
    call: Instant,
    last_start: Instant,
}

impl ChangeDeadline {
    pub(crate) fn new(call: Instant) -> Self {
        Self {
            call,
            // A clock too young to subtract from leaves no time to start.
            last_start: call
                .checked_sub(SOURCE_LIMIT)
                .unwrap_or_else(|| Instant::now().min(call)),
        }
    }

    /// Check this again under the store locks, after the journal commit.
    pub(crate) fn last_start(self) -> Instant {
        self.last_start
    }

    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    pub(crate) fn call_end(self) -> Instant {
        self.call
    }

    /// The end of an exchange that starts now and must leave time to apply.
    fn inspect_by(self) -> Instant {
        self.last_start.min(Instant::now() + SOURCE_LIMIT)
    }

    fn stop(self, error: Failure) -> ChangeStop {
        match error {
            Failure::Stopped => ChangeStop::Cancelled,
            Failure::TimedOut if Instant::now() >= self.last_start => ChangeStop::Expired,
            _ => ChangeStop::HelperUnavailable,
        }
    }
}

/// Why a change ended before anything was sent that could save.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChangeStop {
    Cancelled,
    Expired,
    HelperUnavailable,
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    SourceRefused(&'static str),
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum FrameError {
    /// Not a valid request of the expected method.
    Invalid,
    TooLarge,
}

/// A serialized `inspect`. It can't hold an `apply`, which needs the turn.
pub(crate) struct InspectFrame(Vec<u8>);

impl InspectFrame {
    pub(crate) fn new(request: &PimChangeRequest) -> Result<Self, FrameError> {
        if !matches!(request, PimChangeRequest::Inspect { .. }) || request.decode().is_err() {
            return Err(FrameError::Invalid);
        }
        encode(request).map(Self)
    }
}

/// A serialized `apply`, so that an oversized one is refused before a card is
/// shown and before the journal records it.
pub(crate) struct ApplyFrame {
    bytes: Vec<u8>,
    operation: Operation,
    /// The item to delete. A deletion is confirmed by its id alone.
    deletes: Option<String>,
}

impl ApplyFrame {
    pub(crate) fn new(request: &PimChangeRequest) -> Result<Self, FrameError> {
        if !matches!(request, PimChangeRequest::Apply { .. }) {
            return Err(FrameError::Invalid);
        }
        let (change, _) = request.decode().map_err(|_| FrameError::Invalid)?;
        let operation = change.operation();
        let deletes = matches!(
            operation,
            Operation::RemindersDelete | Operation::EventsDelete | Operation::ContactsDelete
        )
        .then(|| change.existing().map(|item| item.id.clone()))
        .flatten();
        Ok(Self {
            bytes: encode(request)?,
            operation,
            deletes,
        })
    }

    /// The result of a reply that proves the helper has finished with this
    /// change. Any other reply leaves open whether it still saves.
    fn finished(&self, reply: Reply) -> Option<ApplyOutcome> {
        let Reply::Result { value } = reply else {
            return None;
        };
        match serde_json::from_value(value).ok()? {
            ApplyReply::Done {
                id,
                revision,
                added_alerts,
            } => {
                let matches_change = match &self.deletes {
                    Some(deleted) => *deleted == id && revision.is_none() && !added_alerts,
                    None => {
                        validate_id("id", &id).is_ok()
                            && revision.is_some()
                            && (!added_alerts || self.operation.is_create())
                    }
                };
                matches_change.then_some(ApplyOutcome::Done {
                    id,
                    revision,
                    added_alerts,
                })
            }
            ApplyReply::Refused { code } => Some(ApplyOutcome::Refused(code)),
            ApplyReply::Unknown => None,
        }
    }
}

fn encode(request: &PimChangeRequest) -> Result<Vec<u8>, FrameError> {
    let mut frame = vec![0; 4];
    serde_json::to_writer(&mut frame, request).map_err(|_| FrameError::Invalid)?;
    let length = frame.len() - 4;
    if length > CHANGE_REQUEST_MAX {
        return Err(FrameError::TooLarge);
    }
    frame[..4].copy_from_slice(&(length as u32).to_be_bytes());
    Ok(frame)
}

/// The result of an `apply` of which at least one byte was written.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApplyOutcome {
    Done {
        id: String,
        revision: Option<String>,
        added_alerts: bool,
    },
    Refused(ChangeRefusal),
    Uncertain,
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    NotesAppended {
        id: String,
        revision: String,
        added_as: cerebellum_ability::helper_server::pim_changes::NoteListItem,
    },
}

#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
impl ApplyOutcome {
    pub(crate) fn saved(&self) -> bool {
        matches!(self, Self::Done { .. } | Self::NotesAppended { .. })
    }
}

/// Why an `apply` was not sent at all. Nothing was changed.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum NotSent<E> {
    /// The final checks refused it.
    Commit(E),
    Stopped(ChangeStop),
}

use cerebellum_permissions::ability_grants::organizer::ChangeHandoff;
pub(crate) use cerebellum_permissions::ability_grants::organizer::HandoffEnd;

/// The registration made at the end of the commit, for permission withdrawals
/// to wait on. It lasts as long as the turn, which after an uncertain result
/// is longer than the call.
pub(crate) trait Handoff: Send + 'static {
    /// Called exactly once, just before the session and the turn are released.
    fn ended(self, end: HandoffEnd);
}

impl Handoff for ChangeHandoff {
    fn ended(self, end: HandoffEnd) {
        ChangeHandoff::ended(self, end);
    }
}

pub(crate) struct Registered<H: Handoff> {
    handoff: Option<H>,
    sent: bool,
}

impl<H: Handoff> Registered<H> {
    pub(crate) fn new(handoff: H) -> Self {
        Self {
            handoff: Some(handoff),
            sent: false,
        }
    }

    pub(crate) fn mark_sent(&mut self) {
        self.sent = true;
    }

    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    pub(crate) fn was_sent(&self) -> bool {
        self.sent
    }

    pub(crate) fn end(mut self, end: HandoffEnd) {
        if let Some(handoff) = self.handoff.take() {
            handoff.ended(end);
        }
    }
}

impl<H: Handoff> Drop for Registered<H> {
    fn drop(&mut self) {
        if let Some(handoff) = self.handoff.take() {
            handoff.ended(if self.sent {
                HandoffEnd::Uncertain
            } else {
                HandoffEnd::Refused
            });
        }
    }
}

/// The turn for this computer. Create it when the host starts.
pub struct ChangeTurns {
    helper: Arc<Manager>,
    turn: Arc<Mutex<()>>,
    opens_at: Instant,
    /// A helper that may still be saving has not been seen to exit.
    unreaped: watch::Sender<bool>,
}

impl ChangeTurns {
    pub(crate) fn new(helper: Arc<Manager>) -> Self {
        assert_eq!(helper.kind, UnitKind::Pim);
        Self {
            helper,
            turn: Arc::default(),
            opens_at: Instant::now() + STARTUP_HOLD,
            unreaped: watch::channel(false).0,
        }
    }

    /// A host that has been running long enough for its first change.
    #[cfg(any(test, ability_fixtures))]
    pub(crate) fn past_startup(helper: Arc<Manager>) -> Self {
        Self {
            opens_at: Instant::now(),
            ..Self::new(helper)
        }
    }

    /// How many changes wait for the turn while another one has it.
    #[cfg(any(test, ability_fixtures))]
    pub fn queued_for_test(&self) -> usize {
        // This field, the running change and each waiting change hold the lock.
        Arc::strong_count(&self.turn).saturating_sub(2)
    }

    /// Read the item for a card. This shares the session with reads and needs
    /// no turn.
    pub(crate) async fn inspect(
        &self,
        frame: &InspectFrame,
        deadline: ChangeDeadline,
        gate: &dyn AbilityCall,
    ) -> Result<InspectReply, ChangeStop> {
        self.check_reaped()?;
        let mut session = self
            .helper
            .lock_session(deadline.last_start, gate)
            .await
            .map_err(|error| deadline.stop(error))?;
        // The change that held the session may have left its helper running.
        self.check_reaped()?;
        self.helper
            .inspect(&mut session, frame, deadline.inspect_by(), gate)
            .await
            .map_err(|error| deadline.stop(error))
    }

    /// Queue for the turn. Call this only once the change is approved, never
    /// while a card is open.
    pub(crate) async fn take(
        self: &Arc<Self>,
        deadline: ChangeDeadline,
        gate: &dyn AbilityCall,
    ) -> Result<ChangeTurn, ChangeStop> {
        let mut unreaped = self.unreaped.subscribe();
        let mut left_running = pin!(async {
            let _ = unreaped.wait_for(|unreaped| *unreaped).await;
        });
        let mut turn = pin!(async {
            let turn = self.turn.clone().lock_owned().await;
            sleep_until(self.opens_at).await;
            turn
        });
        loop {
            if gate.stopped() {
                return Err(ChangeStop::Cancelled);
            }
            tokio::select! {
                biased;
                _ = &mut left_running => return Err(ChangeStop::HelperUnavailable),
                _ = sleep_until(deadline.last_start) => return Err(ChangeStop::Expired),
                turn = &mut turn => return Ok(ChangeTurn {
                    turns: self.clone(),
                    deadline,
                    _turn: turn,
                }),
                _ = sleep(STOP_POLL) => {}
            }
        }
    }

    fn check_reaped(&self) -> Result<(), ChangeStop> {
        if *self.unreaped.borrow() {
            Err(ChangeStop::HelperUnavailable)
        } else {
            Ok(())
        }
    }
}

/// The right to run the one change. Dropping it lets the next one start.
pub(crate) struct ChangeTurn {
    turns: Arc<ChangeTurns>,
    deadline: ChangeDeadline,
    _turn: OwnedMutexGuard<()>,
}

impl ChangeTurn {
    /// Take the helper from all readers, started and verified. They wait until
    /// the session is dropped or its `apply` has ended.
    pub(crate) async fn open_session(
        self,
        gate: &dyn AbilityCall,
    ) -> Result<ChangeSession, ChangeStop> {
        let deadline = self.deadline;
        let mut session = self
            .turns
            .helper
            .lock_session(deadline.last_start, gate)
            .await
            .map_err(|error| deadline.stop(error))?;
        self.turns
            .helper
            .open(&mut session, deadline.inspect_by(), gate)
            .await
            .map_err(|error| deadline.stop(error))?;
        Ok(ChangeSession {
            session,
            turn: self,
        })
    }
}

/// The turn and the helper session together. Dropping it before anything was
/// sent leaves a healthy helper running for the next request.
pub(crate) struct ChangeSession {
    // Fields drop in order, so the session is free before the next turn.
    session: OwnedMutexGuard<Session>,
    turn: ChangeTurn,
}

impl ChangeSession {
    /// Read the fresh facts for the final check.
    pub(crate) async fn inspect(
        &mut self,
        frame: &InspectFrame,
        gate: &dyn AbilityCall,
    ) -> Result<InspectReply, ChangeStop> {
        let deadline = self.turn.deadline;
        self.turn
            .turns
            .helper
            .inspect(&mut self.session, frame, deadline.inspect_by(), gate)
            .await
            .map_err(|error| deadline.stop(error))
    }

    /// Commit the change, then send it once.
    ///
    /// `commit` takes the store locks, rechecks the permissions and the start
    /// time, records the change in the journal, registers the handoff and
    /// releases the locks. It must not await anything after registering. The
    /// first byte follows with nothing in between.
    /// From then on the exchange runs on its own: dropping this future or
    /// stopping the call no longer ends it. Before that, dropping it settles
    /// a registered handoff as refused.
    pub(crate) async fn apply<H: Handoff, E>(
        mut self,
        frame: ApplyFrame,
        commit: impl Future<Output = Result<H, E>> + Send,
    ) -> Result<ApplyOutcome, NotSent<E>> {
        let mut registered = Registered::new(commit.await.map_err(NotSent::Commit)?);
        let ChangeDeadline { call, last_start } = self.turn.deadline;
        if Instant::now() >= last_start {
            return Err(NotSent::Stopped(ChangeStop::Expired));
        }
        let Some(process) = self.session.process.as_mut() else {
            return Err(NotSent::Stopped(ChangeStop::HelperUnavailable));
        };
        // A single write either reports how many bytes it took or, when it
        // fails or is abandoned, took none.
        let written = match timeout_at(last_start, process.channel().write(&frame.bytes)).await {
            Ok(Ok(written)) if written > 0 => written,
            failed => {
                // This helper takes no input. It has nothing to save, so leave
                // its cleanup to the owner instead of waiting for the exit.
                drop(self.session.process.take());
                self.session.last_reply = None;
                return Err(NotSent::Stopped(if failed.is_err() {
                    ChangeStop::Expired
                } else {
                    ChangeStop::HelperUnavailable
                }));
            }
        };
        registered.mark_sent();
        let deadline = call.min(Instant::now() + SOURCE_LIMIT);
        let (answer, answered) = oneshot::channel();
        tokio::spawn(self.finish(registered, frame, written, deadline, answer));
        Ok(answered.await.unwrap_or(ApplyOutcome::Uncertain))
    }

    async fn finish<H: Handoff>(
        self,
        registered: Registered<H>,
        frame: ApplyFrame,
        written: usize,
        deadline: Instant,
        answer: oneshot::Sender<ApplyOutcome>,
    ) {
        let Self { mut session, turn } = self;
        let process = session.process.as_mut().expect("written to helper");
        let reply = timeout_at(
            deadline,
            finish_exchange(process.channel(), &frame.bytes[written..]),
        )
        .await;
        let finished = match reply {
            Ok(Ok(reply)) => frame.finished(reply),
            _ => None,
        };
        let Some(outcome) = finished else {
            // The answer doesn't wait for the exit. The turn does.
            let _ = answer.send(ApplyOutcome::Uncertain);
            retire_helper(session, &turn.turns).await;
            registered.end(HandoffEnd::Uncertain);
            return;
        };
        turn.turns.helper.mark_idle(&mut session);
        registered.end(if matches!(outcome, ApplyOutcome::Done { .. }) {
            HandoffEnd::Done
        } else {
            HandoffEnd::Refused
        });
        drop(session);
        drop(turn);
        let _ = answer.send(outcome);
    }
}

/// Write the rest of the frame and read its reply. The caller bounds the time.
async fn finish_exchange(channel: &mut dyn Channel, rest: &[u8]) -> io::Result<Reply> {
    channel.write_all(rest).await?;
    channel.flush().await?;
    read_frame(channel, REPLY_MAX).await
}

/// Kill the helper and return once it has exited. If that takes too long,
/// readers get the session back and can start another helper, while every
/// change is refused until this one is gone.
async fn retire_helper(mut session: OwnedMutexGuard<Session>, turns: &ChangeTurns) {
    session.last_reply = None;
    let process = session.process.take().expect("written to helper");
    if let Some(process) = stop_process(process, true).await {
        turns.unreaped.send_replace(true);
        drop(session);
        watch_exit(process).await;
        turns.unreaped.send_replace(false);
    }
}

/// Every return from here proves that the process has exited.
async fn watch_exit(mut process: Box<dyn Process>) {
    while process.reap().await.is_err() {
        sleep(EXIT_RETRY).await;
    }
}

impl Manager {
    /// Start and verify the helper now, so that nothing of that is left for
    /// the time between the final check and the save.
    async fn open(
        &self,
        session: &mut Session,
        deadline: Instant,
        gate: &dyn AbilityCall,
    ) -> Result<(), Failure> {
        let mut guard = ExchangeGuard {
            session: &mut *session,
            armed: true,
        };
        let opened = self.ensure_started(guard.session, deadline, gate).await;
        guard.armed = false;
        drop(guard);
        self.settle(session, opened).await
    }

    async fn inspect(
        &self,
        session: &mut Session,
        frame: &InspectFrame,
        deadline: Instant,
        gate: &dyn AbilityCall,
    ) -> Result<InspectReply, Failure> {
        let mut guard = ExchangeGuard {
            session: &mut *session,
            armed: true,
        };
        let inspected = async {
            let session = &mut *guard.session;
            self.ensure_started(session, deadline, gate).await?;
            let stopped = || gate.stopped();
            let channel = session.process.as_mut().expect("started helper").channel();
            until(
                async {
                    channel.write_all(&frame.0).await?;
                    channel.flush().await
                },
                deadline,
                &stopped,
                true,
            )
            .await?
            .map_err(|_| Failure::Failed)?;
            match receive(session, deadline, &stopped, true).await? {
                Reply::Result { value } => {
                    serde_json::from_value(value).map_err(|_| Failure::Failed)
                }
                _ => Err(Failure::Failed),
            }
        }
        .await;
        guard.armed = false;
        drop(guard);
        self.settle(session, inspected).await
    }

    /// The cleanup every read gets: a failed exchange ends the helper.
    async fn settle<T>(
        &self,
        session: &mut Session,
        result: Result<T, Failure>,
    ) -> Result<T, Failure> {
        if result.is_ok() {
            self.mark_idle(session);
        } else {
            terminate(session, true).await;
        }
        result
    }

    fn mark_idle(&self, session: &mut Session) {
        session.last_reply = Some(Instant::now());
        self.expire_idle();
    }
}
