use serde_json::{json, Value};

/// Fixed by the stop reply contract. The model-facing text is rendered separately.
pub const STOPPED_DISPATCH_REMEDY: &str = "read the state before retrying";

pub fn unknown_dispatch_reply(reason: Option<&str>, step: &str, release: bool) -> Value {
    let mut body = json!({"outcome":"dispatch_outcome_unknown",
        "effect_status":"effect_indeterminate", "detail":{
            "dispatched":true, "step":step,
            "held_state":if release { "unknown" } else { "none_held" }},
        "remedy":STOPPED_DISPATCH_REMEDY});
    if let Some(reason) = reason {
        body["detail"]["reason"] = json!(reason);
    }
    body
}

#[cfg(any(windows, test, desktop_fixtures))]
pub fn uncertain_open_app_reply(mut reply: Value) -> Value {
    reply["remedy"] = Value::String(
        "The initial thread may have run; read the current application state.".into(),
    );
    reply
}

#[cfg(any(windows, test, desktop_fixtures))]
pub fn unknown_open_app_dispatch_reply() -> Value {
    uncertain_open_app_reply(unknown_dispatch_reply(None, "dispatch", false))
}
