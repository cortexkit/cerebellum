//! Names and refusal replies shared by ability calls and their settings handlers.

use cerebellum_permissions::ability_grants::card_picks::PickError;
use serde_json::{json, Value};

use crate::ability_catalog::{lookup::ResolutionError, wording::refusal_text};

pub const ABILITY_USE: &str = "ability_use";
pub const ABILITY_USE_CAPABILITY: &str = "ability.use/v1";

/// Other tools keep their plain bodies even on routes that read tool.result/v1.
pub(crate) fn answers_in_declared_format(name: &str) -> bool {
    use cerebellum_browser::browser_tool_schema::BROWSER_USE;
    use cerebellum_core::reply_notes::COMPUTER_USE;
    matches!(name, BROWSER_USE | COMPUTER_USE | ABILITY_USE)
}

pub(crate) const CHOICES: &str = "ability_access.choices";
pub(crate) const GRANT: &str = "ability_access.grant";
pub(crate) const REVOKE: &str = "ability_access.revoke";
pub(crate) const GET: &str = "ability_access.get";
pub(crate) const LIST: &str = "ability_access.list";
/// Guides for the abilities turned on for one agent, for prefrontal's knowhow.
pub(crate) const GUIDES: &str = "ability_access.guides";
/// The automations whose abilities are on, for every agent on this computer.
pub(crate) const AUTOMATIONS: &str = "ability_access.automations";

pub(crate) fn pick_refusal(error: PickError) -> Option<Value> {
    let mut reply = refusal(error.code()?);
    if let Some(remedy) = error.remedy() {
        reply["remedy"] = json!(remedy);
    }
    if let PickError::StoreUnavailable { token, reason } = error {
        reply["detail"] = json!({"token": token, "reason": reason});
    }
    Some(reply)
}

pub(crate) fn resolution_reply(error: ResolutionError) -> Value {
    match error {
        ResolutionError::Applied(crate::ability_catalog::reconcile::SelectionError::Checking) => {
            json!({
                "outcome": "unavailable",
                "remedy": "The list of installed abilities is being checked. Try again in a minute.",
            })
        }
        ResolutionError::Applied(error) => catalog_refusal(error.code()),
        #[cfg(feature = "test-support")]
        ResolutionError::Local(error) => json!({"outcome": error.code(), "detail": {
            "field": error.field, "reason": error.reason.as_str(),
        }}),
    }
}

pub(crate) fn catalog_refusal(code: &str) -> Value {
    refusal_text(code).map_or_else(
        || refusal(code),
        |text| json!({"outcome": code, "message": text.message, "remedy": text.remedy}),
    )
}

pub(crate) fn refusal(outcome: &str) -> Value {
    json!({"outcome": outcome})
}
