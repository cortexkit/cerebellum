//! The `card_picks` rules of the Approvals service's decoder (Approvals
//! 0.65.0, `cingulate-decode/src/card_picks.rs`), copied by hand because its
//! crate is not a dependency here. The decoder refuses the whole card when an
//! object has a member it does not know or a value breaks a rule, so the
//! scripted service checks every card it is sent against these rules.

use serde_json::{Map, Value};

const MAX_OPTIONS: usize = 500;
const MAX_LABEL_BYTES: usize = 200;

pub fn decode(card_picks: &Value) -> Result<(), String> {
    let picks = closed(card_picks, "card_picks", &["sections"], &[])?;
    let mut options = 0;
    for section in array(picks, "sections")? {
        let section = closed(
            section,
            "section",
            &["key", "kind", "label", "min", "max", "options"],
            &["item_noun", "provider_module", "reads"],
        )?;
        label(&section["label"])?;
        for count in ["min", "max"] {
            if !section[count].is_u64() {
                return Err(format!("{count} is not a count"));
            }
        }
        for option in array(section, "options")? {
            let option = closed(option, "option", &["id", "label"], &[])?;
            if !option["id"].as_str().is_some_and(|id| !id.is_empty()) {
                return Err("an option has no id".into());
            }
            label(&option["label"])?;
            options += 1;
        }
    }
    if options > MAX_OPTIONS {
        return Err(format!("{options} options"));
    }
    Ok(())
}

fn closed<'a>(
    value: &'a Value,
    name: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>, String> {
    let object = value
        .as_object()
        .ok_or_else(|| format!("{name} is not an object"))?;
    for key in required {
        if !object.contains_key(*key) {
            return Err(format!("{name} has no {key}"));
        }
    }
    for key in object.keys() {
        if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) {
            return Err(format!("{name} has unknown member {key}"));
        }
    }
    Ok(object)
}

fn array<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a Vec<Value>, String> {
    object[key]
        .as_array()
        .filter(|values| !values.is_empty())
        .ok_or_else(|| format!("{key} is not a non-empty array"))
}

fn label(value: &Value) -> Result<(), String> {
    let text = value.as_str().ok_or("a label is not a string")?;
    let refused = text.is_empty()
        || text.len() > MAX_LABEL_BYTES
        || text.starts_with(' ')
        || text.ends_with(' ')
        || text
            .chars()
            .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}');
    if refused {
        return Err(format!("label {text:?}"));
    }
    Ok(())
}
