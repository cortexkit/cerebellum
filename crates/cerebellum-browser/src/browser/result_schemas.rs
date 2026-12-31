use std::{collections::BTreeMap, sync::OnceLock};

use cerebellum_core::runtime::result_schema::CapabilityResultValidationError;
use serde_json::{json, Value};

use super::{
    browser_tool_definitions_with, collect_result_violations, validate_runtime_result_schema,
    validate_user_browser_result, BrowserToolDefinition,
};

type SchemaTable = Result<BTreeMap<String, Value>, CapabilityResultValidationError>;

#[doc(hidden)]
pub struct ResultSchemas {
    additional: fn() -> Vec<BrowserToolDefinition>,
    table: OnceLock<SchemaTable>,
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
        let table = self
            .table
            .get_or_init(|| parse_table((self.additional)()))
            .as_ref()
            .map_err(Clone::clone)?;
        let schema = table.get(capability_id).ok_or_else(|| {
            CapabilityResultValidationError::UnknownCapability(capability_id.to_string())
        })?;
        if result.get("browser") == Some(&json!("user")) {
            return validate_user_browser_result(capability_id, result);
        }
        let mut violations = Vec::new();
        collect_result_violations(schema, result, "$", &mut violations);
        violations.sort();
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

fn parse_table(additional: Vec<BrowserToolDefinition>) -> SchemaTable {
    let mut table = BTreeMap::new();
    for definition in browser_tool_definitions_with(additional) {
        validate_runtime_result_schema(
            &definition.result_schema,
            &format!("{}.result_schema", definition.name),
        )?;
        if table
            .insert(definition.name.to_string(), definition.result_schema)
            .is_some()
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
        parse_table(vec![duplicate]),
        Err(CapabilityResultValidationError::MalformedArtifact(format!(
            "duplicate result schema for {name}"
        )))
    );
}
