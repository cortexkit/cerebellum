//! Request schema shared by the advertised flat tool and the person's Chrome.

use serde_json::{json, Map, Value};

pub const BROWSER_USE: &str = "browser_use";
pub fn browser_action_schema(action: &str) -> Option<Map<String, Value>> {
    let capability = browser_capability(action)?;
    let schema = if matches!(action, "launch" | "status" | "open_tab") {
        json!({"type":"object","properties":{},"additionalProperties":false})
    } else if matches!(action, "claim_tab" | "release_tab") {
        json!({"type":"object","properties":{"tab":{"type":"string","minLength":1}},"additionalProperties":false})
    } else if action == "close" {
        json!({"type":"object","properties":{"browser_session_id":{"type":"string","minLength":1}},"required":["browser_session_id"],"additionalProperties":false})
    } else if action == "press_key" {
        json!({"properties":{"ref":{"type":"string"},"snapshot_id":{"type":"string"},"key":crate::browser::keys::Key::schema()}})
    } else if action == FILL_LOGIN_ACTION {
        fill_login_request_schema()
    } else {
        crate::browser::tool_definitions()
            .into_iter()
            .find(|(name, _, _)| *name == capability)?
            .2
    };
    schema["properties"].as_object().cloned()
}

/// The flat action that fills a saved login into the agent's own browser.
///
/// `browser.fill_login` is not among the granular browser tools the manifest
/// advertises, so no admitted list names it. It is offered only when `type`,
/// which writes into the same own-browser form fields, is admitted and the
/// production switch [`crate::browser::fill::FILL_LOGIN_ENABLED`] is on. It
/// has no budget row of its own in `budgets::BROWSER_ACTIONS`, so it is kept
/// out of `BROWSER_CAPABILITY_ACTIONS`.
pub const FILL_LOGIN_ACTION: &str = "fill_login";

/// What the flat `fill_login` action accepts: the fields
/// `browser.fill_login` parses, each described for a model choosing among
/// actions. The password value never appears in a request; the agent names the
/// saved login and the snapshot refs of the form's fields.
fn fill_login_request_schema() -> Value {
    json!({
        "type":"object",
        "properties":{
            "secret":{"type":"string","minLength":1,"maxLength":256,"description":"Name of the saved login in the person's vault."},
            "username_ref":{"type":"string","description":"Ref of the username or email field."},
            "password_ref":{"type":"string","description":"Ref of the password field."},
            "otp_ref":{"type":"string","description":"Ref of the one-time-code field, if the form has one."},
            "snapshot_id":{"type":"string"}
        },
        "required":["secret","username_ref","password_ref"],
        "additionalProperties":false
    })
}

/// The fields a flat `browser_use` action requires, in the flat tool's own
/// terms: `click_point` takes one `point` where its capability takes `x_px`
/// and `y_px`.
pub fn browser_required_fields(action: &str) -> &'static [&'static str] {
    match action {
        "claim_tab" | "release_tab" => &["tab"],
        "close" => &["browser_session_id"],
        "navigate" => &["url", "intent", "severity"],
        "click" => &["ref", "snapshot_id", "intent", "severity"],
        "type" => &["ref", "text"],
        "press_key" => &["ref", "key", "snapshot_id"],
        FILL_LOGIN_ACTION => &["secret", "username_ref", "password_ref"],
        "click_point" => &[
            "point",
            "snapshot_id",
            "image_width_px",
            "image_height_px",
            "intent",
            "severity",
        ],
        "open_grant" => &["origins", "hazards"],
        "present" | "import_login" => &["origin"],
        "capture_login" => &["credential_domain", "account", "fetch_url", "login_url"],
        _ => &[],
    }
}

pub fn browser_capability(action: &str) -> Option<&'static str> {
    Some(match action {
        "launch" | "open_tab" | "claim_tab" => crate::browser_session::BROWSER_LAUNCH,
        "status" => crate::browser_session::BROWSER_STATUS,
        "close" | "release_tab" => crate::browser_session::BROWSER_CLOSE,
        "navigate" => crate::browser::NAVIGATE,
        "snapshot" => crate::browser::SNAPSHOT,
        "screenshot" => crate::browser::SCREENSHOT,
        "scroll" => crate::browser::SCROLL,
        "click" | "press_key" => crate::browser::CLICK,
        "type" => crate::browser::TYPE,
        "click_point" => crate::browser::CLICK_POINT,
        FILL_LOGIN_ACTION => crate::browser::fill::FILL_LOGIN,
        _ => return None,
    })
}
