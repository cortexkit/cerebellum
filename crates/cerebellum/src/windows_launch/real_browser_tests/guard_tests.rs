//! Real-browser proofs for the checks made on the Chrome install and on the
//! agent profile before Chrome starts.

use super::*;

fn preferences(profile: &Path) -> Value {
    let path = profile.join(r"Default\Preferences");
    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap()
}

#[tokio::test]
#[ignore = "requires native Chrome copied into a test-owned protected machine root"]
async fn windows_browser_real_machine_install_bypass_is_recorded_and_the_launch_proceeds() {
    assert!(!crate::test_browser::windows_headful_ci());
    let images = TestHome::new();
    let program_files = images.0.join("program-files");
    let machine = program_files.join(r"Google\Chrome\Application");
    let per_user = images.0.join(r"per-user\Application");
    let source = installed_chrome();
    copy_application(source.parent().unwrap(), &machine);
    copy_application(source.parent().unwrap(), &per_user);
    let acl = protect_install(&machine);
    let roots = || DiscoveryRoots::new(Some(program_files.clone()), None, None);

    for (image, bypassed) in [
        (per_user.join("chrome.exe"), true),
        (machine.join("chrome.exe"), false),
    ] {
        let mut config = explicit_config();
        config.executable_path = Some(image);
        let mut fixture = BrowserFixture::new(TestHome::new(), config, roots(), "primary");
        let before = install_health_counts();
        let session = fixture.launch("durable").await;
        let intent = fixture.intent(1, LifecycleState::Dispatched);
        assert_eq!(verified_image(&intent).machine_install_bypassed, bypassed);
        fixture.close(&session, 1).await;
        let after = install_health_counts();
        assert_eq!(after.bypassed, before.bypassed + u64::from(bypassed));
    }
    drop(acl);
}

#[tokio::test]
#[ignore = "requires native installed Chrome; runs headless under the Windows CI real-browser phase"]
async fn windows_browser_real_agent_profile_keeps_password_saving_off() {
    assert!(!crate::test_browser::windows_headful_ci());
    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    let session = fixture.launch("durable").await;
    let profile = profile_path(&fixture.intent(1, LifecycleState::Dispatched));
    fixture.close(&session, 1).await;
    let saved = preferences(&profile);
    assert_eq!(saved["credentials_enable_service"], false, "{saved}");
    assert_eq!(
        saved["profile"]["password_manager_enabled"], false,
        "{saved}"
    );
    // Chrome rewrote the file at shutdown, so the values are what Chrome kept,
    // not only what the launcher wrote before starting it.
    assert!(
        saved.as_object().unwrap().len() > 2,
        "Chrome did not rewrite Preferences: {saved}"
    );
    assert!(
        saved.pointer("/prefs/preference_reset_time").is_none(),
        "Chrome reset tampered preferences: {saved}"
    );
}

#[tokio::test]
#[ignore = "requires native installed Chrome; runs headless under the Windows CI real-browser phase"]
async fn windows_browser_real_profile_with_a_link_inside_is_refused() {
    assert!(!crate::test_browser::windows_headful_ci());
    let outside = TestHome::new();
    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    let session = fixture.launch("durable").await;
    let profile = profile_path(&fixture.intent(1, LifecycleState::Dispatched));
    fixture.close(&session, 1).await;

    let junction = profile.join(r"Default\Planted");
    let symlink = profile.join("Planted");
    for (path, kind) in [(&junction, "junction"), (&symlink, "symbolic link")] {
        if kind == "junction" {
            cerebellum_windows::create_test_junction(path, &outside.0).unwrap();
        } else {
            std::os::windows::fs::symlink_dir(&outside.0, path).unwrap();
        }
        let refused = fixture.call("launch", json!({})).await;
        assert_eq!(
            refused["outcome"], "profile_storage_unavailable",
            "{kind}: {refused}"
        );
        fs::remove_dir(path).unwrap();
    }
    // The refusals released the profile and wrote no launch record.
    let session = fixture.launch("durable").await;
    fixture.intent(2, LifecycleState::Dispatched);
    fixture.close(&session, 2).await;
}
