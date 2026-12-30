//! The `card_picks` rules of the Approvals service's decoder (Approvals
//! 0.65.0, `cingulate-decode/src/card_picks.rs`), copied by hand because its
//! crate is not a dependency here. The decoder refuses the whole card when an
//! object has a member it does not know or a value breaks a rule, so the
//! scripted service checks every card it is sent against these rules.

use serde_json::{Map, Value};
use std::collections::BTreeSet;

const MAX_OPTIONS: usize = 500;
const MAX_LABEL_BYTES: usize = 200;

pub fn decode(card_picks: &Value) -> Result<(), String> {
    decode_with_layers(card_picks, false)
}

pub fn decode_with_layers(card_picks: &Value, layers: bool) -> Result<(), String> {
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
        let members: &[_] = if layers {
            &["name", "detail", "in", "stays_out", "more"]
        } else {
            &[]
        };
        let mut current_parent = None;
        let mut seen = BTreeSet::new();
        for option in array(section, "options")? {
            let option = closed(option, "option", &["id", "label"], members)?;
            let id = option["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("an option has no id")?;
            label(&option["label"])?;
            if layers {
                if !seen.insert(id) {
                    return Err("non-unique option id".into());
                }
                for text in ["name", "detail"]
                    .into_iter()
                    .filter_map(|member| option.get(member))
                {
                    label(text)?;
                }
                if let Some(parent) = option.get("in") {
                    if parent.as_str().is_none()
                        || parent.as_str() != current_parent
                        || option.contains_key("more")
                    {
                        return Err("invalid child".into());
                    }
                    if option.get("stays_out").is_some_and(|value| value != true) {
                        return Err("invalid stays_out".into());
                    }
                } else {
                    if option.contains_key("stays_out")
                        || option
                            .get("more")
                            .is_some_and(|value| !value.as_u64().is_some_and(|n| n > 0))
                    {
                        return Err("invalid parent".into());
                    }
                    current_parent = Some(id);
                }
            }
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
