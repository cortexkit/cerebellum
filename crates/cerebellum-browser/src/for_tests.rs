//! Test-only access to the browser's fixtures.

pub use crate::profile::managed::profile_root_rebind_question as rebind_question;
use crate::{
    browser::BrowserPlane, browser_session::BrowserSessions, login_capture::CaptureModule,
    profile::managed::Profiles,
};
use cerebellum_core::identity::RouteIdentity;

#[cfg(windows)]
pub mod rebind {
    pub use crate::profile::managed::windows_rebind_pending::fixture::{
        live, live_for, preview_exists, save, seed_deadline_refusal, stamp, with_store,
    };
    pub use crate::profile::windows_rebind::native::test_root::Fixture;
    pub use crate::profile::PROFILE_ROOT_REBINDS_FILE;

    pub fn create_profile_root(path: &std::path::Path) {
        drop(crate::profile::HeldManagedRoot::open_windows(path, true).unwrap());
    }
}

#[cfg(all(windows, windows_agent_browser_reviewed))]
pub mod windows {
    pub fn attach_before_intent(
        registry: &crate::profile::ProfileRegistry,
        project: &str,
        holder: &str,
        attempt: &str,
        supervisor: crate::profile_custody::SupervisorGeneration,
    ) -> std::path::PathBuf {
        registry.attach_for_test(project, holder, attempt, supervisor)
    }
    pub fn detect_candidate(
        roots: &DiscoveryRoots,
        product: crate::browser_choice::BrowserProduct,
    ) -> Result<(), crate::browser_choice::resolution::ResolutionFailure> {
        crate::browser_choice::windows::resolve(roots, product).map(drop)
    }

    pub fn capture_root(service: &ProductionLaunchService) -> Option<std::path::PathBuf> {
        service.capture_root()
    }

    pub fn document_after_dispatch(
        mut operation: crate::browser_session::OperationGuard,
        key: &str,
        deadline: u64,
    ) -> Result<
        crate::snapshot_store::CommittedDocument,
        crate::browser_session::NavigationDriveError,
    > {
        let document = operation.committed_document(key, deadline);
        operation.finish();
        document
    }
    pub fn signed_roots(roots: DiscoveryRoots) -> DiscoveryRoots {
        roots.with_signature_reading(|_| {
            signature_reading(crate::windows_launch::discovery::CHROME_PUBLISHER)
        })
    }

    pub fn wrong_machine_signature(roots: DiscoveryRoots) -> DiscoveryRoots {
        roots.with_signature_reading(
            crate::windows_launch::discovery_fixture::wrong_machine_publisher,
        )
    }
    pub use crate::browser_launch_service::live::fixtures::{
        open_missing_startup_root, recover_startup_record, stage_startup_record,
    };
    pub use crate::browser_launch_service::AutomaticHooks;
    pub use crate::windows_launch::automatic_fixture::{
        creation_clock, discovery_count, hold_install_during_launch, mismatch_final_image,
    };
    pub use crate::windows_launch::discovery_fixture::{
        install_header, signature_reading, Fixture,
    };
    pub use crate::windows_launch::teardown::record_unseen_job_processes;

    pub fn record_install_writability(writable: Option<bool>, bypassed: bool) {
        crate::windows_launch::writability::record_ready_install_writability(writable, bypassed);
    }
    pub use crate::windows_launch::cleanup_diagnostics::report as cleanup_report;
    pub use crate::windows_launch::launch_trace::{report_failure, LaunchTrace};
    use crate::{
        browser_config::BrowserConfig, browser_launch_service::ProductionLaunchService,
        windows_launch::discovery::DiscoveryRoots,
    };
    use crate::{
        browser_launch::AuthorizedLaunchIntent,
        profile_custody::{
            HolderId, ProfileCustodyAcquisition, ProfileCustodyKey, ProfileCustodyRelease,
        },
        windows_launch::recovery::CustodyLocks,
    };
    use std::{ffi::OsString, path::Path, sync::Arc};

