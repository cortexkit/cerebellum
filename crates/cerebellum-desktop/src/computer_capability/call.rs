//! Call operations used by desktop input, restore, and application launch.

use std::sync::Arc;

use cerebellum_computer::app_state::LaunchLatch;
use cerebellum_core::call::Call;

use super::app_launch::LaunchPermit;
use super::restore::{RestoreCell, RestoreObligation, RestoreRegistrationRefused};

tokio::task_local! {
    pub static DESKTOP_CALL: Arc<dyn DesktopCall>;
}

pub type ResumeAttempt<'a> = Box<
    dyn for<'l> FnOnce(
            &'l LaunchLatch,
        ) -> Option<cerebellum_computer::app_state::ResumeCompletion<'l>>
        + 'a,
>;

#[cfg(target_os = "macos")]
pub type BackgroundFrontDisclosure = Box<dyn FnOnce(&mut serde_json::Value) + Send>;

pub trait DesktopCall: Call {
    fn arm_open_app(&self) -> Arc<LaunchLatch>;
    fn register_restore(
        &self,
        obligation: RestoreObligation,
    ) -> Result<Arc<RestoreCell>, RestoreRegistrationRefused>;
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
    fn watch_reply(&self) -> tokio::sync::oneshot::Receiver<bool>;

    #[cfg(target_os = "macos")]
    fn background_watch_identity(&self) -> (usize, cerebellum_core::call::RequestId);
    #[cfg(target_os = "macos")]
    fn background_watch_stopped(&self) -> bool;
    #[cfg(target_os = "macos")]
    fn background_watch_answered(&self) -> Arc<std::sync::atomic::AtomicBool>;
    #[cfg(target_os = "macos")]
    fn observe_background_front(&self, disclose: BackgroundFrontDisclosure);

    fn prepare_windows_launch(&self) -> LaunchPermit;
    fn prepare_daemon_launch(&self) -> Option<(LaunchPermit, Arc<LaunchLatch>)>;
    fn begin_windows_creation(&self, permit: LaunchPermit) -> bool;
    fn begin_daemon_creation(&self, permit: LaunchPermit) -> bool;
    fn daemon_creation_pending(&self, permit: LaunchPermit) -> bool;
    fn acknowledge_daemon_creation(&self, permit: LaunchPermit, exit_unconfirmed: bool);
    fn refuse_windows_launch_image(&self, permit: LaunchPermit);
    fn resume_at_boundary(
        &self,
        permit: LaunchPermit,
        resume: ResumeAttempt<'_>,
    ) -> Option<Result<(), cerebellum_computer::app_state::source::WindowsResumeFailure>>;
    fn note_unconfirmed_windows_exit(&self, permit: LaunchPermit);
    fn release_windows_creation(&self, permit: LaunchPermit);
}
