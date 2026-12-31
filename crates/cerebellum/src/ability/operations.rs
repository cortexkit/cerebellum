//! Names and refusal replies shared by ability calls and their settings handlers.

use cerebellum_permissions::ability_grants::card_picks::PickError;
use serde_json::{json, Value};

pub(crate) use cerebellum_permissions::ability_catalog::{
    reconcile::resolve::resolution_reply, wording::catalog_refusal,
};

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

pub(crate) fn refusal(outcome: &str) -> Value {
    json!({"outcome": outcome})
}
