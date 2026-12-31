//! Real-browser proofs for the checks made on the Chrome install and on the
//! agent profile before Chrome starts.

use std::time::Duration;

use super::*;

mod preferences;

/// Start a new copy of Chrome once. Windows examines a program at its first start,
/// which can take longer than the launch that a test measures may last.
fn first_start(image: &Path, profile: &Path) {
    let mut command = std::process::Command::new(image);
    command
        .args(["--headless=new", "--no-first-run", "--dump-dom"])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut chrome =
        cerebellum_windows::spawn::spawn_command(&mut command).expect("the copied Chrome starts");
    let end = std::time::Instant::now() + Duration::from_secs(180);
    while chrome.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= end {
            chrome.kill().unwrap();
            chrome.wait().unwrap();
            panic!("the copied Chrome didn't end its first start");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[tokio::test]
#[ignore = "ci: requires native Chrome copied into a test-owned protected machine root"]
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
        first_start(&image, &images.0.join("first-start"));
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
#[ignore = "ci: requires native installed Chrome; runs headless under the Windows CI real-browser phase"]
async fn windows_browser_real_agent_profile_keeps_password_saving_off() {
    assert!(!crate::test_browser::windows_headful_ci());
    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    let session = fixture.launch("durable").await;
    let path =
        profile_path(&fixture.intent(1, LifecycleState::Dispatched)).join(r"Default\Preferences");
    let chrome = fixture
        .trace
        .live_process
        .lock()
        .unwrap()
        .upgrade()
        .expect("the launched session owns the Chrome root process");

    // CDP readiness does not mean Chrome has committed its batched pref write.
    // Closing immediately can terminate the job before that write reaches disk.
    let rewritten = preferences::wait_for_rewrite(&path, Duration::from_secs(20)).await;
    if rewritten.is_none() {
        let metadata = fs::metadata(&path);
        let current = preferences::read(&path);
        let credentials_enable_service = current
            .as_ref()
            .map(|prefs| prefs.get("credentials_enable_service"));
        let password_manager_enabled = current
            .as_ref()
            .map(|prefs| prefs.pointer("/profile/password_manager_enabled"));
        report_failure(
            "waiting for Chrome to rewrite Preferences before close timed out",
            format_args!(
                "mtime={:?}, size={:?}, credentials_enable_service={credentials_enable_service:?}, \
                 profile.password_manager_enabled={password_manager_enabled:?}, Chrome pid={}, \
                 still running={:?}",
                metadata.as_ref().map(|file| file.modified()),
                metadata.as_ref().map(|file| file.len()),
                chrome.pid(),
                chrome.wait(0).map(|exit| exit.is_none()),
            ),
        );
    }
    drop(chrome);
    fixture.close(&session, 1).await;
    assert!(
        rewritten.is_some(),
        "Chrome did not rewrite Preferences before close"
    );
    let saved = preferences::read(&path).unwrap();
    assert_eq!(saved["credentials_enable_service"], false, "{saved}");
    assert_eq!(
        saved["profile"]["password_manager_enabled"], false,
        "{saved}"
    );
    assert!(
        preferences::was_rewritten(&saved),
        "Chrome did not rewrite Preferences: {saved}"
    );
    assert!(
        saved.pointer("/prefs/preference_reset_time").is_none(),
        "Chrome reset tampered preferences: {saved}"
    );
}

#[tokio::test]
#[ignore = "ci: requires native installed Chrome; runs headless under the Windows CI real-browser phase"]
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
