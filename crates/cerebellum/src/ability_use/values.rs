use cerebellum_ability::{package::Package, schema::SchemaValidationError, Token, ValidationError};
use serde_json::{json, Value};
use tokio::time::Instant;

use super::{refusal, Failure};
use crate::ability::StoreCall;

pub(super) struct Arguments<'a> {
    pub ability: &'a str,
    pub action: &'a str,
    pub input: &'a Value,
}

impl<'a> Arguments<'a> {
    pub(super) fn parse(value: Option<&'a Value>) -> Result<Self, Failure> {
        let invalid = |field: &str, reason: &str| {
            Failure::Reply(
                json!({"outcome": "invalid_request", "context": null, "session": null,
                "detail": {"field": field, "reason_code": reason}}),
            )
        };
        let args = value
            .ok_or_else(|| invalid("arguments", "missing_field"))?
            .as_object()
            .ok_or_else(|| invalid("arguments", "wrong_type"))?;
        if let Some(field) = args
            .keys()
            .find(|field| !matches!(field.as_str(), "ability" | "action" | "input"))
        {
            return Err(invalid(field, "unknown_field"));
        }
        let member = |key| args.get(key).ok_or_else(|| invalid(key, "missing_field"));
        let string = |key| {
            member(key)?
                .as_str()
                .ok_or_else(|| invalid(key, "wrong_type"))
        };
        Ok(Self {
            ability: string("ability")?,
            action: string("action")?,
            input: member("input")?,
        })
    }
}

pub(super) enum PreparedInput<'a> {
    Native(StoreCall<'a>),
    Packaged { input: Value, module: &'a [u8] },
}

pub(super) fn check_deadline(deadline: Option<Instant>) -> Result<(), Failure> {
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Err(refusal("ability_deadline"));
    }
    Ok(())
}

pub(super) fn prepare<'a>(
    package: &'a Package,
    operation: &'a Value,
    input: &Value,
    deadline: Option<Instant>,
) -> Result<PreparedInput<'a>, Failure> {
    let action = operation["name"]
        .as_str()
        .expect("validated operation name");
    let declaration = &operation["input"];
    let invalid = |error: ValidationError| {
        Failure::Reply(json!({
            "outcome": "ability_input_invalid", "detail": {"schema": "input", "input_schema": declaration,
                "field": error.field, "problem": error.problem},
        }))
    };
    check_deadline(deadline)?;
    package
        .operation_schemas(action)
        .expect("validated schemas")
        .input()
        .validate(input, deadline.map(Instant::into_std))
        .map_err(|error| schema_failure(error, invalid))?;
    let prepared = if let Some(module) = package.module_bytes() {
        PreparedInput::Packaged {
            input: prepare_packaged(declaration, input).map_err(invalid)?,
            module,
        }
    } else {
        let token = package.manifest()["reach"]["stores"][0]
            .as_str()
            .and_then(Token::parse)
            .expect("native token from built-in name");
        PreparedInput::Native(
            StoreCall::prepare(token, action, input, None).map_err(|(_, error)| invalid(error))?,
        )
    };
    check_deadline(deadline)?;
    Ok(prepared)
}

pub(super) fn prepare_packaged(
    declaration: &Value,
    input: &Value,
) -> Result<Value, ValidationError> {
    let mut input = input.clone();
    if let Some(properties) = declaration["properties"].as_object() {
        let object = input.as_object_mut().expect("validated input object");
        for (key, schema) in properties {
            if let Some(default) = schema.get("default") {
                object.entry(key.clone()).or_insert_with(|| default.clone());
            }
        }
    }
    // Only built-in schemas can declare this limit today: the package loader
    // rejects the keyword. Check it here for when the package format allows it.
    if let Some(max) = declaration["x-maxWindowMs"].as_i64() {
        let window = input["from_ms"]
            .as_i64()
            .zip(input["to_ms"].as_i64())
            .map(|(from, to)| i128::from(to) - i128::from(from));
        if window.is_none_or(|window| window <= 0 || window > i128::from(max)) {
            return Err(ValidationError {
                field: "from_ms/to_ms".into(),
                problem: "window must be positive and within x-maxWindowMs",
            });
        }
    }
    Ok(input)
}

pub(super) fn check_output(
    package: &Package,
    action: &str,
    output: &Value,
    deadline: Option<Instant>,
) -> Result<(), Failure> {
    check_deadline(deadline)?;
    package
        .operation_schemas(action)
        .expect("validated schemas")
        .output()
        .validate(output, deadline.map(Instant::into_std))
        .map_err(|error| {
            schema_failure(error, |error| {
                Failure::Reply(json!({
                    "outcome": "ability_output_invalid", "detail": {"schema": "output",
                        "field": error.field, "problem": error.problem},
                }))
            })
        })
}

fn schema_failure(
    error: SchemaValidationError,
    invalid: impl FnOnce(ValidationError) -> Failure,
) -> Failure {
    match error {
        SchemaValidationError::Deadline => refusal("ability_deadline"),
        SchemaValidationError::Shape(error) => invalid(error),
    }
}

#[cfg(test)]
pub(super) struct GuestError {
    pub code: String,
    pub message: String,
}

pub(super) fn packaged_refusal(_module: &[u8]) -> &'static str {
    #[cfg(feature = "test-support")]
    if cerebellum_ability_host::Module::load(_module).is_err() {
        return "ability_module_invalid";
    }
    "ability_unavailable"
}

#[cfg(test)]
pub(super) fn guest_failed(error: GuestError) -> Failure {
    let cap = |text: String| text.chars().take(256).collect::<String>();
    Failure::Reply(json!({"outcome": "ability_failed", "detail": {
        "code": cap(error.code), "message": cap(error.message),
    }}))
}