    pub struct DisposableCustody {
        locks: CustodyLocks,
        key: ProfileCustodyKey,
        holder: HolderId,
    }

    impl DisposableCustody {
        pub fn while_running(
            managed_root: std::path::PathBuf,
            intent: &AuthorizedLaunchIntent,
        ) -> Self {
            let key = ProfileCustodyKey::disposable_route(
                &intent.route.agent_project_id,
                &intent.route.conversation_key,
                &intent.launch_attempt_id,
            );
            let mut locks = CustodyLocks::open_filesystem(managed_root).unwrap();
            let holder = locks.mint_holder().unwrap();
            assert!(
                matches!(locks.acquire(key.clone(), holder.clone()).unwrap(), ProfileCustodyAcquisition::ProfileBusy { holder_id } if holder_id.as_str() == intent.holder_id)
            );
            Self { locks, key, holder }
        }

        pub fn assert_released(mut self) {
            let ProfileCustodyAcquisition::Acquired(next) =
                self.locks.acquire(self.key, self.holder).unwrap()
            else {
                panic!("the exact disposable reservation remains held after close");
            };
            assert_eq!(
                self.locks.release_exact(&next).unwrap(),
                ProfileCustodyRelease::Released
            );
        }
    }

    pub fn install_trace(service: &ProductionLaunchService, trace: Arc<LaunchTrace>) {
        *service._test_trace.lock().unwrap() = Some(trace);
    }

    pub fn open_test_root(
        config: BrowserConfig,
        home: &Path,
        roots: DiscoveryRoots,
        environment: Vec<(OsString, OsString)>,
    ) -> Result<ProductionLaunchService, crate::browser_launch::BrowserLaunchRecoveryFailure> {
        ProductionLaunchService::open_test_root(config, home, roots, environment)
    }

    pub fn set_session_active(service: &ProductionLaunchService, active: Option<bool>) {
        service.set_test_session_active(active);
    }

    pub fn publish_recovery(
        service: &ProductionLaunchService,
        registry: &crate::launch_recovery::LaunchRecoveryRegistry,
    ) {
        service.publish_recovery(registry);
    }

    pub fn spawn_attempts() -> usize {
        crate::windows_launch::launcher::spawn_attempts_for_test()
    }

    pub fn discovery_attempts() -> usize {
        crate::browser_launch_service::DISCOVERY_ATTEMPTS.get()
    }
    pub fn startup_recoveries() -> usize {
        crate::browser_launch_service::STARTUP_RECOVERIES.get()
    }

    pub fn recorded_profile_path(
        intent: &AuthorizedLaunchIntent,
    ) -> Result<std::path::PathBuf, crate::browser_launch::OrphanProfileCustodyFailure> {
        crate::windows_launch::recovery::canonical_profile_path(intent)
    }
}

