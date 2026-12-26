//! A refused browser launch: the capture's reply keeps the launch's reason,
//! says what happened, and copies no text that could hold a path.

use super::navigate_tests::told;
use super::*;
use crate::browser_choice::launch::not_configured;
use crate::browser_crash_reports::CrashReportRefusal;
use crate::browser_launch::PlatformLaunchError;

const PRIVATE: &str = "ck-made-up-person";

async fn refused(refusal: Value) -> CaptureOutcome {
    let fixture = fixture();
    fixture.launcher.script.lock().unwrap().launch_refusal = Some(refusal);
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "capture_launch_failed");
    validate(&outcome.reply);
    assert!(fixture.events.contains_prefix("profile_deleted"));
    nothing_captured(&fixture);
    outcome
}

#[tokio::test]
async fn a_refused_launch_keeps_its_reason_and_says_what_to_do() {
    for (refusal, stage, reason, message, remedy) in [
        (
            json!({"outcome": "executable_missing"}),
            "executable_missing",
            None,
            "Google Chrome wasn't found on this computer, so no browser was started.",
            "Tell the person, so they can install Google Chrome. Capture again only after that.",
        ),
        (
            json!({"outcome": "identity_unverifiable", "reason_code": "executable_probe_failed"}),
            "identity_unverifiable",
            Some("executable_probe_failed"),
            "Google Chrome on this computer couldn't be verified, so it wasn't used.",
            "Tell the person to check the Chrome installation. Capture again only after that.",
        ),
        (
            // The launch's own remedy speaks of a browser session and of an
            // operator; a capture has neither.
            json!({
                "outcome": "identity_unverifiable",
                "reason_code": "deadline_expired",
                "remedy": "Try starting the browser again.",
            }),
            "identity_unverifiable",
            Some("deadline_expired"),
            "The browser didn't start in time.",
            "Capture once more. If that fails too, stop and tell the person.",
        ),
        (
            json!({
                "outcome": "profile_startup_indeterminate",
                "cause": "child_exit",
                "stage": "handshake_child_exit",
            }),
            "handshake_child_exit",
            Some("child_exit"),
            "The browser ended by itself before it was ready.",
            "Capture once more. If that fails too, stop and tell the person.",
        ),
        (
            json!({"outcome": "internal_failure", "stage": "startup_recovery"}),
            "startup_recovery",
            None,
            "The previous browser couldn't be cleaned up, so no new one was started.",
            "Capturing again won't help. Tell the person to restart Browser and Computer Use with `ck module restart cerebellum`.",
        ),
    ] {
        let outcome = refused(refusal).await;
        let mut expected = json!({
            "outcome": "capture_launch_failed",
            "stage": stage,
            "message": message,
            "remedy": remedy,
        });
        let mut words = format!("{message}\n{remedy}\n");
        if let Some(reason) = reason {
            expected["reason"] = json!(reason);
            words += &format!("Reason: {}.\n", reason.replace('_', " "));
        }
        words += &format!("Stage: {}.", stage.replace('_', " "));
        assert_eq!(outcome.reply, expected);
        assert_eq!(told(&outcome.reply), words);
        assert_eq!(outcome.journal.outcome, "refused:capture_launch_failed");
    }
}

/// These refusals carry a path, a person's text or a holder's id beside their
/// codes, and none of it may reach the reply, its words or the journal.
#[tokio::test]
async fn a_refused_launch_copies_no_text_beside_its_codes() {
    let path = format!("/Users/{PRIVATE}/Applications/Chrome");
    for refusal in [
        json!({"outcome": "executable_missing", "expected_path": path}),
        json!({
            "outcome": "executable_identity_mismatch",
            "claim_kind": "image_digest",
            "expected_identity": path,
            "observed_identity": path,
        }),
        json!({"outcome": "profile_busy", "holder_id": PRIVATE, "remedy": path}),
        json!({"outcome": path, "stage": path, "reason_code": path, "remedy": path}),
        json!({"outcome": "internal_failure", "stage": "spawn", "reason": path}),
    ] {
        let outcome = refused(refusal).await;
        let journal = serde_json::to_string(&outcome.journal).unwrap();
        for text in [outcome.reply.to_string(), told(&outcome.reply), journal] {
            assert!(!text.contains(PRIVATE), "{text}");
            assert!(!text.contains("/Users"), "{text}");
        }
    }
}

/// Every refusal the launch gives a reason code or a remedy of its own has
/// words here too, rather than only "the browser didn't start".
#[test]
fn every_reason_of_the_launch_has_its_own_words() {
    let mut refusals: Vec<Value> = [
        CrashReportRefusal::DirectoryUnavailable,
        CrashReportRefusal::BackedUp,
        CrashReportRefusal::ExclusionCheckTimedOut,
        CrashReportRefusal::ExclusionCheckFailed,
    ]
    .map(CrashReportRefusal::launch_refusal)
    .into();
    refusals.extend(
        [
            PlatformLaunchError::ResponsibilityDisclaimUnavailable,
            PlatformLaunchError::PtraceUnavailable,
            PlatformLaunchError::GenerationUnreadable,
            PlatformLaunchError::UnexpectedStop { signal: 17 },
            PlatformLaunchError::SignalStopLimitExceeded {
                last_signal: 10,
                limit: 64,
            },
        ]
        .map(PlatformLaunchError::refusal),
    );
    refusals.extend([
        json!({"outcome": "launch_refused", "reason_code": "exec_chain_unresolved"}),
        json!({"outcome": "launch_refused", "reason_code": "no_supported_session"}),
        json!({"outcome": "launch_cancelled"}),
        json!({"outcome": "profile_startup_indeterminate", "cause": "pipe_closed"}),
        json!({"outcome": "cleanup_failure", "stage": "reap", "reason_code": "child_exit"}),
        json!({"outcome": "profile_storage_unavailable"}),
        json!({"outcome": "internal_failure", "stage": "launch_journal"}),
        not_configured(),
    ]);
    let general = CaptureLaunchRefusal::from_launch(&json!({"outcome": "unknown"})).reply();
    let mut messages = BTreeSet::new();
    for refusal in &refusals {
        let reply = CaptureLaunchRefusal::from_launch(refusal).reply();
        assert_ne!(reply["message"], general["message"], "{refusal}");
        messages.insert(reply["message"].to_string());
    }
    // The two failed backup checks and the two signal stops share a message.
    assert_eq!(messages.len(), refusals.len() - 2, "{messages:#?}");
}
