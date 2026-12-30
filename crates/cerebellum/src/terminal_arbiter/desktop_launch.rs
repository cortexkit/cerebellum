//! Terminal state for Windows application launch and cleanup.

#[cfg(any(windows, test))]
use super::TerminalState;
use super::{rebuild_body, TerminalArbiter, TerminalCause};
#[cfg(any(windows, test))]
use crate::computer_capability::app_launch::mark_exit_unconfirmed;
use crate::computer_capability::app_launch::{
    image_refusal_reply, CreationCleanup, LaunchPermit, WindowsLaunch,
};
use crate::computer_capability::call::ResumeAttempt;
use cerebellum_computer::app_state::source::WindowsResumeFailure;
use cerebellum_computer::app_state::LaunchLatch;
#[cfg(any(windows, test))]
use serde_json::json;
use std::sync::Arc;
use tokio::time::Instant;

#[cfg(any(windows, test))]
pub(crate) fn finalize_stop(state: &mut TerminalState, deadline: Option<Instant>, inner: bool) {
    let daemon_no_request = state.daemon_creation
        && state
            .open_app_launch
            .as_ref()
            .is_some_and(|launch| !launch.creation_committed());
    let (Some(cause), Some(reply)) = (state.cause, &mut state.chosen) else {
        return;
    };
    let acknowledged = match state.creation_cleanup {
        CreationCleanup::NotStarted => return,
        CreationCleanup::Pending => false,
        CreationCleanup::Released(_) if daemon_no_request => true,
        CreationCleanup::Released(at) | CreationCleanup::Queued(at) => {
            deadline.is_none_or(|end| at <= end)
        }
    };
    if acknowledged {
        if !inner && matches!(state.creation_cleanup, CreationCleanup::Queued(_)) {
            *reply = rebuild_body(reply.clone(), mark_exit_unconfirmed);
        }
    } else if !state.possibly_dispatched {
        // The stop prevented resume, but cleanup was not acknowledged within
        // the reply window. A definite refusal would invite an unsafe retry.
        *reply = rebuild_body(reply.clone(), |body| {
            *body = json!({
                "outcome": "dispatch_outcome_unknown",
                "detail": {"dispatched": false, "exit_confirmed": false, "reason": cause.name(), "step": "dispatch"},
                "remedy": "The application was not resumed, but cleanup could not be confirmed. Call list_apps before you try again."
            });
        });
    }
}

impl TerminalArbiter {
    pub(crate) fn prepare_windows_launch(&self) -> LaunchPermit {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_none() && state.windows_launch == WindowsLaunch::OtherCall {
            state.windows_launch = WindowsLaunch::Preparing;
            state
                .open_app_launch
                .get_or_insert_with(std::sync::Arc::default);
        }
        LaunchPermit::of_generation(state.launch_generation)
    }

    pub(crate) fn prepare_daemon_launch(&self) -> Option<(LaunchPermit, Arc<LaunchLatch>)> {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some()
            || self.gate.stopped()
            || state.windows_launch != WindowsLaunch::OtherCall
        {
            return None;
        }
        state.windows_launch = WindowsLaunch::Preparing;
        state.daemon_creation = true;
        let latch = Arc::clone(state.open_app_launch.get_or_insert_with(Arc::default));
        Some((LaunchPermit::of_generation(state.launch_generation), latch))
    }

    pub(crate) fn begin_windows_creation(&self, permit: LaunchPermit) -> bool {
        self.begin_windows_creation_on(permit, false)
    }

    pub(crate) fn begin_daemon_creation(&self, permit: LaunchPermit) -> bool {
        self.begin_windows_creation_on(permit, true)
    }

    fn begin_windows_creation_on(&self, permit: LaunchPermit, daemon: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        if !permit.is_of(state.launch_generation)
            || state.chosen.is_some()
            || self.gate.stopped()
            || state.windows_launch != WindowsLaunch::Preparing
            || state.daemon_creation != daemon
            || state.creation_cleanup != CreationCleanup::NotStarted
        {
            return false;
        }
        state.creation_cleanup = CreationCleanup::Pending;
        true
    }

