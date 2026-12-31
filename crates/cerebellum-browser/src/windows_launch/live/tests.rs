use std::{fs, os::windows::fs::OpenOptionsExt, path::Path};

use super::{super::capture, fixtures::*, *};
use crate::browser_launch::{AuthorizedLaunchIntent, LAUNCH_JOURNAL_FILE_NAME};
use crate::{
    browser_config::short_test_browser_config,
    windows_launch::{data_root, discovery::DiscoveryRoots},
};
use cerebellum_core::journal::LifecycleState;

#[tokio::test]
async fn windows_automatic_journal_image_is_reaped_on_startup() {
    use super::super::{AutomaticHooks, ChosenLaunchService};
    use crate::browser_choice::resolution::TEST_LOCK as SERVICE_TESTS;
    use crate::browser_choice::{BrowserChoice, BrowserProduct, BrowserTiming};
    use crate::browser_launch::VerifiedExecutableIdentity;
    use crate::windows_launch::discovery::CHROME_PUBLISHER;
    use crate::windows_launch::discovery_fixture::{install_header, signature_reading, Fixture};

    let _serial = SERVICE_TESTS.lock().await;
    let home = Fixture::new();
    let expected_path = home.machine_image();
    install_header(
        &expected_path,
        cerebellum_windows::identity::native_pe_machine().unwrap(),
    );
    let roots = home
        .roots()
        .with_signature_reading(|_| signature_reading(CHROME_PUBLISHER));
    let config = BrowserTiming::default().into_pathless_config();
    let service = Arc::new(
        ProductionLaunchService::open_test_root(
            config.clone(),
            &home.0,
            roots,
            std::env::vars_os().collect(),
        )
        .unwrap(),
    );
    service.set_test_session_active(Some(true));
    let chosen = ChosenLaunchService {
        service: service.clone(),
        choice: BrowserChoice::Automatic {
            product: BrowserProduct::ChromeStable,
        },
        hooks: None,
    };
    let attempt = chosen.attempt(&|| false).unwrap();
    let image = service
        .resolve_executable(Some(&attempt))
        .unwrap()
        .executable;
    let state = service.startup.as_ref().unwrap();
    let route = accepted("automatic-restart-project");
    let (cleanup, sequence) = stage_finished_process_with_intent(
        state,
        state.lifecycle().unwrap(),
        &route,
        "automatic-restart",
        |profile| {
            let input = profile.launch_input(&route, "automatic-restart").unwrap();
            service
                .prepare_barred(image, input)
                .unwrap()
                .intent_for_test()
        },
    );
    state
        .with_journal(|journal| {
            let audit = journal.read_attempt(sequence).unwrap();
            assert_eq!(audit.lifecycle, LifecycleState::Dispatched);
            let intent: AuthorizedLaunchIntent =
                serde_json::from_slice(&audit.descriptor_bytes).unwrap();
            let VerifiedExecutableIdentity::WindowsImage(image) =
                intent.verified_executable_identity
            else {
                panic!("the pathless launch did not record a WindowsImage");
            };
            assert_eq!(image.canonical_image_path, expected_path);
            assert_eq!(image.publisher, CHROME_PUBLISHER);
        })
        .unwrap();
    let profile = cleanup.profile.directory().to_owned();
    drop(cleanup);
    drop(chosen);
    drop(service);

    let restarted = LaunchState::durable(&home.0, &config, None).unwrap();
    assert!(restarted.pending.is_empty());
    assert!(profile.is_dir(), "startup must keep the durable profile");
    restarted
        .with_journal(|journal| {
            assert!(journal.active_launch_record(sequence).unwrap().is_none());
        })
        .unwrap();
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

fn block_deletion(path: &Path) -> fs::File {
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE, not FILE_SHARE_DELETE
        .open(path)
        .unwrap()
}

#[test]
fn windows_capture_restarts_and_retries_a_failed_disposable_delete_at_the_same_root() {
    let home = cortexkit_test_support::ScratchDir::new("capture-retry");
    let root = home.join("capture");
    capture::prepare_root_for_test(&root).unwrap();
    let config = short_test_browser_config();
    let state = Arc::new(LaunchState::durable(&home, &config, Some(&root)).unwrap());
    let (mut cleanup, sequence) = stage_finished_process(
        &state,
        capture::open_lifecycle(&root).unwrap(),
        &accepted("capture-project"),
        "capture-a1",
    );
    let profile = cleanup.profile.directory.clone();
    let child = profile.join("chrome-held-file");
    fs::write(&child, b"fixture").unwrap();
    let blocked = block_deletion(&child);
    assert!(matches!(
        cleanup.after_reap(),
        Err(CleanupStage::DisposableDelete)
    ));
    assert!(profile.is_dir());
    drop(blocked);
    drop(cleanup);
    drop(state);

    let reopened = LaunchState::durable(&home, &config, Some(&root)).unwrap();
    assert!(
        reopened.pending.is_empty(),
        "startup could not retry capture deletion"
    );
    assert!(!profile.exists());
    reopened
        .with_journal(|journal| {
            assert!(journal.active_launch_record(sequence).unwrap().is_none());
        })
        .unwrap();
}

struct CaptureRecoveryCut {
    home: cortexkit_test_support::ScratchDir,
    root: PathBuf,
    profile: PathBuf,
    registry: PathBuf,
    sequence: u64,
}

impl CaptureRecoveryCut {
    fn stage() -> Self {
        let home = cortexkit_test_support::ScratchDir::new("capture-recovery-cut");
        let root = home.join("capture");
        capture::prepare_root_for_test(&root).unwrap();
        let config = short_test_browser_config();
        let state = Arc::new(LaunchState::durable(&home, &config, Some(&root)).unwrap());
        let (cleanup, sequence) = stage_finished_process(
            &state,
            capture::open_lifecycle(&root).unwrap(),
            &accepted("capture-project"),
            "capture-a1",
        );
        let profile = cleanup.profile.directory.clone();
        drop(cleanup);
        Self {
            home,
            registry: root.join(".ck-browser-profile-registry-v1.json"),
            root,
            profile,
            sequence,
        }
    }

    fn restart(&self) -> LaunchState {
        LaunchState::durable(&self.home, &short_test_browser_config(), Some(&self.root)).unwrap()
    }

    fn assert_pending(&self, state: &LaunchState, registry_before: &[u8]) {
        assert_eq!(state.pending.len(), 1, "capture must stay pending");
        assert_eq!(state.pending[0].launch_attempt_id, "capture-a1");
        assert_eq!(fs::read(&self.registry).unwrap(), registry_before);
        state
            .with_journal(|journal| {
                assert_eq!(
                    journal.read_attempt(self.sequence).unwrap().lifecycle,
                    LifecycleState::Dispatched
                );
            })
            .unwrap();
    }

    fn assert_directory_absent(&self) {
        assert_eq!(
            fs::symlink_metadata(&self.profile).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    fn assert_recovered(&self) {
        let state = self.restart();
        assert!(
            state.pending.is_empty(),
            "capture remained pending after the directory was removed"
        );
        self.assert_directory_absent();
        let registry: serde_json::Value =
            serde_json::from_slice(&fs::read(&self.registry).unwrap()).unwrap();
        assert!(registry["records"].as_object().unwrap().is_empty());
        state
            .with_journal(|journal| {
                let record = journal.read_attempt(self.sequence).unwrap();
                assert_eq!(record.lifecycle, LifecycleState::Finalized);
                assert!(record.recovery_supplied_terminal);
            })
            .unwrap();
    }
}

#[test]
fn windows_capture_recovery_cut_retries_a_failed_registry_write_after_directory_removal() {
    let cut = CaptureRecoveryCut::stage();
    let registry_before = fs::read(&cut.registry).unwrap();
    let blocked = block_deletion(&cut.registry);
    let state = cut.restart();
    cut.assert_directory_absent();
    cut.assert_pending(&state, &registry_before);
    drop(state);
    drop(blocked);

    cut.assert_recovered();
}

#[test]
fn windows_capture_recovery_cut_restarts_after_directory_removal_before_registry_write() {
    let cut = CaptureRecoveryCut::stage();
    let registry_before = fs::read(&cut.registry).unwrap();
    // Simulate stopping after deleting the directory, before the registry write.
    fs::remove_dir_all(&cut.profile).unwrap();
    assert_eq!(fs::read(&cut.registry).unwrap(), registry_before);

    cut.assert_recovered();
}

#[test]
fn windows_capture_recovery_cut_leaves_an_inaccessible_directory_pending() {
    let cut = CaptureRecoveryCut::stage();
    let registry_before = fs::read(&cut.registry).unwrap();
    let witness = cut.profile.join("witness");
    fs::write(&witness, b"original").unwrap();
    let blocked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .custom_flags(0x02000000) // FILE_FLAG_BACKUP_SEMANTICS opens the directory itself.
        .open(&cut.profile)
        .unwrap();
    let state = cut.restart();
    cut.assert_pending(&state, &registry_before);
    drop(blocked);
    assert_eq!(fs::read(witness).unwrap(), b"original");
}

#[test]
fn windows_capture_recovery_cut_leaves_a_substituted_directory_pending() {
    let cut = CaptureRecoveryCut::stage();
    let registry_before = fs::read(&cut.registry).unwrap();
    let parked = cut.root.join("parked");
    fs::rename(&cut.profile, &parked).unwrap();
    fs::create_dir(&cut.profile).unwrap();
    let witness = cut.profile.join("witness");
    fs::write(&witness, b"replacement").unwrap();

    let state = cut.restart();
    cut.assert_pending(&state, &registry_before);
    assert_eq!(fs::read(witness).unwrap(), b"replacement");
    assert!(parked.is_dir());
}

#[test]
fn windows_durable_profile_refuses_second_holder_after_failed_terminal_write() {
    let home = cortexkit_test_support::ScratchDir::new("terminal-write-retry");
    let config = short_test_browser_config();
    let service = ProductionLaunchService::open_test_root(
        config.clone(),
        &home,
        DiscoveryRoots::new(None, None, None),
        Vec::new(),
    )
    .unwrap();
    let state = service.startup.as_ref().unwrap();
    let route = accepted("durable-project");
    let (mut cleanup, sequence) =
        stage_finished_process(state, state.lifecycle().unwrap(), &route, "first-attempt");
    let journal_path = data_root::launch_journal_dir(&home).join(LAUNCH_JOURNAL_FILE_NAME);
    let blocked = block_deletion(&journal_path);
    assert!(matches!(
        cleanup.after_reap(),
        Err(CleanupStage::RecordTerminalization)
    ));
    assert!(cleanup.profile.held.is_none());
    assert!(
        cleanup.profile.rollback_failure.is_none(),
        "custody release failed instead"
    );
    drop(blocked);
    drop(cleanup);
    let replacement = state
        .with_journal(|journal| {
            assert_eq!(
                journal.read_attempt(sequence).unwrap().lifecycle,
                LifecycleState::Dispatched
            );
            service.take_profile(state, journal, &route, "replacement-attempt", None)
        })
        .unwrap();
    service
        .take_and_return_profile_custody(&accepted("another-project"), "unrelated")
        .expect("an unrelated durable profile remains launchable");

    let reopened = LaunchState::durable(&home, &config, None)
        .expect("a replacement holder must not obstruct startup recovery");
    assert!(reopened.pending.is_empty());
    assert_eq!(
        replacement.err(),
        Some(BrowserLaunchOutcome::RegistryProfileBusy.as_json())
    );
    reopened
        .with_journal(|journal| {
            assert!(journal.active_launch_record(sequence).unwrap().is_none());
        })
        .unwrap();
    service
        .take_and_return_profile_custody(&route, "recovered")
        .expect("the durable profile is usable after recovery settles the launch");
}
