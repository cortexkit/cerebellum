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
use cortexkit_role_agent_data::waiting_for::{WaitingForReply, METHOD};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{future::Future, pin::Pin, sync::Arc};
use tokio::time::{timeout_at, Instant};

/// The refusal Entorhinal sends while its waiting table can't be read.
const STORE_UNAVAILABLE: &str = "store_unavailable";

#[derive(Clone, Debug)]
pub enum CallError {
    Transport,
    Refused(String),
}

pub type Reply<'a, T> = Pin<Box<dyn Future<Output = Result<T, CallError>> + Send + 'a>>;

/// Open the host's route without giving the participant an authenticated connection.
pub trait WaitingOpener: Send + Sync {
    fn open(&self) -> Reply<'_, Box<dyn WaitingRoute>>;
}

pub trait WaitingRoute: Send {
    fn call(&mut self, method: &'static str, params: Value) -> Reply<'_, Value>;
}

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
    Wired(Arc<dyn WaitingOpener>),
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
    /// The answer did not meet the wire contract, or was contradictory:
    /// `waiting: false` with a cut.
    Malformed,
}

impl Participant {
    /// Use `opener` to ask Entorhinal which agents are waiting for a move.
    pub fn set_waiting_route(&self, opener: Arc<dyn WaitingOpener>) {
        *self.waiting.lock().unwrap() = Source::Wired(opener);
    }

    pub(crate) fn waiting_source(&self) -> Source {
        self.waiting.lock().unwrap().clone()
    }

    /// An in-memory participant that behaves like a durable one whose
    /// waiting route was never configured.
    #[cfg(any(test, agent_data_fixtures))]
    #[doc(hidden)]
    pub fn unwired_for_test() -> Self {
        let participant = Self::in_memory();
        *participant.waiting.lock().unwrap() = Source::Unwired;
        participant
    }
}

/// Reads `agent.waiting_for` for several agents over one route, opened on the
/// first read, with every step bounded by one absolute deadline.
pub(crate) struct WaitingReader {
    opener: Arc<dyn WaitingOpener>,
    route: Option<Box<dyn WaitingRoute>>,
    opened: bool,
    deadline: Instant,
}

impl WaitingReader {
    pub(crate) fn new(opener: Arc<dyn WaitingOpener>, deadline: Instant) -> Self {
        Self {
            opener,
            route: None,
            opened: false,
            deadline,
        }
    }

    pub(crate) async fn read(&mut self, agent_id: &str) -> Result<Waiting, Unread> {
        decode(agent_id, &self.read_reply(agent_id).await?)
    }

    /// The private-content query requires an exact `waiting: false` reply
    /// with no optional members, even when `WaitingForReply` accepts them.
    pub(crate) async fn is_exactly_settled(&mut self, agent_id: &str) -> bool {
        let Ok(reply) = self.read_reply(agent_id).await else {
            return false;
        };
        reply.as_object().is_some_and(|object| object.len() == 2)
            && decode(agent_id, &reply) == Ok(Waiting::NotWaiting)
    }

    async fn read_reply(&mut self, agent_id: &str) -> Result<Value, Unread> {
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
            Ok(Err(CallError::Refused(code))) if code == STORE_UNAVAILABLE => {
                return Err(Unread::StoreUnavailable)
            }
            Ok(Err(CallError::Refused(..))) => return Err(Unread::Refused),
            Ok(Ok(reply)) => reply,
        };
        self.check_deadline()?;
        Ok(reply)
    }

    fn check_deadline(&self) -> Result<(), Unread> {
        if Instant::now() >= self.deadline {
            return Err(Unread::Deadline);
        }
        Ok(())
    }
}

/// Interpret an unwrapped `WaitingForReply`. A cut contradicts `waiting: false`
/// and must not be used to conclude the agent isn't waiting.
pub(crate) fn decode(agent_id: &str, reply: &Value) -> Result<Waiting, Unread> {
    let reply = WaitingForReply::deserialize(reply).map_err(|_| Unread::Malformed)?;
    if reply.agent_id != agent_id {
        return Err(Unread::OtherAgent);
    }
    match (reply.waiting, reply.cut_id) {
        (false, None) => Ok(Waiting::NotWaiting),
        (true, Some(cut_id)) => Ok(Waiting::Pending {
            cut_id: cut_id.as_str().to_owned(),
            since_ms: reply.since_ms,
        }),
        _ => Err(Unread::Malformed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_data::{Op, PrivateContent, RefusalCode, Request, WriteContext};

    #[derive(Clone)]
    struct Peer(Value);

    impl WaitingOpener for Peer {
        fn open(&self) -> Reply<'_, Box<dyn WaitingRoute>> {
            Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn WaitingRoute>) })
        }
    }

    impl WaitingRoute for Peer {
        fn call(&mut self, method: &'static str, params: Value) -> Reply<'_, Value> {
            assert_eq!(method, METHOD);
            assert_eq!(params, json!({"agent_id":"agent-x"}));
            Box::pin(async { Ok(self.0.clone()) })
        }
    }

    #[tokio::test]
    async fn source_prepare_and_export_accept_typed_settled_metadata_but_not_malformed_replies() {
        let participant = Participant::in_memory();
        let marks = Arc::new(PrivateContent::in_memory());
        let params = json!({
            "refs":[{"ref_kind":"agent","ref":"agent-x"}],
            "cutId":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        });
        let run = |op: Op| {
            participant.execute(
                &marks,
                Request::decode(op.method(), &params).unwrap(),
                WriteContext::capture(None),
            )
        };
        for (op, before, after, since_ms) in [
            (Op::Prepare, "none", "prepared", json!(690)),
            (Op::Export, "prepared", "exported", Value::Null),
        ] {
            participant.set_waiting_route(Arc::new(Peer(
                json!({"agent_id":"agent-x","waiting":false,"since_ms":"690"}),
            )));
            assert!(
                matches!(run(op).await, Err(crate::agent_data::Failure::Refusal(e)) if e.code == RefusalCode::AgentDataWaiting)
            );
            assert_eq!(run(Op::Status).await.unwrap()["step"], before);

            participant.set_waiting_route(Arc::new(Peer(
                json!({"agent_id":"agent-x","waiting":false,"since_ms":since_ms}),
            )));
            assert_eq!(run(op).await.unwrap()["items"], json!([]));
            assert_eq!(run(Op::Status).await.unwrap()["step"], after);
        }
    }
}
