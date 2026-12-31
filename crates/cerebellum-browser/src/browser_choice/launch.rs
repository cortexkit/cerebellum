//! Prerequisite and fallback replies for a new agent-browser launch.

use serde_json::{json, Value};

use super::BrowserChoice;
use crate::browser_config::{BrowserConfig, BrowserSurface};

#[doc(hidden)]
pub const OFF_MESSAGE: &str = "Fonso browser is off. To turn it on, set Fonso browser to Automatic in Settings, then restart Browser and Computer Use with `ck module restart cerebellum`.";
#[doc(hidden)]
pub const STABLE_ABSENT_MESSAGE: &str = "The stable version of Google Chrome wasn’t found on this computer. Install it, then try again.";
#[doc(hidden)]
pub const UNVERIFIED_MESSAGE: &str = "Couldn’t verify Google Chrome on this computer. Check the Chrome installation before trying again.";

/// Report the configured executable's state only when starting a browser.
/// Attached sessions and the Chrome extension do not use this check.
#[doc(hidden)]
pub fn browser_launch_prerequisite(
    choice: &BrowserChoice,
    surface: Option<&BrowserSurface>,
) -> Option<Value> {
    // The launcher resolves Automatic at launch time. Its runtime surface
    // carries timing but deliberately has no configured executable to check.
    if matches!(choice, BrowserChoice::Automatic { .. }) {
        return None;
    }
    match surface? {
        BrowserSurface::NotConfigured => Some(not_configured()),
        BrowserSurface::Refused(error) => Some(json!({
            "outcome":"identity_unverifiable", "reason_code":error.reason.reason_code(),
            "reason":UNVERIFIED_MESSAGE,
        })),
        BrowserSurface::Available(config) => match config.executable_path.as_deref() {
            Some(path) if path.is_file() => None,
            Some(path) => Some(json!({
                "outcome":"executable_missing", "expected_path":path,
                "reason":UNVERIFIED_MESSAGE,
            })),
            None => Some(not_configured()),
        },
    }
}

#[doc(hidden)]
pub fn not_configured() -> Value {
    json!({
        "outcome":"executable_missing",
        "reason":OFF_MESSAGE,
    })
}

/// Explain launch refusals on the wire without changing the engine's result vocabulary.
#[doc(hidden)]
pub fn explain_refusal(mut reply: Value, choice: &BrowserChoice) -> Value {
    if reply["reason_code"] == "deadline_expired" {
        return reply;
    }
    let message = match reply["outcome"].as_str() {
        Some("executable_missing") if matches!(choice, BrowserChoice::Automatic { .. }) => {
            STABLE_ABSENT_MESSAGE
        }
        Some("identity_unverifiable" | "executable_identity_mismatch") => UNVERIFIED_MESSAGE,
        _ => return reply,
    };
    if reply.get("reason").is_none() {
        reply["reason"] = json!(message);
    } else if reply["reason"] != message && reply.get("remedy").is_none() {
        reply["remedy"] = json!(message);
    }
    reply
}

#[doc(hidden)]
pub fn no_launch_service_refusal(choice: &BrowserChoice, config: &BrowserConfig) -> Value {
    if !matches!(choice, BrowserChoice::Automatic { .. }) {
        match config.executable_path.as_deref() {
            None => return json!({"outcome": "executable_missing"}),
            Some(path) if !path.is_file() => {
                return json!({"outcome": "executable_missing", "expected_path": path});
            }
            Some(_) => {}
        }
    }
    json!({
        "outcome": "browser_launch_unsupported",
        "reason": "this build has no browser launcher for this platform",
        "platform": std::env::consts::OS,
    })
}
