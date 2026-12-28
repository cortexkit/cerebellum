//! Call operations used by desktop input, restore, and application launch.

use std::sync::Arc;

use cerebellum_computer::app_state::LaunchLatch;
use cerebellum_core::call::Call;

#[cfg(any(windows, test))]
use super::app_launch::LaunchPermit;
use super::restore::{RestoreCell, RestoreObligation, RestoreRegistrationRefused};

tokio::task_local! {
    pub(crate) static DESKTOP_CALL: Arc<dyn DesktopCall>;
}

#[cfg(any(windows, test))]
pub(crate) type ResumeAttempt<'a> = Box<
    dyn FnOnce(
            &LaunchLatch,
        )
            -> Option<Result<(), cerebellum_computer::app_state::source::WindowsResumeFailure>>
        + 'a,
>;

pub(crate) trait DesktopCall: Call {
    fn arm_open_app(&self) -> Arc<LaunchLatch>;
    fn register_restore(
        &self,
        obligation: RestoreObligation,
    ) -> Result<Arc<RestoreCell>, RestoreRegistrationRefused>;
    #[cfg(windows)]
    fn replace_windows_restore(
        &self,
        previous: &Arc<RestoreCell>,
        obligation: RestoreObligation,
    ) -> Result<Arc<RestoreCell>, RestoreRegistrationRefused>;
    fn set_fronting_domain(&self, domain: usize);
    fn fronting_domain(&self) -> usize;
    fn report_stopped_typing(&self, posts_returned: u64);
    fn note_cursor_agent(&self, agent: &str);
    fn route(&self) -> (u16, u32);
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    fn watch_reply(&self) -> tokio::sync::oneshot::Receiver<bool>;

    #[cfg(any(windows, test))]
    fn prepare_windows_launch(&self) -> LaunchPermit;
    #[cfg(any(windows, test))]
    fn prepare_daemon_launch(&self) -> Option<(LaunchPermit, Arc<LaunchLatch>)>;
    #[cfg(any(windows, test))]
    fn begin_windows_creation(&self, permit: LaunchPermit) -> bool;
    #[cfg(any(windows, test))]
    fn begin_daemon_creation(&self, permit: LaunchPermit) -> bool;
    #[cfg(any(windows, test))]
    fn daemon_creation_pending(&self, permit: LaunchPermit) -> bool;
    #[cfg(any(windows, test))]
    fn acknowledge_daemon_creation(&self, permit: LaunchPermit, exit_unconfirmed: bool);
    #[cfg(windows)]
    fn refuse_windows_launch_image(&self, permit: LaunchPermit);
    #[cfg(any(windows, test))]
    fn resume_at_boundary(
        &self,
        permit: LaunchPermit,
        resume: ResumeAttempt<'_>,
    ) -> Option<Result<(), cerebellum_computer::app_state::source::WindowsResumeFailure>>;
    #[cfg(windows)]
    fn note_unconfirmed_windows_exit(&self, permit: LaunchPermit);
    #[cfg(windows)]
    fn release_windows_creation(&self, permit: LaunchPermit);
}
