use std::{collections::HashMap, future::Future, sync::Mutex};

use tokio::{sync::watch, task::JoinHandle};

use super::{reading, Reading, Row, State};
use crate::ability_helper::{permission_prompt::Start, Failure, PermissionStatus::*};

#[derive(Default)]
pub(crate) struct Tasks {
    state: Mutex<Slots>,
}

#[derive(Default)]
struct Slots {
    stopped: bool,
    flights: HashMap<Row, Flight>,
}

struct Flight {
    stop: watch::Sender<bool>,
    answer: watch::Receiver<Option<Reading>>,
    task: JoinHandle<()>,
}

impl Tasks {
    pub(super) async fn request<F: Future<Output = ()> + Send + 'static>(
        &self,
        row: Row,
        run: impl FnOnce(watch::Receiver<bool>, watch::Sender<Option<Reading>>) -> F,
    ) -> Reading {
        let mut answer = {
            let mut state = self.state.lock().unwrap();
            if state.stopped {
                return reading(row, State::Unknown);
            }
            state.flights.retain(|_, flight| !flight.task.is_finished());
            state
                .flights
                .entry(row)
                .or_insert_with(|| {
                    let (stop, stopping) = watch::channel(false);
                    let (send, answer) = watch::channel(None);
                    Flight {
                        stop,
                        answer,
                        task: tokio::spawn(run(stopping, send)),
                    }
                })
                .answer
                .clone()
        };
        let reply = answer
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|value| *value);
        reply.unwrap_or_else(|| reading(row, State::Unknown))
    }

    pub(crate) async fn stop_and_join(&self) {
        let flights = {
            let mut state = self.state.lock().unwrap();
            state.stopped = true;
            std::mem::take(&mut state.flights)
        };
        for flight in flights.values() {
            flight.stop.send_replace(true);
        }
        for (_, flight) in flights {
            let _ = flight.task.await;
        }
    }
}

// The watch sender belongs to the module, not to the worker or the route.
// Dropping the owner unexpectedly also tells the worker to stop.
pub(super) fn stopped(signal: &watch::Receiver<bool>) -> bool {
    *signal.borrow() || signal.has_changed().is_err()
}

pub(super) fn prompt_reading(row: Row, start: Start) -> Reading {
    let state = match start {
        Start::Prompting | Start::Settled(Undecided) => State::NotRequested,
        Start::Settled(Granted) => State::Granted,
        Start::Settled(Denied | Restricted | WriteOnly | PermissionMissing) => State::Denied,
        Start::Settled(SourceMissing)
        | Start::Failed(Failure::Unverified | Failure::RevisionMismatch) => State::Unavailable,
        Start::Settled(FormatUnrecognized) | Start::Failed(_) => State::Unknown,
    };
    reading(row, state)
}

#[cfg(test)]
mod tests;
