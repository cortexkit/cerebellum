//! Connects desktop call operations to the route's terminal decision.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use cerebellum_computer::app_state::LaunchLatch;

use super::TerminalArbiter;
use crate::computer_capability::app_launch::LaunchPermit;
use crate::computer_capability::call::{DesktopCall, ResumeAttempt};
use crate::computer_capability::restore::{
    RestoreCell, RestoreObligation, RestoreRegistrationRefused,
};

impl DesktopCall for TerminalArbiter {
    fn arm_open_app(&self) -> Arc<LaunchLatch> {
        TerminalArbiter::arm_open_app(self)
    }

    fn register_restore(
        &self,
        obligation: RestoreObligation,
    ) -> Result<Arc<RestoreCell>, RestoreRegistrationRefused> {
        TerminalArbiter::register_restore(self, obligation)
    }

    fn replace_windows_restore(
        &self,
        previous: &Arc<RestoreCell>,
        obligation: RestoreObligation,
    ) -> Result<Arc<RestoreCell>, RestoreRegistrationRefused> {
        TerminalArbiter::replace_windows_restore(self, previous, obligation)
    }

    fn set_fronting_domain(&self, domain: usize) {
        self.fronting_domain.store(domain, Ordering::Release);
    }

    fn fronting_domain(&self) -> usize {
        self.fronting_domain.load(Ordering::Acquire)
    }

    fn report_stopped_typing(&self, posts_returned: u64) {
        TerminalArbiter::report_stopped_typing(self, posts_returned);
    }

    fn note_cursor_agent(&self, agent: &str) {
        TerminalArbiter::note_cursor_agent(self, agent);
    }

    fn route(&self) -> (u16, u32) {
        TerminalArbiter::route(self)
    }

    fn watch_reply(&self) -> tokio::sync::oneshot::Receiver<bool> {
        TerminalArbiter::watch_reply(self)
    }

    #[cfg(target_os = "macos")]
    fn background_watch_identity(&self) -> (usize, cerebellum_core::call::RequestId) {
        (
            self.route_namespace.load(Ordering::Acquire),
            crate::egress::request_id(&self.request),
        )
    }

    #[cfg(target_os = "macos")]
    fn background_watch_stopped(&self) -> bool {
        use cerebellum_core::call::TerminalCause;
        matches!(
            self.state.lock().unwrap().cause,
            Some(TerminalCause::Cancelled | TerminalCause::RouteClosed | TerminalCause::Draining)
        )
    }

    #[cfg(target_os = "macos")]
    fn background_watch_answered(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.replied_to_caller)
    }

    #[cfg(target_os = "macos")]
    fn observe_background_front(
        &self,
        disclose: crate::computer_capability::call::BackgroundFrontDisclosure,
    ) {
        let mut state = self.state.lock().unwrap();
        if !state.reply_finalized {
            state.background_front = Some(disclose);
        }
    }

    fn prepare_windows_launch(&self) -> LaunchPermit {
        TerminalArbiter::prepare_windows_launch(self)
    }

    fn prepare_daemon_launch(&self) -> Option<(LaunchPermit, Arc<LaunchLatch>)> {
        TerminalArbiter::prepare_daemon_launch(self)
    }

    fn begin_windows_creation(&self, permit: LaunchPermit) -> bool {
        TerminalArbiter::begin_windows_creation(self, permit)
    }

    fn begin_daemon_creation(&self, permit: LaunchPermit) -> bool {
        TerminalArbiter::begin_daemon_creation(self, permit)
    }

    fn daemon_creation_pending(&self, permit: LaunchPermit) -> bool {
        TerminalArbiter::daemon_creation_pending(self, permit)
    }

    fn acknowledge_daemon_creation(&self, permit: LaunchPermit, exit_unconfirmed: bool) {
        TerminalArbiter::acknowledge_daemon_creation(self, permit, exit_unconfirmed);
    }

    fn refuse_windows_launch_image(&self, permit: LaunchPermit) {
        TerminalArbiter::refuse_windows_launch_image(self, permit);
    }

    fn resume_at_boundary(
        &self,
        permit: LaunchPermit,
        resume: ResumeAttempt<'_>,
    ) -> Option<Result<(), cerebellum_computer::app_state::source::WindowsResumeFailure>> {
        TerminalArbiter::resume_at_boundary(self, permit, resume)
    }

    fn note_unconfirmed_windows_exit(&self, permit: LaunchPermit) {
        TerminalArbiter::note_unconfirmed_windows_exit(self, permit);
    }

    fn release_windows_creation(&self, permit: LaunchPermit) {
        TerminalArbiter::release_windows_creation(self, permit);
    }
}
