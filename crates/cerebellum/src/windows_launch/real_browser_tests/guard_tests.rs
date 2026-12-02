//! Real-browser proofs for the checks made on the Chrome install and on the
//! agent profile before Chrome starts.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;

fn preferences(profile: &Path) -> Value {
    let path = profile.join(r"Default\Preferences");
    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap()
}

/// Wait until Chrome itself has committed `Preferences` while running.
///
/// The launcher seeds `Preferences` with two keys before Chrome starts, and
/// Chrome rewrites the file on its own cadence while running. A slow runner
/// can otherwise close Chrome before it ever commits, leaving only the
/// launcher's keys behind and failing the post-close assertions without
/// saying anything about the product.
async fn wait_for_chrome_preferences(profile: &Path) {
    const DEADLINE: Duration = Duration::from_secs(60);
    const POLL_INTERVAL: Duration = Duration::from_millis(250);
    let path = profile.join(r"Default\Preferences");
    let start = Instant::now();
    loop {
        let contents = fs::read(&path)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        if contents
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .is_some_and(|saved| saved.as_object().is_some_and(|object| object.len() > 2))
        {
            return;
        }
        if start.elapsed() >= DEADLINE {
            panic!(
                "Chrome did not rewrite Preferences within {DEADLINE:?}: {}",
                contents
                    .as_deref()
                    .unwrap_or("<Preferences could not be read>"),
            );
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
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
    // Wait for Chrome itself to commit Preferences while it is still running.
    // Closing first lets a slow runner shut Chrome down before it ever
    // writes, leaving only the launcher's seed keys behind.
    wait_for_chrome_preferences(&profile).await;
    // Install the trace while closing so the test-only close recording
    // reports whether Chrome exited after the graceful request.
    let _trace = setup_trace(Some(Arc::clone(&fixture.trace)));
    fixture.close(&session, 1).await;
    let close = match *fixture.trace.graceful_close.lock().unwrap() {
        Some(true) => "graceful",
        // A forced close of a healthy Chrome is a separate problem worth
        // seeing, so the failure messages below name it.
        Some(false) => "forced",
        None => "unknown",
    };
    let saved = preferences(&profile);
    assert_eq!(
        saved["credentials_enable_service"], false,
        "after a {close} close: {saved}"
    );
    assert_eq!(
        saved["profile"]["password_manager_enabled"], false,
        "after a {close} close: {saved}"
    );
    // Chrome rewrote the file at shutdown, so the values are what Chrome kept,
    // not only what the launcher wrote before starting it.
    assert!(
        saved.as_object().unwrap().len() > 2,
        "Chrome did not rewrite Preferences after a {close} close: {saved}"
    );
    assert!(
        saved.pointer("/prefs/preference_reset_time").is_none(),
        "Chrome reset tampered preferences after a {close} close: {saved}"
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
