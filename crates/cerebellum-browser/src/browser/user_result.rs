use std::sync::OnceLock;

use cerebellum_core::runtime::result_schema::{
    validate_runtime_result_schema, CompiledResultSchema, ResultSchemaDialect,
};

use super::*;

#[derive(Clone, Copy)]
pub(super) enum ReplyShape {
    Ordinary,
    RevokeAccess,
    Handoff,
    WithStateReport,
    PressKey,
    ClickPoint,
}

impl ReplyShape {
    pub(super) fn for_action(action: &str) -> Self {
        match action {
            "revoke_access" | super::operations::REVOKE_ACCESS => Self::RevokeAccess,
            "present" | "resume" => Self::Handoff,
            "click" | "type" => Self::WithStateReport,
            "press_key" => Self::PressKey,
            "click_point" => Self::ClickPoint,
            _ => Self::Ordinary,
        }
    }

    fn compiled(self) -> Result<&'static CompiledResultSchema, CapabilityResultValidationError> {
        // Cache by shape, not action: many actions have identical schemas, and
        // callers of the checker can pass arbitrary action names.
        type CachedSchema = OnceLock<Result<CompiledResultSchema, CapabilityResultValidationError>>;
        static ORDINARY: CachedSchema = OnceLock::new();
        static REVOKE_ACCESS: CachedSchema = OnceLock::new();
        static HANDOFF: CachedSchema = OnceLock::new();
        static WITH_STATE_REPORT: CachedSchema = OnceLock::new();
        static PRESS_KEY: CachedSchema = OnceLock::new();
        static CLICK_POINT: CachedSchema = OnceLock::new();
        let cache = match self {
            Self::Ordinary => &ORDINARY,
            Self::RevokeAccess => &REVOKE_ACCESS,
            Self::Handoff => &HANDOFF,
            Self::WithStateReport => &WITH_STATE_REPORT,
            Self::PressKey => &PRESS_KEY,
            Self::ClickPoint => &CLICK_POINT,
        };
        cache
            .get_or_init(|| {
                validate_runtime_result_schema(
                    &super::user_browser_schema(self),
                    "browser:user.result_schema",
                    ResultSchemaDialect::Browser,
                )
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

/// Replies from the extension describe a tab in the person's Chrome, not a
/// browser the agent launched. Validate their fields and outcomes separately
/// so adding a user-browser reply does not change `browser:own` replies.
#[doc(hidden)]
pub fn validate_user_browser_result(
    action: &str,
    result: &Value,
) -> Result<(), CapabilityResultValidationError> {
    let violations = ReplyShape::for_action(action)
        .compiled()?
        .violations(result);
    if violations.is_empty() {
        Ok(())
    } else {
        Err(CapabilityResultValidationError::ReplyViolations {
            capability_id: format!("browser:user:{action}"),
            violations,
        })
    }
}

pub(super) fn add_page_and_handoff(schema: &mut Value, shape: ReplyShape) {
    if !matches!(shape, ReplyShape::RevokeAccess) {
        schema["properties"]["needs_person"] = closed_object(
            json!({"kind":enum_schema(&["sign_in","confirm"]),"site":string_schema()}),
            &["kind", "site"],
        );
        schema["properties"]["expires_in_ms"] = integer_schema();
    }
    schema["properties"]["read_page"] = schema.clone();
    if !matches!(shape, ReplyShape::RevokeAccess) {
        // Embedded pages the navigation guard left out, by site.
        schema["properties"]["embedded_blocked"] = json!({"type":"array","items":string_schema()});
        schema["properties"]["embedded_blocked_more"] = integer_schema();
    }
    if matches!(shape, ReplyShape::Handoff) {
        schema["properties"]["outcome"]["enum"]
            .as_array_mut()
            .expect("outcome enum")
            .extend(
                [
                    "presented",
                    "resumed",
                    "handoff_open",
                    "no_handoff",
                    "present_failed",
                ]
                .map(|outcome| json!(outcome)),
            );
        schema["properties"]["handoff"] = enum_schema(&["closed_by_caller"]);
    }
}

#[test]
fn user_reply_schemas_preserve_each_action_shape() {
    for (action, reply) in [
        ("navigate", json!({"browser":"user", "outcome":"ok"})),
        (
            "revoke_access",
            json!({"browser":"user", "outcome":"revoked", "revoked":1}),
        ),
        ("resume", json!({"browser":"user", "outcome":"resumed"})),
        (
            "type",
            json!({"browser":"user", "outcome":"ok", "state_report":"diff"}),
        ),
        (
            "press_key",
            json!({"browser":"user", "outcome":"ok", "page_changed":true}),
        ),
        (
            "click_point",
            json!({"browser":"user", "outcome":"not_started", "input_dispatched":false,
            "detail":{"consent":"approved", "ask_id":"invented"}}),
        ),
    ] {
        validate_user_browser_result(action, &reply).unwrap();
    }
    let press_key = json!({"browser":"user", "outcome":"ok", "page_changed":true});
    assert_eq!(
        validate_user_browser_result("click", &press_key)
            .unwrap_err()
            .to_string(),
        r#"ReplyViolations { capability_id: "browser:user:click", violations: [UndeclaredProperty { path: "$.page_changed" }] }"#,
    );
}
