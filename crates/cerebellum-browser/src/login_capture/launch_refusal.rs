//! What a refused browser launch means for a capture.
//!
//! The launch words its refusals for a caller that starts a browser session
//! itself: "retry the launch", "close that session's browser". A capture has
//! no such action, so this module keeps the launch's codes and words the
//! message and the remedy itself. No text of the launch is copied, because a
//! launch refusal can also hold the path of the browser or of a profile.

use serde_json::{json, Value};

use super::navigate::ONCE_MORE;
use crate::browser_choice::launch::OFF_MESSAGE;

/// A launch refusal, as a capture reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureLaunchRefusal {
    /// Where the launch stopped, or its outcome when it names no stage.
    pub stage: String,
    /// The launch's own reason code, when it gave one.
    pub reason: Option<String>,
    message: &'static str,
    remedy: &'static str,
}

/// A code made of lower-case words, such as `deadline_expired`. Anything else,
/// a sentence or a path among it, is left out.
fn code<'a>(refusal: &'a Value, field: &str) -> Option<&'a str> {
    refusal.get(field)?.as_str().filter(|text| {
        (1..=64).contains(&text.len())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    })
}

impl CaptureLaunchRefusal {
    /// Translate a refusal of the browser launch service.
    pub fn from_launch(refusal: &Value) -> Self {
        let outcome = code(refusal, "outcome").unwrap_or_default();
        let stage = code(refusal, "stage");
        // A browser that didn't get ready names its reason `cause`, and a
        // check of the configured browser file names it `reason`.
        let reason = ["reason_code", "cause", "reason"]
            .into_iter()
            .find_map(|field| code(refusal, field));
        let (message, remedy) = if refusal["reason"] == OFF_MESSAGE {
            (
                "The Fonso browser is off, so no browser was started.",
                "Ask the person to set Fonso browser to Automatic in Settings and to restart Browser and Computer Use with `ck module restart cerebellum`. Capture again only after that.",
            )
        } else {
            words(
                outcome,
                reason.unwrap_or_default(),
                stage.unwrap_or_default(),
            )
        };
        let stage = stage.unwrap_or(match outcome {
            "" => "launch",
            outcome => outcome,
        });
        Self {
            stage: stage.to_owned(),
            reason: reason.map(str::to_owned),
            message,
            remedy,
        }
    }

    /// The refusal's fields in the capture's reply.
    pub(crate) fn reply(&self) -> Value {
        let mut reply = json!({
            "stage": self.stage,
            "message": self.message,
            "remedy": self.remedy,
        });
        if let Some(reason) = &self.reason {
            reply["reason"] = json!(reason);
        }
        reply
    }
}

/// What happened, and what to do next. A failed cleanup and a cancellation
/// come first, because their reason codes name what led to them.
fn words(outcome: &str, reason: &str, stage: &str) -> (&'static str, &'static str) {
    match outcome {
        "cleanup_failure" => {
            return (
                "The browser didn't start, and it couldn't be confirmed that everything of it was cleaned up.",
                "Tell the person that the browser may still be running. Capture again only after they have checked.",
            )
        }
        "launch_cancelled" => {
            return (
                "The capture was stopped while the browser was starting.",
                "Capture again only if it's still needed.",
            )
        }
        _ => {}
    }
    match reason {
        "deadline_expired" => return ("The browser didn't start in time.", ONCE_MORE),
        "child_exit" => return (crate::browser::shared_reply::BROWSER_ENDED, ONCE_MORE),
        "no_supported_session" => {
            return (
                "This computer shows no desktop that the browser can open its windows on, so no browser was started.",
                "Ask the person to sign in to a Linux desktop session on this computer. Capture again only after that.",
            )
        }
        "pipe_closed" => {
            return (
                "The connection to the browser closed before the browser was ready.",
                ONCE_MORE,
            )
        }
        "responsibility_disclaim_unavailable" => {
            return (
                "macOS didn't let this tool start the browser safely, so no browser was started.",
                "Capturing again won't help. Tell the person.",
            )
        }
        "ptrace_unavailable" => {
            return (
                "Linux didn't let this tool check the browser it started, so the browser was stopped.",
                "Tell the person to give this tool CAP_SYS_PTRACE or to lower ptrace_scope. Capture again only after that.",
            )
        }
        "exec_chain_unresolved" => {
            return (
                "The browser file in the settings starts another program that isn't in the settings, so the browser was stopped.",
                "Tell the person to put the digest of the program that finally runs in the settings. Capture again only after that.",
            )
        }
        "generation_unreadable" => {
            return (
                "The start time of the browser's process couldn't be read, so the browser was stopped.",
                "Tell the person to let this tool read the process start times in /proc. Capture again only after that.",
            )
        }
        "unexpected_process_stop" | "signal_stop_limit_exceeded" => {
            return (
                "A signal stopped the browser while it was starting.",
                ONCE_MORE,
            )
        }
        "crash_reports_directory_unavailable" => {
            return (
                "The temporary folder for the browser's crash reports couldn't be made, so no browser was started.",
                "Tell the person to check that the disk has free space and that the temporary folder can be written. Capture again only after that.",
            )
        }
        "crash_reports_directory_backed_up" => {
            return (
                "Time Machine would back up the browser's crash reports, so no browser was started.",
                "Tell the person to exclude the temporary folder from Time Machine. Capture again only after that.",
            )
        }
        "crash_reports_backup_check_timed_out" | "crash_reports_backup_check_failed" => {
            return (
                "It couldn't be checked whether Time Machine backs up the browser's crash reports, so no browser was started.",
                ONCE_MORE,
            )
        }
        _ => {}
    }
    match outcome {
        "executable_missing" => (
            "Google Chrome wasn't found on this computer, so no browser was started.",
            "Tell the person, so they can install Google Chrome. Capture again only after that.",
        ),
        "identity_unverifiable" | "executable_identity_mismatch" => (
            "Google Chrome on this computer couldn't be verified, so it wasn't used.",
            "Tell the person to check the Chrome installation. Capture again only after that.",
        ),
        // The profile a capture asks for is its own temporary one, so the
        // launch's advice about another session's browser doesn't apply.
        "profile_busy"
        | "resource_busy"
        | "profile_recovery_pending"
        | "profile_registry_untrusted_root"
        | "profile_storage_unavailable"
        | "custody_locks_unavailable" => (
            "The temporary browser profile for this sign-in couldn't be used, so no browser was started.",
            ONCE_MORE,
        ),
        _ => match stage {
            "startup_recovery" => (
                "The previous browser couldn't be cleaned up, so no new one was started.",
                "Capturing again won't help. Tell the person to restart Browser and Computer Use with `ck module restart cerebellum`.",
            ),
            "capture_profile_path" => (
                "The temporary browser profile for this sign-in couldn't be used, so no browser was started.",
                ONCE_MORE,
            ),
            "launch_journal" | "launch_journal_lock" | "record_intent" | "record_generation"
            | "record_attestation" | "journal_finalization" => (
                "The browser launch couldn't be recorded, so the browser wasn't used.",
                ONCE_MORE,
            ),
            "spawn" => ("The browser's process couldn't be started.", ONCE_MORE),
            _ => ("The browser didn't start.", ONCE_MORE),
        },
    }
}
