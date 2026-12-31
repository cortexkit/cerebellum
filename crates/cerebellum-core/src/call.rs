//! The shared interface for an in-flight call.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};

use serde::{Deserialize, Serialize};
use subc_protocol::Principal;

use crate::dispatch_witness::DispatchWitness;

/// A request's channel, epoch, and correlation.
pub type RequestId = (u16, u32, u64);

/// Dispatch facts carried by a request, separate from the module's terminal
/// state and any collectors used to record the reply.
#[derive(Clone, Default)]
pub struct CallObservation {
    pub call_key: Option<String>,
    pub commit_point: Arc<AtomicBool>,
}

impl CallObservation {
    /// The handler being entered will mark its witness if it dispatches.
    pub fn commit_point_follows(&self) {
        self.commit_point.store(true, Ordering::SeqCst);
    }
}

/// Whether `key` meets the shared wire rule for a `call_key` (1 to 256
/// printable ASCII characters, 0x21 to 0x7E, no space).
pub fn valid_call_key(key: &str) -> bool {
    subc_protocol::tool_call::validate_call_key(key).is_ok()
}

/// The label a call record stores for the route's verified principal.
pub fn principal_label(principal: Option<&Principal>) -> String {
    match principal {
        Some(Principal::Reserved { module_id }) => format!("reserved:{module_id}"),
        Some(Principal::Direct) => "direct".to_string(),
        Some(Principal::Unverified) => "unverified".to_string(),
        None => "absent".to_string(),
    }
}

/// Where a recorded call stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallState {
    /// Accepted and running, or waiting for a login handoff to finish.
    Started,
    /// A dispatch was committed and the reply is final: the action ran.
    Replied,
    /// The record has proof that the action was never dispatched.
    Refused,
    /// The call stopped to ask a person without dispatching. A held browser
    /// call may resume after approval; an ordinary consent reply cannot.
    Asked,
    /// It may or may not have run: a dispatch was committed and its effect is
    /// indeterminate, or nothing proves that no dispatch was committed, or no
    /// reply was recorded (the module stopped, or the route closed, first).
    Unknown,
}

/// Whether a reply with these codes says that the action may have happened.
pub fn indeterminate(outcome: Option<&str>, effect_status: Option<&str>) -> bool {
    matches!(
        outcome,
        Some("dispatch_outcome_unknown" | "outcome_unknown")
    ) || effect_status == Some("effect_indeterminate")
}

tokio::task_local! {
    pub static CURRENT_CALL: Arc<dyn Call>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MutationDenied {
    OrdinaryGrant,
    Invocation,
    Desk,
    Stopped,
}

#[derive(Clone, Copy)]
pub enum CallStep {
    Admission,
    Queue,
    Consent,
    Preflight,
    Dispatch,
    Release,
}

impl CallStep {
    pub fn name(self) -> &'static str {
        match self {
            Self::Admission => "admission",
            Self::Queue => "queue",
            Self::Consent => "consent",
            Self::Preflight => "preflight",
            Self::Dispatch => "dispatch",
            Self::Release => "release",
        }
    }
}

#[derive(Clone, Copy)]
pub enum TerminalCause {
    Deadline,
    Cancelled,
    RouteClosed,
    Draining,
}

impl TerminalCause {
    pub fn name(self) -> &'static str {
        match self {
            Self::Deadline => "action_deadline_exceeded",
            Self::Cancelled => "cancelled",
            Self::RouteClosed => "route_closed",
            Self::Draining => "module_draining",
        }
    }
}

#[derive(Clone, Copy)]
pub enum HeldState {
    NoneHeld,
    Released,
    Unknown,
}

impl HeldState {
    pub fn name(self) -> &'static str {
        match self {
            Self::NoneHeld => "none_held",
            Self::Released => "released",
            Self::Unknown => "unknown",
        }
    }
}

pub type ReleaseJob = std::pin::Pin<Box<dyn std::future::Future<Output = HeldState> + Send>>;

/// The call that a part of the module works for, as far as every part needs it.
pub trait Call: Send + Sync {
    fn begin_mutation(&self) -> Result<(), MutationDenied>;
    fn stopped(&self) -> bool;
    fn stop(&self, cause: TerminalCause) -> bool;
    fn set_step(&self, step: CallStep);
    fn set_release(&self, release: ReleaseJob);
    fn publish_or_close(&self, close: Box<dyn FnOnce() + Send>) -> bool;
    fn witness(&self) -> &DispatchWitness;
}

pub struct CommitFacts<R> {
    refusal: OnceLock<R>,
    mutation_committed: AtomicBool,
}

impl<R> Default for CommitFacts<R> {
    fn default() -> Self {
        Self {
            refusal: OnceLock::new(),
            mutation_committed: AtomicBool::new(false),
        }
    }
}

impl<R: Copy> CommitFacts<R> {
    pub fn refusal(&self) -> Option<R> {
        self.refusal.get().copied()
    }

    pub fn mutation_committed(&self) -> bool {
        self.mutation_committed.load(Ordering::Acquire)
    }
}

/// A guarded dispatch's typed refusal, carried into the blocking job that
/// checks the live target. The plane still returns its normal reply.
pub struct CommitRefusals<R>(Option<Arc<CommitFacts<R>>>);

impl<R> CommitRefusals<R> {
    pub fn new(facts: Option<Arc<CommitFacts<R>>>) -> Self {
        Self(facts)
    }

    pub fn record_before_input(&self, refusal: R) {
        if let Some(slot) = &self.0 {
            let _ = slot.refusal.set(refusal);
        }
    }

    pub fn record_mutation_commit(&self) {
        if let Some(slot) = &self.0 {
            slot.mutation_committed.store(true, Ordering::Release);
        }
    }
}
