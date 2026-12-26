use std::{fs::OpenOptions, time::Duration};

use cerebellum_windows::{
    foreground_window_number,
    process::{observe_process_generation, ProcessGenerationLiveness},
    window_owner,
};

use crate::browser_launch::{BrowserProcessGeneration, LaunchAttestationRecord};

use super::*;

pub(super) fn browser_generation(home: &Path) -> BrowserProcessGeneration {
    let audit = open_journal(home).read_attempt(1).unwrap();
    assert_eq!(audit.lifecycle, LifecycleState::Dispatched);
    let attestation = audit
        .attachment_slots
        .iter()
        .find(|slot| slot.slot == "browser.launch.attestation")
        .expect("the live browser has a committed launch attestation");
    serde_json::from_slice::<LaunchAttestationRecord>(&attestation.opaque_bytes)
        .unwrap()
        .generation
        .process_generation
}

pub(super) fn is_browser_foreground(generation: BrowserProcessGeneration) -> bool {
    let Some(window) = foreground_window_number() else {
        return false;
    };
    window_owner(window).is_ok_and(|(pid, _)| pid == generation.pid)
        && observe_process_generation(generation.pid, generation.windows_filetime().unwrap())
            == ProcessGenerationLiveness::Live
        && foreground_window_number() == Some(window)
}

#[tokio::test]
#[ignore = "ci: requires hosted Windows headful CI, native Chrome and the HTTPS sign-in fixture"]
async fn windows_browser_headful_present_and_resume_use_verified_foreground() {
    assert!(crate::test_browser::windows_headful_ci());
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    let arch = std::env::var("RUNNER_ARCH").unwrap();
    assert!(matches!(arch.as_str(), "X64" | "ARM64"), "{arch}");
    let sign_in = PathBuf::from(std::env::var_os("CK_WINDOWS_CAPTURE_SIGN_IN").unwrap());
    assert!(sign_in.with_file_name("ready").is_file());
    assert!(!sign_in.exists());

    let origin = "https://127.0.0.1";
    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    fixture.allow_page(origin).await;
    let session = fixture.launch("durable").await;
    let url = format!("{origin}/login");
    let navigated = fixture
        .call(
            "navigate",
            json!({
                "url":url, "wait":"settle", "intent":"open the synthetic sign-in page",
                "severity":{"tier":4,"credential":false,"financial":false},
            }),
        )
        .await;
    assert_ok(&navigated);
    assert_eq!(navigated["url_final"], url);
    let generation = browser_generation(&fixture.home.0);
    assert!(
        !is_browser_foreground(generation),
        "navigate took foreground"
    );

    let presented = fixture.call("present", json!({"origin":origin})).await;
    let flashed = fixture
        .trace
        .events
        .lock()
        .unwrap()
        .contains(&"browser taskbar flash requested");
    println!("present on {arch}: {}", presented["outcome"]);
    if arch == "X64" || presented["outcome"] == "presented" {
        assert_eq!(presented["outcome"], "presented", "{presented}");
        assert!(is_browser_foreground(generation));
        assert!(!flashed, "successful activation must not flash the taskbar");

        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&sign_in)
            .unwrap();
        // Wait for the production handoff poll to observe the new cookie and
        // the disappearance of the credential field before calling resume.
        let facts = fixture.planes.routes.get(10, 1).unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            while fixture
                .planes
                .sessions
                .human_in_control(
                    &facts.identity.conversation_key,
                    fixture.planes.lease_clock.as_ref(),
                )
                .is_some()
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the synthetic login was not observed");
        let resumed = fixture.call("resume", json!({})).await;
        assert_eq!(
            resumed,
            json!({"outcome":"resumed", "handoff":"login_observed", "origin":origin})
        );
        fs::remove_file(sign_in).unwrap();
    } else {
        assert_eq!(
            presented,
            json!({
                "outcome":"present_failed",
                "error_text":"Windows kept the browser window behind other windows; its taskbar button is flashing",
                "remedy":"The browser window didn't come to the front. Call present once more. If that fails too, ask the person to open the browser window.",
            })
        );
        assert!(
            flashed,
            "foreground refusal did not request a taskbar flash"
        );
        assert!(!is_browser_foreground(generation));
        let resumed = fixture.call("resume", json!({})).await;
        assert_eq!(
            resumed,
            json!({"outcome":"no_handoff", "remedy":"The browser isn't with the person now, so there is nothing to resume. Go on, or call present to bring it to them."})
        );
    }
    fixture.close(&session, 1).await;
}
