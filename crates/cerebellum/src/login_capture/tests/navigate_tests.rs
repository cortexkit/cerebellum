//! A sign-in page that isn't opened: the refusal names the cause and the
//! site, and the address, which can carry a token, appears nowhere.

use super::*;
use crate::browser_session::NavigationDriveError;

const PATH_TOKEN: &str = "ck-made-up-path-token";
const QUERY_TOKEN: &str = "ck-made-up-query-token";
const CHECK_ADDRESS: &str = "Check login_url before you capture again, because each try asks the person. If it's right, the site may be down: tell the person.";
const TRY_LATER: &str = "Try again later, because each try asks the person and the site or the network may be slow now. If it fails again, check login_url and tell the person.";
const BROWSER_FAILED: &str = "Capture once more. If that fails too, stop and tell the person.";

fn login_url() -> String {
    format!("https://ollama.com/signin/{PATH_TOKEN}?ticket={QUERY_TOKEN}")
}

/// The words the caller reads for this reply.
pub(super) fn told(reply: &Value) -> String {
    let encoded = crate::tool_result::encode(reply.clone()).unwrap();
    let encoded: Value = serde_json::from_slice(&encoded).unwrap();
    encoded["content"][0]["text"].as_str().unwrap().to_owned()
}

fn failed(error_text: impl Into<String>) -> NavigationDriveError {
    NavigationDriveError::NavigationFailed {
        error_text: error_text.into(),
    }
}

fn out_of_time(navigation_sent: bool) -> NavigationDriveError {
    NavigationDriveError::NavigateNotReady {
        reason_code: "navigate_response_not_ready",
        navigation_sent,
    }
}

/// Run a capture whose sign-in page isn't opened, and check everything the
/// refusal says: the reply, the words made from it, and the journal record.
async fn refuses(script: BrowserScript, message: &str, remedy: &str, kind: &str) {
    let fixture = fixture();
    *fixture.launcher.script.lock().unwrap() = script;
    let request = CaptureRequest {
        login_url: login_url(),
        ..ollama()
    };
    let (outcome, _) = capture(&fixture, &request, allow()).await;
    // The browser was given the whole address, so its absence below is not
    // the absence of the address from the test.
    assert!(fixture
        .events
        .contains_prefix(&format!("navigate:{}", login_url())));

    assert_eq!(
        outcome.reply,
        json!({
            "outcome": "capture_launch_failed",
            "stage": "navigate",
            "message": message,
            "remedy": remedy,
        })
    );
    validate(&outcome.reply);
    let told = told(&outcome.reply);
    assert_eq!(told, format!("{message}\n{remedy}\nStage: navigate."));
    assert_eq!(
        outcome.journal.outcome,
        format!("refused:capture_launch_failed:navigate:{kind}")
    );
    assert_eq!(outcome.journal.origin, "https://ollama.com");
    let journal = serde_json::to_string(&outcome.journal).unwrap();
    for text in [outcome.reply.to_string(), told, journal] {
        for secret in [PATH_TOKEN, QUERY_TOKEN, "ticket", "/signin"] {
            assert!(!text.contains(secret), "{secret} is in {text}");
        }
    }

    assert!(!fixture.events.contains_prefix("present"));
    assert!(fixture.events.contains_prefix("browser_closed"));
    assert!(fixture.events.contains_prefix("profile_deleted"));
    nothing_captured(&fixture);
}

#[tokio::test]
async fn a_name_that_does_not_resolve_is_named_with_its_site() {
    refuses(
        BrowserScript {
            navigate_error: Some(failed("net::ERR_NAME_NOT_RESOLVED")),
            ..BrowserScript::default()
        },
        "The sign-in page on ollama.com didn't load: net::ERR_NAME_NOT_RESOLVED.",
        CHECK_ADDRESS,
        "ERR_NAME_NOT_RESOLVED",
    )
    .await;
}

