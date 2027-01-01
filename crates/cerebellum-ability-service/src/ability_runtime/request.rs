use cerebellum_ability::{scope::validate_scope, Token};
use serde_json::Value;

use super::{inner::Kind, reply::packaged::Ending};
use crate::ability::StoreCall;

pub(super) fn acting(kind: Kind, arguments: &Value, acts: bool) -> Result<bool, Ending> {
    let action = arguments
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            if !arguments.is_object() {
                Ending::invalid("arguments", "wrong_type")
            } else {
                Ending::invalid(
                    "action",
                    if arguments.get("action").is_some() {
                        "wrong_type"
                    } else {
                        "missing_field"
                    },
                )
            }
        })?;
    let allowed = match kind {
        Kind::Computer
            if arguments.get("include_image").is_some()
                || (action == "open_app" && arguments.get("url").is_some()) =>
        {
            None
        }
        Kind::Computer => match action {
            "read_state" | "wait" | "list_apps" | "open_app" => Some(false),
            "press_element" | "write_text" | "type" | "keys" => Some(true),
            _ => None,
        },
        Kind::OwnBrowser
            if arguments.get("browser_session_id").is_some()
                || arguments
                    .get("browser")
                    .is_some_and(|browser| browser != "own") =>
        {
            None
        }
        Kind::OwnBrowser => match action {
            "navigate" | "snapshot" | "scroll" => Some(false),
            "click" | "type" | "press_key" => Some(true),
            _ => None,
        },
    };
    let acting = allowed
        .filter(|acting| !*acting || acts)
        .ok_or_else(|| Ending::from_code("ability_action_not_allowed"))?;
    if matches!(kind, Kind::Computer)
        && !matches!(action, "wait" | "list_apps")
        && arguments.get("target").is_none()
    {
        return Err(Ending::invalid("target", "missing_field"));
    }
    Ok(acting)
}

pub(super) fn store(arguments: &Value) -> Result<StoreCall<'_>, Ending> {
    let object = arguments
        .as_object()
        .ok_or_else(|| Ending::invalid("arguments", "wrong_type"))?;
    if let Some(key) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "token" | "op" | "args" | "scope"))
    {
        return Err(Ending::invalid(key, "unknown_field"));
    }
    let member = |key| {
        object
            .get(key)
            .ok_or_else(|| Ending::invalid(key, "missing_field"))
    };
    let string = |key| {
        member(key)?
            .as_str()
            .ok_or_else(|| Ending::invalid(key, "wrong_type"))
    };
    let token = Token::parse(string("token")?)
        .ok_or_else(|| Ending::invalid("token", "unsupported_value"))?;
    let scope = object.get("scope");
    if let Some(scope) = scope {
        validate_scope(token, scope)
            .map_err(|error| Ending::invalid(&error.field, error.problem))?;
    }
    StoreCall::prepare(token, string("op")?, member("args")?, scope)
        .map_err(|(_, error)| Ending::invalid(&error.field, error.problem))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_listed_guest_actions_and_forms_are_allowed() {
        for (kind, args) in [
            (Kind::Computer, json!({"action":"takeover_click"})),
            (Kind::Computer, json!({"action":"press_point"})),
            (
                Kind::Computer,
                json!({"action":"read_state","target":"App","include_image":false}),
            ),
            (
                Kind::Computer,
                json!({"action":"open_app","target":"App","url":null}),
            ),
            (
                Kind::OwnBrowser,
                json!({"action":"navigate","browser":"user"}),
            ),
            (
                Kind::OwnBrowser,
                json!({"action":"snapshot","browser_session_id":null}),
            ),
            (Kind::OwnBrowser, json!({"action":"fill_login"})),
            (Kind::OwnBrowser, json!({"action":"present"})),
            (Kind::OwnBrowser, json!({"action":"launch"})),
            (Kind::OwnBrowser, json!({"action":"close"})),
        ] {
            assert_eq!(
                acting(kind, &args, true).unwrap_err().code,
                "ability_action_not_allowed",
                "{args}"
            );
        }
        for (kind, actions, acting_actions) in [
            (
                Kind::Computer,
                &["read_state", "wait", "list_apps", "open_app"][..],
                &["press_element", "write_text", "type", "keys"][..],
            ),
            (
                Kind::OwnBrowser,
                &["navigate", "snapshot", "scroll"][..],
                &["click", "type", "press_key"][..],
            ),
        ] {
            for action in actions {
                assert!(!acting(kind, &json!({"action":action,"target":"App"}), false).unwrap());
            }
            for action in acting_actions {
                let args = json!({"action":action,"target":"App"});
                assert!(acting(kind, &args, true).unwrap());
                assert_eq!(
                    acting(kind, &args, false).unwrap_err().code,
                    "ability_action_not_allowed"
                );
            }
        }
        for action in [
            "read_state",
            "press_element",
            "write_text",
            "type",
            "keys",
            "open_app",
        ] {
            let Err(Ending {
                code: "ability_request_invalid",
                failure: crate::ability_runtime::Failure::Reply(reply),
            }) = acting(Kind::Computer, &json!({"action":action}), true)
            else {
                panic!("{action} must require a target")
            };
            assert_eq!(
                reply["detail"],
                json!({"field":"target","reason":"missing_field"})
            );
        }
        assert!(!acting(Kind::Computer, &json!({"action":"wait"}), false).unwrap());
    }

    #[test]
    fn store_requests_are_closed_and_use_the_token_operation_schema() {
        let valid = json!({"token":Token::Calendar.as_str(),"op":"events.list","args":{"from_ms":0,"to_ms":10}});
        assert!(store(&valid).is_ok());
        for (member, value, field) in [
            ("extra", Value::Null, "extra"),
            ("token", json!("made-up"), "token"),
            ("op", json!("messages.list"), "op"),
        ] {
            let mut args = valid.clone();
            args[member] = value;
            let Err(Ending {
                failure: crate::ability_runtime::Failure::Reply(reply),
                ..
            }) = store(&args)
            else {
                panic!("expected a refusal for {args}")
            };
            assert_eq!(reply["detail"]["field"], field);
        }
    }
}
