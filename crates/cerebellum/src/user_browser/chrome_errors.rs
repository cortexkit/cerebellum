//! What a refusal says about a debugger command that Chrome rejected.

use super::*;

/// The messages Chrome is known to answer our commands with, as they stand in
/// its own source, and the two that the extension writes itself. A refusal
/// speaks to the agent as this tool, so it repeats no other text: an unknown
/// message could hold an address or something the page wrote.
const KNOWN_MESSAGES: &[&str] = &[
    "Agent is not enabled.",
    "Cannot find context with specified id",
    "Cannot navigate to invalid URL",
    "Cannot take screenshot with 0 width.",
    "Chrome didn't answer in time",
    "Command can only be executed on top-level targets",
    "Could not compute content quads.",
    "Could not find node with given id",
    "Could not find object with given id",
    "DOM agent hasn't been enabled",
    "DOM agent is not enabled",
    "Detached while handling command.",
    "Element is not focusable",
    "Execution context was destroyed.",
    "Fetch domain is not enabled",
    "Frame with the given frameId is not found.",
    "Frame with the given id does not belong to the target.",
    "Frame with the given id was not found.",
    "Inspected target navigated or closed",
    "Internal error",
    "Invalid InterceptionId.",
    "Invalid parameters",
    "No frame for given id found",
    "No frame with given id found",
    "No node found at given location",
    "No node with given id found",
    "Node does not have a layout object",
    "Node is detached from document",
    "Node is not an Element",
    "Node with given id does not belong to the document",
    "Not allowed",
    "Not attached to an active page",
    "Object id doesn't reference a Node",
    "Session with given id not found.",
    "Target crashed",
    "The debugger was detached from the tab",
    "Unable to capture screenshot",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CdpError {
    code: i64,
    message: String,
}

impl CdpError {
    /// Chrome looks the named node up before it does anything, so nothing ran.
    pub(super) fn is_about_a_missing_node(&self) -> bool {
        matches!(
            self.message.as_str(),
            "No node with given id found"
                | "Could not find node with given id"
                | "Node with given id does not belong to the document"
                | "Node is detached from document"
        )
    }
}

/// The detail for a command the extension sent on its own, such as one that
/// sets up the navigation guard, from what the refusal says about it.
pub(super) fn command_error(error: &Value) -> Option<Value> {
    let method = error["method"].as_str().filter(|method| {
        method.len() <= 64
            && method
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.')
    })?;
    Some(cdp_error_detail(
        method,
        CdpError {
            code: error["code"].as_i64()?,
            message: error["message"].as_str()?.to_owned(),
        },
    ))
}

/// Which command Chrome rejected, with its error code and, if it is a known
/// one, its message. The reply's text puts the command's name before the
/// message, so an unknown message leaves the name and the code. The detail is
/// part of the reply only: the journal records the outcome, not this detail.
pub(super) fn cdp_error_detail(method: &str, error: CdpError) -> Value {
    let known = KNOWN_MESSAGES.contains(&error.message.as_str())
        || error.message == format!("'{method}' wasn't found");
    let message = if known {
        error.message
    } else {
        format!("error {}", error.code)
    };
    json!({"method":method, "code":error.code, "message":message})
}
