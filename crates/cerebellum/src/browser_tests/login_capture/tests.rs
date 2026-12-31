use crate::computer_grants::ComputerGrants;
use crate::login_capture::*;
use cerebellum_browser::for_tests::capture_fixture::*;
use cerebellum_core::identity::AcceptedBindFacts;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[path = "tests/failure_tests.rs"]
mod failure_tests;
#[path = "tests/launch_refusal_tests.rs"]
mod launch_refusal_tests;
#[path = "tests/navigate_tests.rs"]
mod navigate_tests;
#[cfg(any(target_os = "linux", all(windows, windows_agent_browser_reviewed)))]
#[path = "tests/real_browser_tests.rs"]
pub(crate) mod real_browser_tests;
#[path = "tests/window_behind_tests.rs"]
mod window_behind_tests;

fn validate(reply: &Value) {
    crate::browser::validate_browser_result(crate::management::CAPTURE_LOGIN, reply).unwrap();
}

#[tokio::test]
async fn an_unsupported_platform_refuses_before_touching_anything() {
    let fixture = fixture_with(|env| env.platform_supported = false);
    let (outcome, question) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(
        outcome.reply,
        json!({
            "outcome": "capture_unsupported_on_platform",
            "remedy": "Save the sign-in on macOS or Windows.",
        })
    );
    crate::browser::validate_browser_result(crate::management::CAPTURE_LOGIN, &outcome.reply)
        .unwrap();
    let encoded = crate::tool_result::encode(outcome.reply).unwrap();
    let result: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(result["errorCode"], "capture_unsupported_on_platform");
    assert!(result["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Save the sign-in on macOS or Windows."));
    assert!(question.is_none());
    assert!(fixture.fs.contents().is_empty());
    assert!(!fixture.events.contains_prefix("tmutil"));
}