#[tokio::test]
async fn a_sign_in_page_that_does_not_answer_in_time_says_so() {
    refuses(
        BrowserScript {
            navigate_error: Some(out_of_time(true)),
            ..BrowserScript::default()
        },
        "The sign-in page on ollama.com didn't load: it didn't answer in time.",
        TRY_LATER,
        "no_answer",
    )
    .await;
    refuses(
        BrowserScript {
            navigate_error: Some(failed("net::ERR_CONNECTION_TIMED_OUT")),
            ..BrowserScript::default()
        },
        "The sign-in page on ollama.com didn't load: net::ERR_CONNECTION_TIMED_OUT.",
        TRY_LATER,
        "ERR_CONNECTION_TIMED_OUT",
    )
    .await;
}

#[tokio::test]
async fn a_missing_network_is_not_blamed_on_the_address() {
    refuses(
        BrowserScript {
            navigate_error: Some(failed("net::ERR_INTERNET_DISCONNECTED")),
            ..BrowserScript::default()
        },
        "The sign-in page on ollama.com didn't load: net::ERR_INTERNET_DISCONNECTED.",
        "This computer has no network connection. Tell the person, and capture again only once it's back.",
        "ERR_INTERNET_DISCONNECTED",
    )
    .await;
}

/// A browser that ended closes its connection, but its last word can also be
/// a failed or a late page load; its process being gone settles which it was.
#[tokio::test]
async fn a_browser_that_ends_during_the_load_is_not_a_page_that_did_not_load() {
    for (error, gone) in [
        (NavigationDriveError::ConnectorFailure, false),
        (failed("net::ERR_ABORTED"), true),
        (out_of_time(true), true),
    ] {
        refuses(
            BrowserScript {
                navigate_error: Some(error),
                exits_at_poll: gone.then_some(1),
                ..BrowserScript::default()
            },
            "The browser ended while it was opening the sign-in page on ollama.com.",
            BROWSER_FAILED,
            "browser_ended",
        )
        .await;
    }
}

#[tokio::test]
async fn a_browser_that_hangs_during_the_load_is_not_a_slow_page() {
    refuses(
        BrowserScript {
            navigate_error: Some(out_of_time(true)),
            stops_answering: true,
            ..BrowserScript::default()
        },
        "The browser stopped responding while it was opening the sign-in page on ollama.com.",
        BROWSER_FAILED,
        "browser_not_responding",
    )
    .await;
    refuses(
        BrowserScript {
            navigate_error: Some(out_of_time(false)),
            ..BrowserScript::default()
        },
        "The browser didn't get ready in time, so the sign-in page on ollama.com wasn't opened.",
        BROWSER_FAILED,
        "browser_not_ready",
    )
    .await;
}

#[tokio::test]
async fn a_step_the_browser_refuses_is_not_a_page_that_did_not_load() {
    refuses(
        BrowserScript {
            navigate_error: Some(NavigationDriveError::CdpStepFailure {
                method: "Page.enable".into(),
            }),
            ..BrowserScript::default()
        },
        "The browser didn't carry out a step of opening the sign-in page on ollama.com.",
        BROWSER_FAILED,
        "browser_step_failed",
    )
    .await;
}

/// Only a network error name is repeated, so text that carries the address
/// can't bring it into the reply or the journal.
#[tokio::test]
async fn an_error_text_that_is_not_a_network_error_name_is_left_out() {
    for error_text in [
        format!("could not load {}", login_url()),
        format!("net::ERR_FAILED {}", login_url()),
    ] {
        refuses(
            BrowserScript {
                navigate_error: Some(failed(error_text)),
                ..BrowserScript::default()
            },
            "The sign-in page on ollama.com didn't load.",
            CHECK_ADDRESS,
            "page_failed",
        )
        .await;
    }
}

/// A window Windows wouldn't bring to the front keeps its own refusal.
#[tokio::test]
async fn a_foreground_refusal_keeps_its_stage_and_its_journal_record() {
    let fixture = fixture();
    fixture.launcher.script.lock().unwrap().present_error =
        Some(CapturePresentError::WindowsForegroundDenied);
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(
        outcome.reply,
        json!({
            "outcome": "capture_launch_failed",
            "stage": "present",
            "message": "Windows kept the browser window behind other windows; its taskbar button is flashing",
            "remedy": "retry the capture",
        })
    );
    assert_eq!(
        told(&outcome.reply),
        "Windows kept the browser window behind other windows; its taskbar button is flashing.\nRetry the capture.\nStage: present."
    );
    assert_eq!(outcome.journal.outcome, "refused:capture_launch_failed");
}
