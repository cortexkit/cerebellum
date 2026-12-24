//! What a caller is told when the browser never becomes ready.

use super::*;

/// A durable profile outlives its launch, so a later launch reuses the same one.
fn durable() -> AcceptedBindFacts {
    let mut facts = accepted();
    facts.identity.profile_disposition = ProfileDisposition::Durable;
    facts.identity.session_kind = SessionKind::Primary;
    facts
}

async fn launch_as(plane: &Planes, facts: &AcceptedBindFacts) -> Value {
    handle_browser_control(BROWSER_LAUNCH, &json!({}), facts, plane).await
}

/// The first launch runs `script`, later ones answer the handshake.
fn hooks_running(effects: &Arc<Effects>, script: &'static str) -> Hooks {
    let next = effects.clone();
    fake_hooks(effects, move || {
        let mut fixture = FixtureExecutable::new(next.clone());
        fixture.script = (next.resolves.load(SeqCst) == 1).then_some(script);
        Ok(Box::new(fixture))
    })
}

/// Until it is reaped, a browser that ended still has its process entry, and
/// this process still holds the browser's ends of the pipes, so neither shows
/// that it ended. Its wait status must, well before the launch limit.
#[tokio::test]
async fn a_browser_that_ends_by_itself_is_told_at_once_and_its_profile_is_usable_again() {
    let _serial = TESTS.lock().await;
    for script in ["exit 1", "exit 0", "kill -KILL $$"] {
        let effects = Arc::new(Effects::default());
        let hooks = hooks_running(&effects, script);
        let storage = hooks.journal.clone().unwrap();
        let plane = plane(hooks);
        let facts = durable();

        let started = Instant::now();
        let reply = launch_as(&plane, &facts).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{script}: {:?}",
            started.elapsed()
        );
        assert_eq!(reply["outcome"], "profile_startup_indeterminate", "{reply}");
        assert_eq!(reply["cause"], "child_exit", "{script}: {reply}");
        assert_eq!(reply["stage"], "handshake_child_exit", "{reply}");
        assert!(reopened(&storage)
            .active_launch_record(1)
            .unwrap()
            .is_none());
        let rendered: Value =
            serde_json::from_slice(&crate::tool_result::encode(reply).unwrap()).unwrap();
        assert_eq!(
            rendered["content"][0]["text"],
            "The browser ended by itself before it was ready.\nIts profile may be open in another Chrome window. Call status. If no browser is running, call launch once more. If that fails too, tell the person.\nStage: handshake child exit."
        );

        let again = launch_as(&plane, &facts).await;
        assert_eq!(again["outcome"], "launched", "{script}: {again}");
        {
            let acquired = effects.acquisitions.lock().unwrap();
            assert_eq!(acquired.len(), 2);
            assert_eq!(acquired[0].profile, acquired[1].profile);
        }
        let _ = handle_browser_control(
            BROWSER_CLOSE,
            &json!({"browser_session_id": again["browser_session_id"]}),
            &facts,
            &plane,
        )
        .await;
        ResolutionWorkers::shared().wait_until_idle().await;
    }
}

#[tokio::test]
async fn a_browser_that_stays_silent_gets_the_whole_limit() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let hooks = hooks_running(&effects, "read -r ignored <&3");
    let limit = Duration::from_secs(3);
    let mut config = BrowserTiming::default().into_pathless_config();
    config.launch_handshake_deadline_ms = limit.as_millis() as u64;
    let plane = plane_with_timing(hooks, BrowserTiming::from_config(&config));

    let started = Instant::now();
    let reply = launch(&plane).await;
    assert_eq!(reply["cause"], "deadline_expired", "{reply}");
    assert!(started.elapsed() >= limit, "{:?}", started.elapsed());
    assert_rolled_back(&effects);
    ResolutionWorkers::shared().wait_until_idle().await;
}

#[tokio::test]
async fn a_sign_in_browser_that_ends_by_itself_says_so() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let fixture = crate::login_capture::test_support::fixture();
    let plane = capture_and_navigate::capture_plane(hooks_running(&effects, "exit 1"), &fixture);
    let capture =
        crate::login_capture::run_approved_for_launch_test(&plane.capture, &accepted(), || false)
            .await;
    assert_eq!(
        capture.reply,
        json!({
            "outcome": "capture_launch_failed",
            "stage": "handshake_child_exit",
            "reason": "child_exit",
            "message": "The browser ended by itself before it was ready.",
            "remedy": "Capture once more. If that fails too, stop and tell the person.",
        })
    );
    assert_eq!(capture.journal.deletion_succeeded, Some(true));
    ResolutionWorkers::shared().wait_until_idle().await;
}

/// Both kinds of start get the chosen screen and the switch that names it, and neither starts a browser
/// without one.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_browser_is_started_only_on_a_screen_and_is_told_which() {
    let _serial = TESTS.lock().await;
    const NO_DESKTOP: &str = "This computer shows no desktop that the browser can open its windows on. Repeating the call won't help. Ask the person to sign in to a Linux desktop session on this computer first.";
    for shown in [true, false] {
        let effects = Arc::new(Effects::default());
        let mut hooks = hooks_running(&effects, "exit 1");
        if !shown {
            hooks.screen = Some(None);
        }
        let fixture = crate::login_capture::test_support::fixture();
        let plane = capture_and_navigate::capture_plane(hooks, &fixture);
        let reply = launch(&plane).await;
        let capture =
            crate::login_capture::run_approved_for_launch_test(&plane.capture, &accepted(), || {
                effects.releases.load(SeqCst) > 1
            })
            .await;
        let requests = effects.requests.lock().unwrap().clone();
        if shown {
            assert_eq!(requests.len(), 2);
            for (environment, arguments) in requests {
                assert!(environment.contains(&("DISPLAY".into(), ":77".into())));
                assert_eq!(arguments.last().unwrap(), "--ozone-platform=x11");
            }
        } else {
            assert!(requests.is_empty());
            assert_eq!(
                reply,
                json!({
                    "outcome": "launch_refused",
                    "reason_code": "no_supported_session",
                    "remedy": NO_DESKTOP,
                })
            );
            assert_rolled_back(&effects);
            assert_eq!(
                capture.reply,
                json!({
                    "outcome": "capture_launch_failed",
                    "stage": "launch_refused",
                    "reason": "no_supported_session",
                    "message": "This computer shows no desktop that the browser can open its windows on, so no browser was started.",
                    "remedy": "Ask the person to sign in to a Linux desktop session on this computer. Capture again only after that.",
                })
            );
        }
        ResolutionWorkers::shared().wait_until_idle().await;
    }
}
