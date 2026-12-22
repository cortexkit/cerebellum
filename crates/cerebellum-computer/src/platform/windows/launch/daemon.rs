//! This adapter is separate from the module's in-job launch and its destructive drop.

use super::inventory::Fresh;
use super::reap::ReapSlot;
use super::windows::{may_start, may_target};
use crate::app_state::daemon_launch::{
    BindingReadings, Child, Guard, Settlement, SettlementOutcome,
};
use crate::app_state::source::{OpenAppError, WindowsLaunchGate, WindowsResumeFailure};
use crate::app_state::suspended_launch::ExitCleanup;
use crate::platform::windows::identity::Principal;
use cerebellum_windows::writability::{DesktopAclToken, DesktopTokenFacts};
use cerebellum_windows::{
    clone_daemon_process, daemon_app_handle_facts, file_identity, resume_daemon_thread,
    terminate_daemon_process, wait_for_daemon_process_exit, AppLaunchOutcome, ImageMappingReading,
    RetainedProcessHandle, SentCreate, SettlementFrame, SuspendedApp,
};
use std::io;
use std::time::Instant;

pub(super) struct SdkChild(SuspendedApp);

impl Child for SdkChild {
    type Process = RetainedProcessHandle;

    fn reply_identity(&self) -> (u32, u64) {
        (self.0.pid(), self.0.creation_time())
    }

    fn binding_readings(&self) -> io::Result<BindingReadings> {
        let facts = daemon_app_handle_facts(&self.0)?;
        Ok(BindingReadings {
            pid: facts.pid,
            creation_time: facts.creation_time,
            thread_pid: facts.thread_pid,
            process_inheritable: facts.process_inheritable,
            thread_inheritable: facts.thread_inheritable,
        })
    }

    fn retain_process(&self) -> io::Result<Self::Process> {
        clone_daemon_process(&self.0)
    }

    fn resume(&self) -> Result<(), WindowsResumeFailure> {
        match resume_daemon_thread(&self.0) {
            1 => Ok(()),
            0 => Err(WindowsResumeFailure::AlreadyRunnable),
            _ => Err(WindowsResumeFailure::NotResumed),
        }
    }
}

impl ExitCleanup for SdkChild {
    fn terminate(&self) -> io::Result<()> {
        terminate_daemon_process(&self.0)
    }

    fn wait_for_exit(&mut self, timeout_ms: u32) -> io::Result<bool> {
        wait_for_daemon_process_exit(&self.0, timeout_ms)
    }
}

impl ExitCleanup for RetainedProcessHandle {
    fn terminate(&self) -> io::Result<()> {
        self.terminate()
    }

    fn wait_for_exit(&mut self, timeout_ms: u32) -> io::Result<bool> {
        self.wait_for_exit_signal(timeout_ms)
    }
}

impl Settlement<SdkChild> for SentCreate {
    type Frame = SettlementFrame;

    fn prepare(&self, app: &SdkChild, outcome: SettlementOutcome) -> Option<SettlementFrame> {
        let outcome = match outcome {
            SettlementOutcome::Resumed => AppLaunchOutcome::Resumed,
            SettlementOutcome::Terminated => AppLaunchOutcome::Terminated,
        };
        self.prepare_settlement(&app.0, outcome)
    }

    fn send(self, frame: SettlementFrame) {
        self.settle(frame);
    }
}

pub(super) struct BoundLaunch<'a, C: FnOnce(bool)>(Guard<SdkChild, SentCreate, C, ReapSlot<'a>>);

impl<C: FnOnce(bool)> BoundLaunch<'_, C> {
    /// Keep the native resume behind the policy check and retain cleanup on refusal.
    pub(super) fn check_policy_and_resume(
        self,
        fresh: &Fresh,
        end: Instant,
        gate: &dyn WindowsLaunchGate,
    ) -> Result<RetainedProcessHandle, OpenAppError> {
        let process = self.0.process().expect("binding retained the process");
        check_policy(process, fresh, end, gate)?;
        self.0.resume(gate)
    }
}

/// Move the attempt's cleanup owner here before inspecting the pair. The
/// consuming callback receives true only if the held process signaled exit.
pub(super) fn bind<C: FnOnce(bool)>(
    app: SuspendedApp,
    sent: SentCreate,
    reap: ReapSlot<'_>,
    cleanup: C,
) -> Result<BoundLaunch<'_, C>, OpenAppError> {
    Guard::new(SdkChild(app), sent, cleanup, reap)
        .bind()
        .map(BoundLaunch)
}

fn check_policy(
    process: &RetainedProcessHandle,
    fresh: &Fresh,
    end: Instant,
    gate: &dyn WindowsLaunchGate,
) -> Result<(), OpenAppError> {
    let expected =
        file_identity(fresh.file.read_only_handle()).map_err(|_| OpenAppError::Failed)?;
    if !matches!(process.image_mapping(&fresh.file), Ok(ImageMappingReading::SameFile(actual)) if actual == expected)
    {
        gate.refuse_image();
        return Err(OpenAppError::IdentityMismatch);
    }
    // The mapping ties the child to the same locked file whose publisher and
    // launch policy inventory refresh just checked. Never reopen the child by PID.
    if !matches!(fresh.principal, Principal::Signed { .. })
        || !may_target(process)
        || !same_sign_in(process).unwrap_or(false)
        || !may_start()
    {
        return Err(OpenAppError::Failed);
    }
    if Instant::now() >= end {
        return Err(OpenAppError::TimedOut);
    }
    Ok(())
}

fn same_sign_in(process: &RetainedProcessHandle) -> io::Result<bool> {
    let caller = DesktopAclToken::current()?.facts()?;
    let child = process.primary_desktop_token_facts()?;
    Ok(matches_sign_in(&caller, &child))
}

fn matches_sign_in(caller: &DesktopTokenFacts, child: &DesktopTokenFacts) -> bool {
    !child.elevated
        && !child.restricted
        && caller.authentication_id == child.authentication_id
        && caller.session == child.session
        && caller.user_sid == child.user_sid
}

#[cfg(test)]
mod native_policy;
