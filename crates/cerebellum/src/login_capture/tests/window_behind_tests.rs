//! Windows can keep the sign-in window behind other windows. The person can
//! still reach it from the taskbar, so the capture goes on as usual.

use std::sync::atomic::AtomicBool;

use super::navigate_tests::told;
use super::*;
use crate::tests::{capture_initial_reply, capture_late, ScriptedConsent};

const NOTICE: &str = "The sign-in window is open but behind other windows. Ask the person to click its flashing button in the taskbar.";

fn behind() -> BrowserScript {
    BrowserScript {
        window_behind: true,
        ..BrowserScript::default()
    }
}

/// The window is handed over, and the profile is removed however the capture
/// ends after that.
#[tokio::test]
async fn a_window_kept_behind_is_handed_over_and_every_ending_removes_the_profile() {
    let no_sign_in = || BrowserScript {
        logs_in: false,
        ..behind()
    };
    for (expected, script, cancels, notice_saved) in [
        ("captured", behind(), false, true),
        ("expired", no_sign_in(), false, true),
        (
            "no_login_observed",
            BrowserScript {
                exits_at_poll: Some(2),
                ..no_sign_in()
            },
            false,
            true,
        ),
        ("cancelled", no_sign_in(), true, true),
        // The caller couldn't record who gets the result.
        ("cancelled", no_sign_in(), false, false),
    ] {
        let fixture = fixture_with(|env| {
            if expected == "expired" {
                env.handoff_duration = Duration::from_millis(50);
            }
        });
        *fixture.launcher.script.lock().unwrap() = script;
        let (notify, notified) = tokio::sync::oneshot::channel();
        let request = ollama();
        let card = allow().script();
        let cancelled = AtomicBool::new(false);
        let call = CaptureCall {
            accepted: &accepted(),
            grants: &Arc::new(ComputerGrants::in_memory()),
            consent: consent(&card, &request, true),
            cancelled: || cancelled.load(Ordering::SeqCst),
        };
        let take_window = async {
            let handoff: CaptureHandoff = notified.await.expect("the window is handed over");
            assert!(
                !fixture.events.contains_prefix("browser_closed"),
                "the window was closed before the person could reach it"
            );
            cancelled.store(cancels, Ordering::SeqCst);
            handoff.proceed.send(notice_saved).unwrap();
            handoff.window
        };
        let (outcome, window) = tokio::join!(
            fixture
                .module
                .run_notifying(&request, call, Some(notify), None),
            take_window
        );
        assert_eq!(window, SignInWindow::BehindOtherWindows, "{expected}");
        assert_eq!(outcome.reply["outcome"], expected, "{}", outcome.reply);
        validate(&outcome.reply);
        assert!(
            fixture.events.contains_prefix("browser_closed"),
            "{expected}"
        );
        assert!(
            fixture.events.contains_prefix("profile_deleted"),
            "{expected}"
        );
        if expected == "captured" {
            assert_eq!(fixture.vault.calls(), 1);
            assert!(fixture.fs.files().is_empty());
        } else {
            nothing_captured(&fixture);
        }
    }
}

/// The Fonso learns where the window is from the first reply, and the capture
/// still settles as a late result. A window in front needs no such words.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_window_kept_behind_is_named_in_the_first_reply() {
    for window_behind in [true, false] {
        let fixture = fixture();
        fixture.launcher.script.lock().unwrap().window_behind = window_behind;
        let cingulate = ScriptedConsent::new();
        cingulate
            .raises("el_window")
            .answered_in_call("el_window", "allow");
        let planes = cingulate.planes(&fixture);
        let (writer, mut replies) = tokio::sync::mpsc::channel(8);
        let request = ollama();
        let reply = capture_initial_reply(
            &planes,
            &writer,
            &mut replies,
            610,
            json!({
                "credential_domain": request.credential_domain,
                "account": request.account,
                "fetch_url": request.fetch_url,
                "login_url": request.login_url,
            }),
        )
        .await;
        assert_eq!(reply["outcome"], "capture_pending", "{reply}");
        validate(&reply);
        assert_eq!(
            reply.get("remedy"),
            window_behind.then(|| json!(NOTICE)).as_ref()
        );
        assert_eq!(
            told(&reply).lines().any(|line| line == NOTICE),
            window_behind
        );
        let late = capture_late(&planes, 610).await;
        assert_eq!(late["result"]["outcome"], "captured", "{late}");
    }
}
