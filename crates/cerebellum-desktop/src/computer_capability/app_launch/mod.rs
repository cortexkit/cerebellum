//! Windows application launch, resume admission, and cleanup evidence.

#[cfg(any(windows, test, desktop_fixtures))]
use super::call::DesktopCall;
#[cfg(any(windows, test, desktop_fixtures))]
use cerebellum_computer::app_state::{source::WindowsResumeFailure, LaunchLatch};
use cerebellum_permissions::cingulate_client::wire::Execution;
use serde_json::{json, Value};
#[cfg(any(windows, test, desktop_fixtures))]
use std::sync::Arc;
use tokio::time::Instant;

#[cfg(any(windows, test, desktop_fixtures))]
pub(crate) mod creation;
#[cfg(any(windows, test, desktop_fixtures))]
pub(crate) mod in_job;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WindowsLaunch {
    OtherCall,
    Preparing,
    ImageRefused,
    ResumeFailed,
    Resumed,
    ResumeIndeterminate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CreationCleanup {
    NotStarted,
    Pending,
    Released(Instant),
    Queued(Instant),
}

impl WindowsLaunch {
    pub fn may_have_resumed(self) -> Option<bool> {
        match self {
            Self::OtherCall => None,
            Self::Preparing | Self::ImageRefused | Self::ResumeFailed => Some(false),
            Self::Resumed | Self::ResumeIndeterminate => Some(true),
        }
    }

    pub fn execution(self) -> Option<Execution> {
        match self {
            Self::OtherCall => None,
            Self::Preparing | Self::ImageRefused | Self::ResumeFailed => {
                Some(Execution::ApprovedNotExecuted)
            }
            Self::Resumed => Some(Execution::Executed),
            Self::ResumeIndeterminate => Some(Execution::OutcomeUnknown),
        }
    }

    pub fn refusal_reply(self) -> Option<Value> {
        match self {
            Self::ImageRefused => Some(image_refusal_reply()),
            Self::ResumeFailed => Some(resume_failure_reply()),
            _ => None,
        }
    }
}

pub fn image_refusal_reply() -> Value {
    json!({
        "outcome": "launch_failed",
        "detail": {"reason": "identity_indeterminate", "dispatched": false},
        "remedy": "It couldn't be confirmed that this is the approved app, so it wasn't started. Ask the person to open it."
    })
}

pub fn resume_failure_reply() -> Value {
    json!({
        "outcome": "launch_failed",
        "detail": {"dispatched": false, "step": "dispatch"},
        "remedy": "Windows didn't let the app start, so it isn't running. Ask the person to open it."
    })
}

pub fn mark_exit_unconfirmed(body: &mut Value) {
    body["detail"]["exit_confirmed"] = json!(false);
}

#[cfg(any(windows, test, desktop_fixtures))]
pub fn apply_open_app_resume_evidence(body: &mut Value, dispatched: bool, exit_unconfirmed: bool) {
    body["detail"]["dispatched"] = json!(dispatched);
    if exit_unconfirmed {
        mark_exit_unconfirmed(body);
    }
}

/// Associates a launch with the block whose handshake its cleanup may update.
/// A blocking launch worker can return after its host block ends; its cleanup
/// must not update a later block's handshake.
/// It permits nothing by itself: the call checks its own state each time.
#[derive(Clone, Copy)]
pub struct LaunchPermit(u64);

impl LaunchPermit {
    /// Only the call that owns the launch state makes one.
    pub fn of_generation(generation: u64) -> Self {
        Self(generation)
    }

    pub fn is_of(self, generation: u64) -> bool {
        self.0 == generation
    }
}

/// Resume once `admit` passes, at the call's own terminal boundary or, for a
/// call without a terminal, on its `latch` alone. The grant locks are held
/// only until the latch starts; the permission to resume goes to the effect.
#[cfg(any(windows, test, desktop_fixtures))]
fn resume_admitted<G, Leave>(
    terminal: Option<&(Arc<dyn DesktopCall>, LaunchPermit)>,
    latch: &LaunchLatch,
    admit: impl FnOnce() -> Option<(G, Leave)>,
    native: impl FnOnce(Leave) -> Result<(), WindowsResumeFailure>,
) -> Option<Result<(), WindowsResumeFailure>> {
    if let Some((terminal, permit)) = terminal {
        return terminal.resume_at_boundary(*permit, Box::new(|latch| latch.resume(admit, native)));
    }
    latch.resume(admit, native)?.for_latch(latch)
}
