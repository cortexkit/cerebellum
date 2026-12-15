//! Prerequisite and fallback replies for a new agent-browser launch.

use serde_json::{json, Value};

use super::BrowserChoice;
use crate::{BrowserConfig, BrowserSurface};

/// Report the configured executable's state only when starting a browser.
/// Attached sessions and the Chrome extension do not use this check.
pub(crate) fn browser_launch_prerequisite(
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
            "reason":"Correct the browser executable and its expected identity in Cerebellum's settings, then restart the module.",
        })),
        BrowserSurface::Available(config) => match config.executable_path.as_deref() {
            Some(path) if path.is_file() => None,
            Some(path) => Some(json!({
                "outcome":"executable_missing", "expected_path":path,
                "reason":"Make the configured browser executable available or correct browser.executable_path in Cerebellum's settings.",
            })),
            None => Some(not_configured()),
        },
    }
}

pub(crate) fn not_configured() -> Value {
    json!({
        "outcome":"executable_missing",
        "reason":"Configure browser.executable_path and browser.expected_identity in Cerebellum's settings, then restart the module.",
    })
}

pub(crate) fn no_launch_service_refusal(choice: &BrowserChoice, config: &BrowserConfig) -> Value {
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