    pub(crate) fn daemon_creation_pending(&self, permit: LaunchPermit) -> bool {
        let state = self.state.lock().unwrap();
        permit.is_of(state.launch_generation)
            && state.chosen.is_none()
            && !self.gate.stopped()
            && state.windows_launch == WindowsLaunch::Preparing
            && state.daemon_creation
            && state.creation_cleanup == CreationCleanup::Pending
    }

    pub(crate) fn acknowledge_daemon_creation(&self, permit: LaunchPermit, exit_unconfirmed: bool) {
        let mut state = self.state.lock().unwrap();
        if permit.is_of(state.launch_generation)
            && state.daemon_creation
            && matches!(
                state.creation_cleanup,
                CreationCleanup::NotStarted | CreationCleanup::Pending
            )
        {
            let now = Instant::now();
            state.creation_cleanup = if exit_unconfirmed {
                CreationCleanup::Queued(now)
            } else {
                CreationCleanup::Released(now)
            };
        }
    }

    pub(crate) fn refuse_windows_launch_image(&self, permit: LaunchPermit) {
        let mut state = self.state.lock().unwrap();
        if !permit.is_of(state.launch_generation)
            || state.windows_launch != WindowsLaunch::Preparing
            || state.reply_finalized
        {
            return;
        }
        state.windows_launch = WindowsLaunch::ImageRefused;
        // A pre-resume stop can race the image check. While the route waits
        // for cleanup, retain the more specific proof that the app did not run.
        if !state.daemon_creation
            && !self.packaged_invocation()
            && matches!(state.cause, Some(TerminalCause::Cancelled))
        {
            if let Some(reply) = &mut state.chosen {
                *reply = rebuild_body(reply.clone(), |body| *body = image_refusal_reply());
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn resume_windows_launch(
        &self,
        permit: LaunchPermit,
        resume: impl FnOnce() -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        self.resume_at_boundary(
            permit,
            Box::new(|latch| latch.resume(|| Some(((), ())), |()| resume())),
        )
    }

    pub(crate) fn resume_at_boundary(
        &self,
        permit: LaunchPermit,
        resume: ResumeAttempt<'_>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        let launch = {
            let state = self.state.lock().unwrap();
            if !permit.is_of(state.launch_generation)
                || state.chosen.is_some()
                || self.gate.stopped()
                || state.windows_launch != WindowsLaunch::Preparing
                || state.creation_cleanup != CreationCleanup::Pending
            {
                return None;
            }
            state.open_app_launch.clone()?
        };
        let result = resume(&launch)?.for_latch(&launch)?;
        let mut state = self.state.lock().unwrap();
        if permit.is_of(state.launch_generation) {
            state.windows_launch = match result {
                Ok(()) => WindowsLaunch::Resumed,
                Err(WindowsResumeFailure::AlreadyRunnable) => WindowsLaunch::ResumeIndeterminate,
                Err(WindowsResumeFailure::NotResumed) => WindowsLaunch::ResumeFailed,
            };
        }
        Some(result)
    }

    pub(crate) fn note_unconfirmed_windows_exit(&self, permit: LaunchPermit) {
        self.acknowledge_windows_creation(permit, CreationCleanup::Queued(Instant::now()));
    }

    pub(crate) fn release_windows_creation(&self, permit: LaunchPermit) {
        self.acknowledge_windows_creation(permit, CreationCleanup::Released(Instant::now()));
    }

    fn acknowledge_windows_creation(&self, permit: LaunchPermit, cleanup: CreationCleanup) {
        let mut state = self.state.lock().unwrap();
        if permit.is_of(state.launch_generation) {
            state.creation_cleanup = cleanup;
        }
    }
}
