use cerebellum_browser::for_tests::windows::{
    discovery_attempts, open_missing_startup_root, recover_startup_record, stage_startup_record,
    startup_recoveries,
};

#[tokio::test]
async fn windows_recovery_without_a_launcher_reconciles_old_records_and_refuses_clear() {
    assert_windows_recovery_without_a_launcher(None).await;
}

#[tokio::test]
#[ignore = "manual: requires a reviewed cfg with the launch-admission revision unset"]
async fn windows_revisionless_automatic_startup_reconciles_old_records() {
    assert!(!crate::browser_build_admits());
    assert_windows_recovery_without_a_launcher(Some("automatic")).await;
}

async fn assert_windows_recovery_without_a_launcher(mode: Option<&str>) {
    use crate::browser_startup::publish_startup_with;
    use crate::browser_tests::startup::{startup, startup_planes};

    let home = cortexkit_test_support::ScratchDir::new("windows-startup-recovery");
    let settings = startup(mode, 700);
    let config = settings.timing.into_pathless_config();
    let (profile, recorded_generation, sequence) = stage_startup_record(&home, &config);
    let project = "windows-startup-test";

    let planes = startup_planes(settings.clone(), true);
    let before = startup_recoveries();
    let discovery = discovery_attempts();
    let mut orphan_alive = true;
    publish_startup_with(
        &planes,
        settings.timing,
        true,
        |config, journal, registry| {
            assert!(journal.is_durable());
            assert_eq!(config.browser_idle_timeout_ms, 700 * 60_000);
            assert!(config.executable_path.is_none() && config.expected_identity.is_none());
            // Stand in for a live orphan at the process boundary. Journal
            // reconciliation and profile custody still run on the fixture root.
            recover_startup_record(
                &home,
                config,
                registry,
                sequence,
                recorded_generation,
                &mut orphan_alive,
            );
        },
    );
    assert!(
        !orphan_alive,
        "the service must reap the recorded generation"
    );
    assert_eq!(startup_recoveries(), before + 1);
    assert_eq!(discovery_attempts(), discovery);
    assert!(profile.is_dir());
    assert!(planes.launch_service.is_none());
    let (reply, question) = planes
        .management
        .profiles
        .open_launch_recovery_clear(project, None, true)
        .await;
    assert!(question.is_none());
    assert_eq!(reply["reason"], "process_table_unreadable");
}

#[test]
fn windows_off_start_publishes_the_automatic_equivalent_journal_failure() {
    use crate::browser_launch::BrowserLaunchRecoveryFailure;
    use crate::browser_startup::publish_startup_with;
    use crate::browser_tests::startup::{startup, startup_planes};
    use crate::launch_recovery::{ClearRefusal, LaunchRecoveryRegistry};

    let open = open_missing_startup_root;
    let automatic = startup(Some("automatic"), 700);
    let failure = open(
        automatic.timing.into_pathless_config(),
        &LaunchRecoveryRegistry::new(),
    );
    assert_eq!(failure, BrowserLaunchRecoveryFailure::JournalOpen);
    let off = startup(None, 700);
    let planes = startup_planes(off.clone(), true);
    publish_startup_with(&planes, off.timing, true, |config, journal, registry| {
        assert!(journal.is_durable());
        assert_eq!(open(config, registry), failure);
    });
    assert!(planes.launch_service.is_none());
    assert_eq!(
        planes
            .management
            .profiles
            .launch_recovery_registry()
            .preview("windows-startup-test", None),
        Err(ClearRefusal::ProcessTableUnreadable)
    );
}
