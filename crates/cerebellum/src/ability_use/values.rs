use cerebellum_ability::{
    app_command::{self, raw, AppCommand, CommandArgs, CommandError},
    package::{CheckedCommand, Package},
    schema::SchemaValidationError,
    Token, ValidationError,
};
use serde_json::{json, Value};
use tokio::time::Instant;

use super::{refusal, Failure};
use crate::{ability::StoreCall, mail_address::reads};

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
    Packaged {
        input: Value,
        module: &'a [u8],
    },
    HostCommand(&'a CheckedCommand, CommandArgs),
    MailAddress(reads::Request),
    #[cfg(mail_address_reviewed)]
    MailReply {
        id: String,
        text: String,
    },
}

/// The one operation of Mail to one address that acts.
pub(super) const REPLY: &str = "messages.reply";

fn command_invalid_reply(error: &CommandError) -> Value {
    json!({
        "outcome": "ability_input_invalid",
        "detail": {"field": error.field, "reason_code": error.reason.as_str()},
    })
}

/// The input of a reply. `input` was read from `original`, which must not name
/// anything twice.
pub(super) fn prepare_reply<'a>(
    package: &'a Package,
    operation: &'a Value,
    input: &Value,
    original: &[u8],
    key: Option<&str>,
    deadline: Option<Instant>,
) -> Result<PreparedInput<'a>, Failure> {
    check_deadline(deadline)?;
    if key.is_none() {
        return Err(refusal("call_key_required"));
    }
    raw::unique_all_levels(original)
        .map_err(|error| Failure::Reply(command_invalid_reply(&error)))?;
    let prepared = prepare(package, operation, input, deadline)?;
    #[cfg(mail_address_reviewed)]
    if let PreparedInput::MailReply { text, .. } = &prepared {
        app_command::check_body(text).map_err(|reason| {
            Failure::Reply(command_invalid_reply(&CommandError {
                field: "/text".into(),
                reason,
            }))
        })?;
    }
    Ok(prepared)
}

pub(super) fn prepare_host_command<'a>(
    command: &'a CheckedCommand,
    original: &[u8],
    key: Option<&str>,
    deadline: Option<Instant>,
) -> Result<PreparedInput<'a>, Failure> {
    let invalid = |error: CommandError| {
        let mut reply = command_invalid_reply(&error);
        if let Some(hint) = command.command().input_hint(&error.field) {
            reply["message"] = json!(hint);
        }
        Failure::Reply(reply)
    };
    check_deadline(deadline)?;
    if command.command() == AppCommand::MailSend && key.is_none() {
        return Err(refusal("call_key_required"));
    }
    raw::unique_all_levels(original).map_err(invalid)?;
    let input = raw::input_span(original)
        .map_err(invalid)?
        .ok_or_else(|| refusal("internal_error"))?;
    // The registry decoder checks the size of the original token before decoding it.
    let args = app_command::decode(command.command(), input).map_err(invalid)?;
    let decoded_at = Instant::now();
    #[cfg(test)]
    let decoded_at = super::HOST_DECODED_AT
        .try_with(|instant| *instant)
        .unwrap_or(decoded_at);
    check_deadline_at(deadline, decoded_at)?;
    Ok(PreparedInput::HostCommand(command, args))
}

pub(super) fn check_deadline(deadline: Option<Instant>) -> Result<(), Failure> {
    check_deadline_at(deadline, Instant::now())
}

fn check_deadline_at(deadline: Option<Instant>, now: Instant) -> Result<(), Failure> {
    if deadline.is_some_and(|end| now >= end) {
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
    } else if package.manifest()["reach"]["mail_address"] == true {
        let input = prepare_packaged(declaration, input).map_err(invalid)?;
        prepare_mail_address(action, &input).ok_or_else(|| refusal("internal_error"))?
    } else {
        let token = package.manifest()["reach"]["stores"][0]
            .as_str()
            .and_then(Token::parse)
            .ok_or_else(|| refusal("internal_error"))?;
        PreparedInput::Native(
            StoreCall::prepare(token, action, input, None).map_err(|(_, error)| invalid(error))?,
        )
    };
    check_deadline(deadline)?;
    Ok(prepared)
}

fn prepare_mail_address<'a>(action: &str, input: &Value) -> Option<PreparedInput<'a>> {
    #[cfg(mail_address_reviewed)]
    if action == REPLY {
        let text = |member: &str| Some(input[member].as_str()?.to_owned());
        return Some(PreparedInput::MailReply {
            id: text("id")?,
            text: text("text")?,
        });
    }
    reads::Request::from_checked(action, input).map(PreparedInput::MailAddress)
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
