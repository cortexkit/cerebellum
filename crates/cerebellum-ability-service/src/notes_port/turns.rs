//! One approved Notes change at a time; the final inspection and write use
//! the same worker job. Nothing remains on the worker while a card is open.

#[cfg(any(test, ability_fixtures))]
pub(crate) mod for_tests;
mod job;
#[cfg(test)]
mod tests;

use std::{
    future::Future,
    sync::{mpsc, Arc},
};

use cerebellum_ability::helper_server::pim_changes::{
    expected_result, ExpectedResult, InspectReply, Inspection,
};
use tokio::{
    sync::{oneshot, Mutex, OwnedMutexGuard},
    time::{sleep, sleep_until, timeout_at},
};

use crate::{
    ability::call::AbilityCall,
    ability_helper::change_turn::{
        ApplyOutcome, ChangeDeadline, ChangeStop, Handoff, HandoffEnd, NotSent, Registered,
    },
    ability_use::organizer::source::ChangeRequest,
};

pub(super) use job::{refused, ChangeDesk, Job};

type InspectionReply = Result<Box<Inspection>, ChangeStop>;
type End = Result<ApplyOutcome, ChangeStop>;
type Delivery = Box<dyn FnOnce(HandoffEnd) + Send>;

impl Handoff for Delivery {
    fn ended(self, end: HandoffEnd) {
        self(end);
    }
}

pub struct NotesTurns {
    queue: Box<dyn Fn(Job) -> Result<(), ChangeStop> + Send + Sync>,
    turn: Arc<Mutex<()>>,
}

impl NotesTurns {
    pub(super) fn new(
        queue: impl Fn(Job) -> Result<(), ChangeStop> + Send + Sync + 'static,
    ) -> Self {
        Self {
            queue: Box::new(queue),
            turn: Arc::default(),
        }
    }

    pub(crate) async fn inspect(
        &self,
        request: ChangeRequest,
        deadline: ChangeDeadline,
        gate: Arc<dyn AbilityCall>,
    ) -> Result<InspectReply, ChangeStop> {
        let inspection = timeout_at(
            deadline.last_start(),
            self.submit(request, deadline, gate, None)?,
        )
        .await
        .map_err(|_| ChangeStop::Expired)?
        .map_err(|_| unavailable())??;
        Ok(InspectReply::Inspected { inspection })
    }

    fn submit(
        &self,
        request: ChangeRequest,
        deadline: ChangeDeadline,
        gate: Arc<dyn AbilityCall>,
        final_turn: Option<FinalTurn>,
    ) -> Result<oneshot::Receiver<InspectionReply>, ChangeStop> {
        let (inspected, result) = oneshot::channel();
        (self.queue)(Job::new(request, deadline, gate, inspected, final_turn))?;
        Ok(result)
    }

    pub(crate) async fn take(
        self: &Arc<Self>,
        deadline: ChangeDeadline,
        gate: &dyn AbilityCall,
    ) -> Result<NotesTurn, ChangeStop> {
        let grant = self.turn.clone().lock_owned();
        tokio::pin!(grant);
        loop {
            if gate.stopped() {
                return Err(ChangeStop::Cancelled);
            }
            tokio::select! {
                biased;
                _ = sleep_until(deadline.last_start()) => return Err(ChangeStop::Expired),
                guard = &mut grant => return Ok(NotesTurn { source: self.clone(), deadline, guard }),
                _ = sleep(std::time::Duration::from_millis(20)) => {}
            }
        }
    }
}

pub(crate) struct NotesTurn {
    source: Arc<NotesTurns>,
    deadline: ChangeDeadline,
    guard: OwnedMutexGuard<()>,
}

impl NotesTurn {
    pub(crate) fn open_session(self) -> NotesSession {
        NotesSession {
            turn: Some(self),
            exchange: None,
        }
    }
}

struct FinalTurn {
    ready: Option<oneshot::Sender<()>>,
    permit: mpsc::Receiver<Registered<Delivery>>,
    outcome: oneshot::Sender<End>,
    _guard: OwnedMutexGuard<()>,
}

struct Exchange {
    ready: oneshot::Receiver<()>,
    permit: mpsc::SyncSender<Registered<Delivery>>,
    outcome: oneshot::Receiver<End>,
    expected: ExpectedResult,
}

pub(crate) struct NotesSession {
    turn: Option<NotesTurn>,
    exchange: Option<Exchange>,
}

impl NotesSession {
    pub(crate) async fn inspect(
        &mut self,
        request: ChangeRequest,
        gate: Arc<dyn AbilityCall>,
    ) -> Result<InspectReply, ChangeStop> {
        let change = job::decode(&request)?;
        let NotesTurn {
            source,
            deadline,
            guard,
        } = self.turn.take().ok_or_else(unavailable)?;
        let (ready, ready_rx) = oneshot::channel();
        let (permit_tx, permit) = mpsc::sync_channel(1);
        let (outcome, outcome_rx) = oneshot::channel();
        let final_turn = FinalTurn {
            ready: Some(ready),
            permit,
            outcome,
            _guard: guard,
        };
        let inspection = timeout_at(
            deadline.last_start(),
            source.submit(request, deadline, gate, Some(final_turn))?,
        )
        .await
        .map_err(|_| ChangeStop::Expired)?
        .map_err(|_| unavailable())??;
        let expected = expected_result(&change, &inspection)
            .map_err(|_| ChangeStop::SourceRefused("item_changed"))?;
        self.exchange = Some(Exchange {
            ready: ready_rx,
            permit: permit_tx,
            outcome: outcome_rx,
            expected,
        });
        Ok(InspectReply::Inspected { inspection })
    }

    pub(crate) async fn apply<H: Handoff, E>(
        mut self,
        expected: ExpectedResult,
        commit: impl Future<Output = Result<H, E>> + Send,
    ) -> Result<ApplyOutcome, NotSent<E>> {
        let Exchange {
            ready,
            permit,
            outcome,
            expected: fresh,
        } = self
            .exchange
            .take()
            .ok_or_else(|| NotSent::Stopped(unavailable()))?;
        if expected != fresh {
            return Err(NotSent::Stopped(ChangeStop::SourceRefused("item_changed")));
        }
        if ready.await.is_err() {
            return match outcome.await {
                Ok(Err(stop)) => Err(NotSent::Stopped(stop)),
                _ => Err(NotSent::Stopped(unavailable())),
            };
        }
        let handoff = commit.await.map_err(NotSent::Commit)?;
        let handoff: Delivery = Box::new(move |end| handoff.ended(end));
        // The channel is empty and has room for the one handoff. If the worker
        // already gave up, the undelivered registration is dropped as refused.
        if permit.try_send(Registered::new(handoff)).is_err() {
            return Err(NotSent::Stopped(ChangeStop::Expired));
        }
        outcome
            .await
            .unwrap_or(Ok(ApplyOutcome::Uncertain))
            .map_err(NotSent::Stopped)
    }
}

fn unavailable() -> ChangeStop {
    ChangeStop::SourceRefused("notes_unresponsive")
}
