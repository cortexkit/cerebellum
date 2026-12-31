//! What a call in the person's Chrome is told about an argument that doesn't
//! fit. The allowed form is read from the schema the check itself used, so the
//! two can't disagree.

use serde_json::Value;

/// The form a value may have, as the end of "`field` must be …".
fn allowed(schema: &Value) -> String {
    if let Some(values) = schema["enum"].as_array() {
        let values = values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned)
            })
            .collect::<Vec<_>>();
        return format!("one of {}", values.join(", "));
    }
    if let Some(options) = schema["anyOf"]
        .as_array()
        .or_else(|| schema["oneOf"].as_array())
    {
        return options
            .iter()
            .map(allowed)
            .collect::<Vec<_>>()
            .join(", or ");
    }
    let bound = |key: &str| schema.get(key).filter(|bound| bound.is_number());
    let range = |low: &str, high: &str| match (bound(low), bound(high)) {
        (Some(low), Some(high)) if low == high => format!("exactly {low}"),
        (Some(low), Some(high)) => format!("{low} to {high}"),
        (Some(low), None) => format!("at least {low}"),
        (None, Some(high)) => format!("at most {high}"),
        (None, None) => String::new(),
    };
    match schema["type"].as_str() {
        Some("string") => match range("minLength", "maxLength") {
            size if size.is_empty() => "text".into(),
            size if size == "at least 1" => "text that isn't empty".into(),
            size => format!("text of {size} characters"),
        },
        Some("integer") => format!("a whole number {}", range("minimum", "maximum"))
            .trim_end()
            .into(),
        Some("number") => format!("a number {}", range("minimum", "maximum"))
            .trim_end()
            .into(),
        Some("boolean") => "true or false".into(),
        Some("array") => {
            let items = allowed(&schema["items"]);
            match range("minItems", "maxItems") {
                size if size.is_empty() => format!("a list where each entry is {items}"),
                size if size == "exactly 1" => {
                    format!("a list with exactly one entry, which is {items}")
                }
                size => format!("a list of {size} entries, where each is {items}"),
            }
        }
        Some("object") => {
            let members = schema["properties"].as_object();
            let members = members
                .into_iter()
                .flatten()
                .map(|(name, schema)| format!("{name} ({})", allowed(schema)))
                .collect::<Vec<_>>();
            format!("an object with {}", members.join(", "))
        }
        _ => "a value of another type".into(),
    }
}

pub(super) fn wrong(action: &str, field: &str, schema: &Value) -> String {
    if (action, field) == ("open_grant", "origins") {
        return "In the person's Chrome, open_grant asks for exactly one site per call. Give origins as a list with that one site, written as an http or https address without a path, for example origins [\"https://example.com\"] with hazards []. For several sites, call open_grant once for each.".into();
    }
    format!(
        "{field} must be {}. Correct it, then call {action} again.",
        allowed(schema)
    )
}

pub(super) fn unknown<'a>(
    action: &str,
    field: &str,
    known: impl Iterator<Item = &'a String>,
) -> String {
    let known = known.map(String::as_str).collect::<Vec<_>>();
    if known.is_empty() {
        return format!("{action} takes no arguments in the person's Chrome. Leave {field} out, then call again.");
    }
    format!(
        "In the person's Chrome, {action} doesn't take {field}. It takes {}. Leave {field} out, then call again.",
        known.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_allowed_form_is_read_from_the_schema() {
        for (schema, words) in [
            (json!({"type":"string"}), "text"),
            (
                json!({"type":"string","minLength":1}),
                "text that isn't empty",
            ),
            (
                json!({"type":"integer","minimum":1,"maximum":4}),
                "a whole number 1 to 4",
            ),
            (json!({"type":"boolean"}), "true or false"),
            (
                json!({"type":"string","enum":["up","down"]}),
                "one of up, down",
            ),
            (
                json!({"type":"array","minItems":1,"maxItems":1,"items":{"type":"string"}}),
                "a list with exactly one entry, which is text",
            ),
            (
                json!({"type":"object","properties":{"x":{"type":"integer"},"y":{"type":"integer"}}}),
                "an object with x (a whole number), y (a whole number)",
            ),
        ] {
            assert_eq!(allowed(&schema), words);
        }
    }
}
