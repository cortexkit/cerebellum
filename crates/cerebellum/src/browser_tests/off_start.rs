use cerebellum_browser::for_tests::{open_bad_launch_journal, recover_recorded_orphan};

#[test]
fn off_start_publishes_the_same_journal_open_failure_as_automatic() {
    use crate::browser_startup::publish_startup_with;
    use crate::browser_tests::startup::{startup, startup_planes};
    use crate::launch_recovery::{ClearRefusal, LaunchRecoveryRegistry};

    let automatic = startup(Some("automatic"), 700);
    let automatic_failure = open_bad_launch_journal(
        automatic.timing.into_pathless_config(),
        &LaunchRecoveryRegistry::new(),
    );
    let disabled = startup(None, 700);
    let planes = startup_planes(disabled.clone(), true);
    publish_startup_with(
        &planes,
        disabled.timing,
        true,
        |config, persistence, registry| {
            assert!(persistence.is_durable());
            assert_eq!(open_bad_launch_journal(config, registry), automatic_failure);
        },
    );
    assert_eq!(
        planes
            .management
            .profiles
            .launch_recovery_registry()
            .preview("project-1", None),
        Err(ClearRefusal::NotRetained)
    );
    assert!(planes.launch_service.is_none());
}

#[tokio::test]
async fn off_start_reaps_a_recorded_orphan_and_publishes_clear_state() {
    use crate::browser_startup::publish_startup_with;
    use crate::browser_tests::startup::{startup, startup_planes};
    use crate::launch_recovery::ClearRefusal;

    let disabled = startup(None, 700);
    let planes = startup_planes(disabled.clone(), true);
    assert_eq!(
        planes
            .management
            .profiles
            .launch_recovery_registry()
            .preview("project-1", None),
        Err(ClearRefusal::NotReady)
    );
    let mut reaped = false;
    publish_startup_with(
        &planes,
        disabled.timing,
        true,
        |config, persistence, registry| {
            assert!(persistence.is_durable());
            assert!(config.executable_path.is_none() && config.expected_identity.is_none());
            recover_recorded_orphan(config, registry, &mut reaped);
        },
    );
    assert!(reaped);
    assert!(planes.launch_service.is_none());
    let (reply, question) = planes
        .management
        .profiles
        .open_launch_recovery_clear("project-1", None, true)
        .await;
    assert!(question.is_none());
    assert_eq!(reply["reason"], "not_retained");
}
