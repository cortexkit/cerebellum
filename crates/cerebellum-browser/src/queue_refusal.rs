//! A browser queue refusal, including the response sent when it names a tool.

use serde_json::{json, Value};

/// The remedy sent with a held-input refusal.
pub const HELD_INPUT_REMEDY: &str =
    "held input could not be confirmed released; the next input action retries the release first";

#[derive(Debug, PartialEq, Eq)]
pub enum QueueRefusal {
    Cancelled,
    Draining,
    WaitExpired,
    /// The session this call would drive is quarantined. Nothing was
    /// dispatched for the call.
    TargetBusy {
        /// The browser capability whose result vocabulary the reply uses.
        capability: &'static str,
        /// What to do instead, where the browser isn't the Fonso browser: its
        /// remedies name actions that don't exist in the person's Chrome.
        remedy: Option<&'static str>,
        step: &'static str,
        /// `held_input_unconfirmed` for held-input quarantine; absent for
        /// execution quarantine.
        reason: Option<&'static str>,
        /// The stuck action, or the refused input call.
        call: String,
    },
    /// Fewer than the two permits a call needs (one work, one release) are
    /// free for browser calls, possibly because stuck workers hold them.
    /// Nothing was dispatched for the call.
    CapacityExhausted {
        /// The browser capability whose result vocabulary the reply uses.
        capability: &'static str,
    },
}

impl QueueRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Draining => "module_draining",
            Self::WaitExpired => "queue_wait_expired",
            Self::TargetBusy { .. } => "target_busy",
            Self::CapacityExhausted { .. } => "blocking_capacity_exhausted",
        }
    }

    pub fn remedy(&self) -> &'static str {
        match self {
            Self::WaitExpired => "An earlier action in this conversation is still running, so this call wasn't started. Wait a few seconds, then call again.",
            Self::TargetBusy { remedy: Some(remedy), .. } => remedy,
            Self::TargetBusy { reason: Some(_), .. } => HELD_INPUT_REMEDY,
            Self::TargetBusy { reason: None, .. } => "An earlier action in this browser is still running, so this call wasn't started. Wait a few seconds, then call again. If it stays busy, call close and then launch.",
            Self::CapacityExhausted { .. } => "Too many browser calls are still running, so this one wasn't started. Wait a few seconds, then call again.",
            // docs/contracts/turn-stop-cancel-v1.md fixes these bytes.
            _ => "the queued browser call ended before authorization or execution",
        }
    }

    /// The capability and Response body of a refusal that is answered as a
    /// result of that capability rather than as a route error.
    pub fn response_body(&self) -> Option<(&'static str, Value)> {
        if let Self::CapacityExhausted { capability } = self {
            return Some((
                capability,
                json!({
                    "outcome": "blocking_capacity_exhausted",
                    "detail": {"dispatched": false, "step": "queue", "call": capability},
                    "remedy": self.remedy(),
                }),
            ));
        }
        let Self::TargetBusy {
            capability,
            step,
            reason,
            call,
            ..
        } = self
        else {
            return None;
        };
        let mut detail = json!({"dispatched": false, "step": step, "call": call});
        if let Some(reason) = reason {
            detail["reason"] = json!(reason);
            detail["held_state"] = json!("unknown");
        }
        Some((
            capability,
            json!({"outcome": "target_busy", "detail": detail, "remedy": self.remedy()}),
        ))
    }
}
