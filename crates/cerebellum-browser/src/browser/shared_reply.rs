/// Every name `classification_changed` can report in `detail.changed_fields`.
/// The result schema closes the field over this set, so a renamed or added
/// record field that isn't listed here is withheld rather than sent.
pub(crate) const CLASSIFICATION_FIELD_NAMES: &[&str] = &[
    "schema",
    "node_identity",
    "activation_target_identity",
    "document_epoch",
    "target_kind",
    "effective_input_type",
    "activation_invokes_form_submit",
    "form_owner",
    "current_top_level_origin",
    "activation_destination_origin",
    "target_autocomplete_tokens",
    "target_password",
    "associated_form_controls",
    "required_tier",
    "credential",
    "financial",
];

/// For a call that ended before the reply about its sent action arrived.
#[doc(hidden)]
pub const UNKNOWN_DISPATCH_REMEDY: &str =
    "The action may already have taken effect, so don't repeat it. Take a snapshot to see what happened.";
#[doc(hidden)]
pub const BROWSER_ENDED: &str = "The browser ended by itself before it was ready.";

pub fn invalid_request(field: &str, reason_code: &str) -> serde_json::Value {
    serde_json::json!({
        "outcome": "invalid_request",
        "detail": {
            "field": field,
            "reason_code": reason_code,
        },
    })
}
