use super::*;
use crate::browser_launch_readiness::UnixCdpPipe;
use crate::browser_session::*;
use serde_json::Value;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

struct TracePipe(UnixCdpPipe);
impl CdpPipeIo for TracePipe {
    fn readiness(&self) -> std::io::Result<Option<std::os::fd::OwnedFd>> {
        self.0.readiness()
    }
    fn write_frame(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        eprintln!("SELECT CDP SEND {}", String::from_utf8_lossy(bytes));
        self.0.write_frame(bytes)
    }
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<PipeRead> {
        let result = self.0.read(bytes)?;
        if let PipeRead::Bytes(count) = result {
            eprintln!(
                "SELECT CDP READ {}",
                String::from_utf8_lossy(&bytes[..count.min(1000)])
            );
        }
        Ok(result)
    }
}

struct Process {
    driver: CdpNavigationDriver<TracePipe>,
    child: Option<cerebellum_macos::ReleasedChild>,
    profile: std::path::PathBuf,
}
impl Process {
    fn new() -> Self {
        let profile = std::path::PathBuf::from(format!(
            "/tmp/cerebellum-native-select-{}",
            std::process::id()
        ));
        std::fs::create_dir(&profile).unwrap();
        let (child_commands, writer) = UnixStream::pair().unwrap();
        let (reader, child_responses) = UnixStream::pair().unwrap();
        let child = crate::test_browser::spawn_barred(
            std::path::Path::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            &[
                "--headless=new".into(),
                "--disable-gpu".into(),
                "--no-startup-window".into(),
                "--disable-blink-features=AutomationControlled".into(),
                "--remote-debugging-pipe".into(),
                "--no-first-run".into(),
                "--no-default-browser-check".into(),
                format!("--user-data-dir={}", profile.display()).into(),
            ],
            &[],
            child_commands.as_raw_fd(),
            child_responses.as_raw_fd(),
        )
        .unwrap()
        .release()
        .unwrap();
        drop(child_commands);
        drop(child_responses);
        Self {
            driver: CdpNavigationDriver::new(
                TracePipe(UnixCdpPipe::new(writer, reader).unwrap()),
                CdpTransport::new(),
                CdpFrameDecoder::default(),
            ),
            child: Some(child),
            profile,
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            let _ = child.terminate_and_reap();
        }
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}
impl OwnedBrowserProcess for Process {
    fn enable_connection_service(&mut self) {
        self.driver.enable_connection_service();
    }
    fn connection_quiet_epoch(&self) -> u64 {
        self.driver.connection_quiet_epoch()
    }
    fn connection_readiness(&self) -> std::io::Result<Option<std::os::fd::OwnedFd>> {
        self.driver.connection_readiness()
    }
    fn service_connection(&mut self) -> Result<bool, NavigationDriveError> {
        self.driver.service_connection()
    }
    fn connection_metadata(&mut self) -> ConnectionMetadata {
        self.driver.connection_metadata()
    }
    fn main_frame_url(
        &mut self,
        context: &str,
        deadline: u64,
    ) -> Result<String, NavigationDriveError> {
        self.driver.main_frame_url(context, deadline)
    }
    fn committed_document(
        &mut self,
        context: &str,
        deadline: u64,
    ) -> Result<crate::snapshot_store::CommittedDocument, NavigationDriveError> {
        self.driver.committed_document(context, deadline)
    }
    fn navigate(
        &mut self,
        context: &str,
        url: &str,
        wait: NavigationWait,
        deadline: u64,
        tracker: &mut Tracker,
    ) -> Result<(), NavigationDriveError> {
        self.driver.navigate(context, url, wait, deadline, tracker)
    }
    fn snapshot_classified(
        &mut self,
        context: &str,
        kind: SnapshotKind,
        epoch: u64,
        origin: &str,
        deadline: u64,
    ) -> Result<BrowserSnapshotObservation, NavigationDriveError> {
        self.driver
            .snapshot_classified(context, kind, epoch, origin, deadline)
    }
    fn frame_documents(
        &mut self,
        context: &str,
        deadline: u64,
    ) -> Result<Vec<crate::snapshot_store::FrameDocument>, NavigationDriveError> {
        self.driver.frame_documents(context, deadline)
    }
    fn set_read_frames(
        &mut self,
        frames: Vec<crate::snapshot_store::FrameDocument>,
    ) -> Result<(), NavigationDriveError> {
        self.driver.set_read_frames(frames);
        Ok(())
    }
    fn prepare_frame(
        &mut self,
        context: &str,
        frame: &crate::snapshot_store::FrameDocument,
        deadline: u64,
    ) -> Result<bool, NavigationDriveError> {
        self.driver.prepare_frame(context, frame, deadline)
    }
    fn click_classified(
        &mut self,
        context: &str,
        identity: &BackendNodeIdentity,
        epoch: u64,
        origin: &str,
        expected: crate::browser_session::ClickExpectation<'_>,
        deadline: u64,
        dispatched: &mut dyn FnMut(BrowserInputEvent),
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        self.driver.click_classified(
            context, identity, epoch, origin, expected, deadline, dispatched,
        )
    }
    fn generation_matches(&self) -> bool {
        self.child.is_some()
    }
    fn request_graceful_termination(&mut self) -> Result<(), ProcessControlFailure> {
        if let Some(child) = self.child.take() {
            child.terminate_and_reap().map_err(|_| {
                ProcessControlFailure::new(ProcessControlStep::GracefulCloseRequest)
            })?;
        }
        Ok(())
    }
    fn wait_for_exit(&mut self, _: Duration) -> Result<bool, ProcessControlFailure> {
        Ok(self.child.is_none())
    }
    fn force_terminate(&mut self) -> Result<(), ProcessControlFailure> {
        self.request_graceful_termination()
    }
    fn wait_until_reaped(&mut self) -> Result<(), ProcessControlFailure> {
        self.request_graceful_termination()
    }
}
struct Cleanup;
impl SessionCleanup for Cleanup {
    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        Ok(SessionCleanupOutcome::Complete)
    }
}
struct Launcher(Mutex<Option<Process>>);
impl BrowserSessionLauncher for Launcher {
    fn launch(
        &self,
        _: &cerebellum_core::identity::AcceptedBindFacts,
        _: &str,
    ) -> Result<LaunchedBrowser, Value> {
        Ok(LaunchedBrowser {
            process: Box::new(self.0.lock().unwrap().take().unwrap()),
            cleanup: Box::new(Cleanup),
            executable_identity_checkpoints:
                crate::browser_launch::ExecutableIdentityCheckpoints::AfterExecOnly,
        })
    }
}

pub fn launcher() -> Arc<dyn BrowserSessionLauncher> {
    Arc::new(Launcher(Mutex::new(Some(Process::new()))))
}
