//! Check the schema subset emitted by `crate::flat_tools`. The live action
//! parsers still own action-specific requirements and authorization.

use serde_json::{Map, Value};

pub(super) struct Failure {
    pub(super) field: String,
    pub(super) reason_code: &'static str,
}

impl Failure {
    fn new(reason_code: &'static str) -> Self {
        Self {
            field: String::new(),
            reason_code,
        }
    }

    fn at(mut self, member: impl std::fmt::Display) -> Self {
        self.field = format!(".{member}{}", self.field);
        self
    }
}

pub(super) fn check_arguments(arguments: Option<&Value>, schema: &Value) -> Result<(), Failure> {
    let empty = Value::Object(Map::new());
    let arguments = arguments.unwrap_or(&empty);
    let result = if arguments.is_object() {
        check(arguments, schema, true)
    } else {
        Err(Failure::new("wrong_type"))
    };
    result.map_err(|mut failure| {
        failure.field.insert_str(0, "arguments");
        failure
    })
}

pub(crate) fn matches_schema(value: &Value, schema: &Value) -> bool {
    // User-browser validation predates uniqueItems and keeps that acceptance.
    check(value, schema, false).is_ok()
}

fn alternatives(schema: &Value) -> Option<&[Value]> {
    schema
        .get("anyOf")
        .or_else(|| schema.get("oneOf"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
}

fn accepts_type(value: &Value, schema: &Value) -> bool {
    if let Some(options) = alternatives(schema) {
        return options.iter().any(|option| accepts_type(value, option));
    }
    match schema["type"].as_str() {
        Some("string") => value.is_string(),
        Some("boolean") => value.is_boolean(),
        Some("integer") => (value.is_i64() || value.is_u64()) && value.as_f64().is_some(),
        Some("number") => value.as_f64().is_some(),
        Some("array") => value.is_array(),
        Some("object") => value.is_object(),
        Some("null") => value.is_null(),
        _ => false,
    }
}

fn check(value: &Value, schema: &Value, precheck: bool) -> Result<(), Failure> {
    if let Some(options) = alternatives(schema) {
        let mut first_failure = None;
        for option in options {
            if !accepts_type(value, option) {
                continue;
            }
            match check(value, option, precheck) {
                Ok(()) => return Ok(()),
                Err(failure) => {
                    first_failure.get_or_insert(failure);
                }
            }
        }
        return Err(first_failure.unwrap_or_else(|| Failure::new("wrong_type")));
    }
    if !accepts_type(value, schema) {
        return Err(Failure::new("wrong_type"));
    }
    if schema["enum"]
        .as_array()
        .is_some_and(|values| !values.contains(value))
    {
        return Err(Failure::new("unsupported_value"));
    }
    if let Some(text) = value.as_str() {
        let length = text.chars().count() as u64;
        bounds(
            length,
            schema["minLength"].as_u64(),
            schema["maxLength"].as_u64(),
        )?;
    } else if let Some(number) = value.as_f64() {
        bounds(
            number,
            schema["minimum"].as_f64(),
            schema["maximum"].as_f64(),
        )?;
    } else if let Some(array) = value.as_array() {
        bounds(
            array.len() as u64,
            schema["minItems"].as_u64(),
            schema["maxItems"].as_u64(),
        )?;
        for (index, item) in array.iter().enumerate() {
            check(item, &schema["items"], precheck).map_err(|error| error.at(index))?;
        }
        if precheck && schema["uniqueItems"] == true {
            // The grant hazards array has just three possible items.
            for (index, item) in array.iter().enumerate() {
                if array[..index].contains(item) {
                    return Err(Failure::new("unsupported_value").at(index));
                }
            }
        }
    } else if let Some(object) = value.as_object() {
        check_object(object, schema, precheck)?;
    }
    Ok(())
}

fn bounds<T: PartialOrd>(value: T, min: Option<T>, max: Option<T>) -> Result<(), Failure> {
    if min.is_some_and(|min| value < min) || max.is_some_and(|max| value > max) {
        return Err(Failure::new("out_of_range"));
    }
    Ok(())
}

fn check_object(
    object: &Map<String, Value>,
    schema: &Value,
    precheck: bool,
) -> Result<(), Failure> {
    if let Some(fields) = schema["required"].as_array() {
        for field in fields {
            let name = field
                .as_str()
                .ok_or_else(|| Failure::new("missing_field"))?;
            if !object.contains_key(name) {
                return Err(Failure::new("missing_field").at(name));
            }
        }
    }
    let properties = &schema["properties"];
    let closed = schema["additionalProperties"] == false;
    let member = |(name, value): (&String, &Value)| match properties.get(name) {
        Some(schema) => check(value, schema, precheck).map_err(|error| error.at(name)),
        None if closed => Err(Failure::new("unknown_field").at(name)),
        None => Ok(()),
    };
    // Keep diagnostic order even if serde_json is built with preserve_order.
    if precheck && !object.keys().is_sorted() {
        let mut members = object.iter().collect::<Vec<_>>();
        members.sort_unstable_by_key(|(name, _)| *name);
        members.into_iter().try_for_each(member)
    } else {
        object.iter().try_for_each(member)
    }
}
