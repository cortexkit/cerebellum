//! The shared interface for an in-flight call.

use std::sync::Arc;

use crate::dispatch_witness::DispatchWitness;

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
