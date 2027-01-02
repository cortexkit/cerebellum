use std::{collections::BTreeMap, sync::OnceLock};

use cerebellum_core::runtime::result_schema::{
    validate_runtime_result_schema, CapabilityResultValidationError, CompiledResultSchema,
    ResultSchemaDialect,
};
use serde_json::Value;

use super::{
    browser_tool_definitions, validate_user_browser_result, with_bounded_call_results,
    BrowserToolDefinition,
};

type SchemaTable = BTreeMap<&'static str, CompiledResultSchema>;
type LoadedTable = Result<SchemaTable, CapabilityResultValidationError>;

static STOCK_SCHEMAS: OnceLock<LoadedTable> = OnceLock::new();

fn stock_schemas() -> Result<&'static SchemaTable, CapabilityResultValidationError> {
    STOCK_SCHEMAS
        .get_or_init(|| parse_table(browser_tool_definitions(), None))
        .as_ref()
        .map_err(Clone::clone)
}

#[doc(hidden)]
pub struct ResultSchemas {
    additional: fn() -> Vec<BrowserToolDefinition>,
    table: OnceLock<LoadedTable>,
}

impl ResultSchemas {
    #[doc(hidden)]
    pub const fn new(additional: fn() -> Vec<BrowserToolDefinition>) -> Self {
        Self {
            additional,
            table: OnceLock::new(),
        }
    }

    pub(super) fn validate(
        &self,
        capability_id: &str,
        result: &Value,
    ) -> Result<(), CapabilityResultValidationError> {
        let stock = stock_schemas()?;
        // A module may add result schemas, but the stock browser table is shared.
        let additional = self
            .table
            .get_or_init(|| parse_table((self.additional)(), Some(stock)))
            .as_ref()
            .map_err(Clone::clone)?;
        let schema = stock
            .get(capability_id)
            .or_else(|| additional.get(capability_id))
            .ok_or_else(|| {
                CapabilityResultValidationError::UnknownCapability(capability_id.to_string())
            })?;
        if result.get("browser").and_then(Value::as_str) == Some("user") {
            return validate_user_browser_result(capability_id, result);
        }
        let violations = schema.violations(result);
        if violations.is_empty() {
            Ok(())
        } else {
            Err(CapabilityResultValidationError::ReplyViolations {
                capability_id: capability_id.to_string(),
                violations,
            })
        }
    }
}

pub(super) static BROWSER_SCHEMAS: ResultSchemas = ResultSchemas::new(Vec::new);

fn parse_table(
    definitions: Vec<BrowserToolDefinition>,
    stock: Option<&SchemaTable>,
) -> LoadedTable {
    let mut table = BTreeMap::new();
    for definition in definitions {
        let schema = if stock.is_some() {
            with_bounded_call_results(definition.result_schema)
        } else {
            definition.result_schema
        };
        let compiled = validate_runtime_result_schema(
            &schema,
            &format!("{}.result_schema", definition.name),
            ResultSchemaDialect::Browser,
        )?;
        if stock.is_some_and(|table| table.contains_key(definition.name))
            || table.insert(definition.name, compiled).is_some()
        {
            return Err(CapabilityResultValidationError::MalformedArtifact(format!(
                "duplicate result schema for {}",
                definition.name
            )));
        }
    }
    Ok(table)
}

#[test]
fn additional_rows_cannot_replace_a_browser_schema() {
    let duplicate = super::browser_tool_definitions().remove(0);
    let name = duplicate.name;
    assert_eq!(
        parse_table(vec![duplicate], Some(stock_schemas().unwrap())).unwrap_err(),
        CapabilityResultValidationError::MalformedArtifact(format!(
            "duplicate result schema for {name}"
        ))
    );
}

#[test]
fn navigate_result_schema_preserves_violation_text_and_order() {
    use serde_json::json;

    let ordinary = json!({
        "outcome":"ok", "url_final":null, "origins":["https://example.test"],
        "context":{"profile_uuid":null, "profile_name":"invented",
                   "session_kind_effective":"primary", "profile_disposition":"durable"}
    });
    let terminal = json!({
        "outcome":"action_deadline_exceeded", "detail":{"dispatched":false,"step":"admission"}
    });
    for reply in [&ordinary, &terminal] {
        super::validate_browser_result("browser.navigate", reply).unwrap();
    }

    let mut broken = ordinary;
    broken["url_final"] = json!(false);
    broken["origins"][0] = json!(27);
    broken["context"]
        .as_object_mut()
        .unwrap()
        .remove("profile_uuid");
    broken["context"]["unexpected"] = json!(true);
    broken["outcome"] = json!("invented");
    assert_eq!(
        super::validate_browser_result("browser.navigate", &broken)
            .unwrap_err()
            .to_string(),
        r#"ReplyViolations { capability_id: "browser.navigate", violations: [ExpectedType { path: "$.origins[0]", expected: "string" }, ExpectedType { path: "$.url_final", expected: "null|string" }, MissingRequiredProperty { path: "$.context", property: "profile_uuid" }, UndeclaredProperty { path: "$.context.unexpected" }, EnumMismatch { path: "$.outcome" }] }"#,
    );
    let mut broken_terminal = terminal;
    broken_terminal["detail"]["step"] = json!("invented");
    assert_eq!(
        super::validate_browser_result("browser.navigate", &broken_terminal)
            .unwrap_err()
            .to_string(),
        r#"ReplyViolations { capability_id: "browser.navigate", violations: [EnumMismatch { path: "$.detail.step" }] }"#,
    );
    assert_eq!(
        super::validate_browser_result("browser.navigate", &json!({"outcome":"invented"}))
            .unwrap_err()
            .to_string(),
        r#"ReplyViolations { capability_id: "browser.navigate", violations: [MissingRequiredProperty { path: "$", property: "context" }, EnumMismatch { path: "$.outcome" }] }"#,
    );
}
