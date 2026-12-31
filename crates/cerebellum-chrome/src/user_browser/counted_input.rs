//! What the extension counted as the person's input in a tab, as a closed code,
//! and where it goes: into the reply's `detail` and the activity log.

use serde_json::{json, Value};

use super::read_again;
use cerebellum_core::activity::{Code, Detail};
use cerebellum_core::refusal_text;

/// The trusted page events the extension's observer (`extension/sentinel.js`)
/// counts as a person's input. A cause code names one of these.
pub(super) const OBSERVED_INPUT_EVENTS: [&str; 14] = [
    "pointerdown",
    "pointerup",
    "mousedown",
    "mouseup",
    "click",
    "dblclick",
    "keydown",
    "keypress",
    "keyup",
    "beforeinput",
    "input",
    "wheel",
    "touchstart",
    "touchend",
];

/// The extension's code for why a tab's interaction epoch last moved, kept
/// only when it is in the extension's closed vocabulary:
/// `input.<event>.<main|subframe>` for a person's input event in the main
/// frame or a child frame, or `navigation.main` for a main-frame navigation
/// the agent did not start. `navigation.subframe` is also accepted, though
/// the extension no longer counts child-frame navigations. Any other string
/// becomes `unrecognized`, so no page-supplied text can reach a reply.
pub(super) fn recognized_cause(code: Option<String>) -> Option<String> {
    let code = code?;
    let known = match code.split('.').collect::<Vec<_>>().as_slice() {
        ["input", event, "main" | "subframe"] => OBSERVED_INPUT_EVENTS.contains(event),
        ["navigation", "main" | "subframe"] => true,
        _ => false,
    };
    Some(if known { code } else { "unrecognized".into() })
}

/// [`read_again`] when the tab's interaction epoch moved since the read,
/// naming in `detail` the extension's code for the last thing that moved it
/// (`unknown` when the extension gave none).
pub(super) fn epoch_moved(input_dispatched: bool, cause: Option<&str>) -> Value {
    let mut reply = read_again(input_dispatched);
    reply["detail"] = json!({"check":"interaction_epoch","cause":cause.unwrap_or("unknown")});
    reply
}

/// The same `detail` for a refusal by the extension itself, which finds most of
/// these. An extension before revision 43 doesn't say the cause.
pub(super) fn note(reply: &mut Value, refused: &Value) {
    if reply["reason"] != "interaction_epoch_changed" {
        return;
    }
    let code = refused["interaction_cause"].as_str().map(str::to_owned);
    if let Some(cause) = recognized_cause(code) {
        reply["detail"] = json!({"check":"interaction_epoch","cause":cause});
    }
}

/// Keep only listed refusal reasons and trusted input event codes in the log.
pub(super) fn ending_details(reply: &Value) -> impl Iterator<Item = Detail> {
    let detail = &reply["detail"];
    let reason = reply["reason"]
        .as_str()
        .filter(|reason| refusal_text::for_code(reason).is_some())
        .map(|code| {
            let code = if code == "cancelled"
                && cerebellum_permissions::cingulate_client::desk::program::person_stopped()
            {
                "person_stopped"
            } else {
                code
            };
            Detail::Reason(Code::new(code))
        });
    let cause = detail["cause"]
        .as_str()
        .filter(|_| detail["check"] == "interaction_epoch")
        .and_then(|code| match code {
            "unknown" | "unrecognized" => Some(code.to_owned()),
            _ => recognized_cause(Some(code.to_owned())),
        })
        .map(|code| Detail::Cause(Code::new(&code)));
    [reason, cause].into_iter().flatten()
}