pub fn note_capture_detached(capture: &CaptureModule) {
    capture.note_detached();
}
pub fn capture_is_detached(capture: &CaptureModule) -> bool {
    capture.is_detached()
}
pub fn expect_capture_settlement(capture: &CaptureModule) -> tokio::sync::oneshot::Receiver<()> {
    capture.expect_detached_settlement()
}
pub fn note_capture_settlement(capture: &CaptureModule) {
    capture.note_detached_settlement();
}
pub fn hold_capture_slot(capture: &CaptureModule) -> impl FnOnce() + use<> {
    capture.hold_slot_for_test()
}
pub fn abandon_launch_attempt(sessions: &BrowserSessions, key: &str, id: &str) {
    sessions.abandon_launch_attempt(key, id);
}
pub async fn note_filled_page(plane: &BrowserPlane, identity: &RouteIdentity, loader: &str) {
    plane.note_filled_page_for_test(identity, loader).await;
}
pub async fn grant_count(plane: &BrowserPlane) -> usize {
    plane.grant_count_for_test().await
}
pub fn copy_pending_clear(target: &Profiles, source: &Profiles, source_id: &str, target_id: &str) {
    target.copy_pending_clear_for_test(source, source_id, target_id);
}
pub fn enter_submits_form(target: &crate::browser::keys::KeyTarget) -> bool {
    let submits = target.expected.activation_invokes_form_submit
        || matches!(target.expected.implicit_submit, Some(Ok(_)));
    target.key == crate::browser::keys::Key::Enter && submits
}
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
pub fn has_launch_service(construction: &crate::browser_choice::BrowserConstruction) -> bool {
    construction.has_launch_service_for_test()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod automatic {
    pub use crate::browser_launch_service::automatic::fixtures::*;
    pub use crate::browser_launch_service::automatic::Hooks;
}
pub use crate::browser_choice::{
    fixtures::{block_native_launch, set_hooks},
    ConstructionHooks,
};
pub mod resolution {
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        all(windows, windows_agent_browser_reviewed)
    ))]
    pub use crate::browser_choice::attempt::LaunchAttempt;
    pub use crate::browser_choice::detection::{detect, DetectionHooks};
    pub use crate::browser_choice::resolution::{
        ResolutionBudget, ResolutionFailure, ResolutionWorkers, TEST_LOCK,
    };

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        all(windows, windows_agent_browser_reviewed)
    ))]
    pub fn launch_deadline_refusal() -> serde_json::Value {
        crate::browser_choice::attempt::Refusal::Deadline.as_json()
    }
}
pub use crate::browser_launch::module_worker::fixtures::{
    publish_pending_browser, PendingBrowserFixture,
};
pub mod capture_fixture {
    pub use crate::login_capture::{cases::*, test_support::*};

    pub fn launch_refusal_reply(
        refusal: &crate::login_capture::CaptureLaunchRefusal,
    ) -> serde_json::Value {
        refusal.reply()
    }

    pub fn launcher(
        capture: &crate::login_capture::CaptureModule,
    ) -> Option<std::sync::Arc<dyn crate::login_capture::CaptureLauncher>> {
        capture.launcher()
    }
}
pub mod webp_fixture {
    pub use crate::webp::fixtures::{claiming, heavy, is_lossless, LOSSLESS, LOSSY};
}
pub use crate::browser::navigation::ax_index::take_node_reads;
#[cfg(target_os = "macos")]
pub use crate::browser::navigation::native_select_fixture::launcher as native_select_launcher;
pub use crate::browser::zoom::key_value_fixture;
pub use crate::browser_choice::launch::not_configured;
#[cfg(target_os = "macos")]
pub use crate::browser_crash_reports::test_support::ScriptedQuery;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use crate::browser_launch_service::startup_fixtures::{
    open_bad_launch_journal, recover_recorded_orphan,
};
#[cfg(unix)]
pub use crate::login_import::fixtures::OpenImportProfile;
pub use crate::login_import::import_question;
pub use crate::profile::managed::{sample_rebind_question, WINDOWS_REBIND_PENDING_FORMAT};

pub use crate::browser::fixtures::{
    admit_current_browser_activity, browser_error_replies, browser_tool_definitions_with,
    has_context, insert_context, perform_browser_activity, resolve_context_ref,
};

pub mod test_browser {
    #[cfg(target_os = "macos")]
    pub use crate::test_browser::spawn_for_test;
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    pub use crate::test_browser::windows_headful_ci;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub use crate::test_browser::{spawn_barred, spawn_cdp_fixture, CDP_FIXTURE_PATH};
}

#[cfg(windows)]
pub const WINDOWS_AGENT_BROWSER_REVIEW: Option<&str> =
    crate::browser_config::WINDOWS_AGENT_BROWSER_REVIEW;

#[path = "windows_launch/real_browser_tests/outline_refs.rs"]
pub mod browser_fixture_outline_refs;
