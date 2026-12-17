//! Whether Entorhinal is still bringing an agent here from another computer.
//!
//! An agent that moves computers carries its private-content flags in the
//! move's cut. Until this computer has imported that cut, the absence of local
//! flags proves nothing: the agent may have read private content elsewhere.
//! Entorhinal knows which agents are still waiting for a cut and answers
//! `agent.waiting_for` on its management route. A private-content query treats
//! an agent as unflagged only when that answer is a plain `waiting: false` for
//! exactly the agent it asked about; anything else keeps the content private.

use super::Participant;
use crate::ability_catalog::{
    reader::{CallError, CatalogReadRoute},
    route::CatalogOpener,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use tokio::time::{timeout_at, Instant};

pub(crate) const METHOD: &str = "agent.waiting_for";
/// The refusal Entorhinal sends while its waiting table can't be read.
const STORE_UNAVAILABLE: &str = "store_unavailable";

/// Where a participant learns whether a move is still arriving.
#[derive(Clone)]
pub(crate) enum Source {
    /// A participant no move can reach, such as the in-memory one an isolated
    /// test builds. Queries answer from local flags alone.
    Isolated,
    /// A durable participant whose route was never configured. Every agent
    /// counts as possibly waiting, so queries answer private.
    Unwired,
    /// A durable participant that asks Entorhinal over this route.
    Wired(Arc<dyn CatalogOpener>),
}

/// What Entorhinal answered for one agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Waiting {
    /// No move is bringing this agent's data here.
    NotWaiting,
    /// A move's cut has not been imported yet. A late import goes ahead only
    /// for this cut; the time it began is kept for callers that will want to
    /// name the pending move.
    Pending {
        cut_id: String,
        #[cfg_attr(not(test), allow(dead_code))]
        since_ms: Option<u64>,
    },
}

/// Why no answer could be read. Every one of these counts as possibly waiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unread {
    /// The shared deadline passed before an answer arrived.
    Deadline,
    /// The route could not be opened, or broke during the query.
    Route,
    /// Entorhinal refused the call, for example because it does not know the
    /// method or does not admit this caller.
    Refused,
    /// Entorhinal answered `store_unavailable`: its waiting table can't be
    /// read yet, as right after it starts. Retrying later can succeed.
    StoreUnavailable,
    /// The answer named a different agent.
    OtherAgent,
    /// The answer was not one of the two shapes read here, or contradicted
    /// itself, such as `waiting: false` with a cut.
    Malformed,
}

impl Participant {
    /// Use `opener` to ask Entorhinal which agents are waiting for a move.
    pub(crate) fn set_waiting_route(&self, opener: Arc<dyn CatalogOpener>) {
        *self.waiting.lock().unwrap() = Source::Wired(opener);
    }

    pub(crate) fn waiting_source(&self) -> Source {
        self.waiting.lock().unwrap().clone()
    }

    /// An in-memory participant that behaves like a durable one whose
    /// waiting route was never configured.
    #[cfg(test)]
    pub(crate) fn unwired_for_test() -> Self {
        let participant = Self::in_memory();
        *participant.waiting.lock().unwrap() = Source::Unwired;
        participant
    }
}

/// Reads `agent.waiting_for` for several agents over one route, opened on the
/// first read, with every step bounded by one absolute deadline.
pub(crate) struct WaitingReader {
    opener: Arc<dyn CatalogOpener>,
    route: Option<Box<dyn CatalogReadRoute>>,
    opened: bool,
    deadline: Instant,
}

impl WaitingReader {
    pub(crate) fn new(opener: Arc<dyn CatalogOpener>, deadline: Instant) -> Self {
        Self {
            opener,
            route: None,
            opened: false,
            deadline,
        }
    }

    pub(crate) async fn read(&mut self, agent_id: &str) -> Result<Waiting, Unread> {
        self.check_deadline()?;
        if self.route.is_none() {
            // One route per query: a route that failed or broke is not
            // reopened, so a query never pays for a second connection.
            if self.opened {
                return Err(Unread::Route);
            }
            self.opened = true;
            let route = timeout_at(self.deadline, self.opener.open())
                .await
                .map_err(|_| Unread::Deadline)?
                .map_err(|_| Unread::Route)?;
            self.route = Some(route);
            self.check_deadline()?;
        }
        let route = self.route.as_mut().expect("the route was opened above");
        let reply = timeout_at(
            self.deadline,
            route.call(METHOD, json!({ "agent_id": agent_id })),
        )
        .await;
        let reply = match reply {
            Err(_) => {
                self.route = None;
                return Err(Unread::Deadline);
            }
            Ok(Err(CallError::Transport)) => {
                self.route = None;
                return Err(Unread::Route);
            }
            Ok(Err(CallError::Refused(code, _))) if code == STORE_UNAVAILABLE => {
                return Err(Unread::StoreUnavailable)
            }
            Ok(Err(CallError::Refused(..))) => return Err(Unread::Refused),
            Ok(Ok(reply)) => reply,
        };
        self.check_deadline()?;
        decode(agent_id, &reply)
    }

    fn check_deadline(&self) -> Result<(), Unread> {
        if Instant::now() >= self.deadline {
            return Err(Unread::Deadline);
        }
        Ok(())
    }
}

/// Reads the unwrapped result of `agent.waiting_for` for `agent_id`. Only
/// `{"agent_id", "waiting": false}` and `{"agent_id", "waiting": true,
/// "cut_id", optional "since_ms"}` are accepted; extra fields, a `null` where
/// a value belongs, or a cut on a `waiting: false` answer are malformed.
pub(crate) fn decode(agent_id: &str, reply: &Value) -> Result<Waiting, Unread> {
    let object = reply.as_object().ok_or(Unread::Malformed)?;
    if object.keys().any(|field| {
        !matches!(
            field.as_str(),
            "agent_id" | "waiting" | "cut_id" | "since_ms"
        )
    }) {
        return Err(Unread::Malformed);
    }
    match object.get("agent_id") {
        Some(Value::String(id)) if id == agent_id => {}
        Some(Value::String(_)) => return Err(Unread::OtherAgent),
        _ => return Err(Unread::Malformed),
    }
    match object.get("waiting") {
        Some(Value::Bool(false)) if object.len() == 2 => Ok(Waiting::NotWaiting),
        Some(Value::Bool(true)) => pending(object),
        _ => Err(Unread::Malformed),
    }
}

fn pending(object: &Map<String, Value>) -> Result<Waiting, Unread> {
    let cut_id = match object.get("cut_id") {
        Some(Value::String(cut)) if !cut.is_empty() => cut.clone(),
        _ => return Err(Unread::Malformed),
    };
    let since_ms = match object.get("since_ms") {
        None => None,
        Some(value) => Some(value.as_u64().ok_or(Unread::Malformed)?),
    };
    Ok(Waiting::Pending { cut_id, since_ms })
}
