use crate::browser::validate_browser_result;
use serde_json::{json, Value};

/// The plain text the model reads for `reply`: every text part of its
/// tool-result/v1 projection.
fn model_text(reply: &Value) -> String {
    let encoded: Value =
        serde_json::from_slice(&crate::tool_result::encode(reply.clone()).unwrap()).unwrap();
    encoded["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether `text` shows `value`, the reply's `detail.<name>`: on a
/// `detail.<name>:` line carrying every scalar inside it, or, for a
/// string, anywhere as written or as the words of a code
/// (`wrong_type` reads `wrong type`).
fn shows_detail(text: &str, name: &str, value: &Value) -> bool {
    fn leaves(value: &Value, out: &mut Vec<Value>) {
        match value {
            Value::Object(members) => members.values().for_each(|v| leaves(v, out)),
            Value::Array(items) => items.iter().for_each(|v| leaves(v, out)),
            Value::Null => {}
            scalar => out.push(scalar.clone()),
        }
    }
    let prefix = format!("detail.{name}:");
    if let Some(line) = text.lines().find(|line| line.starts_with(&prefix)) {
        let mut scalars = Vec::new();
        leaves(value, &mut scalars);
        return scalars.iter().all(|scalar| match scalar {
            Value::String(text) => line.contains(text.as_str()),
            Value::Bool(flag) => {
                line.contains(&flag.to_string()) || line.contains(if *flag { "yes" } else { "no" })
            }
            other => line.contains(&other.to_string()),
        });
    }
    match value {
        Value::String(shown) => {
            text.contains(shown.as_str()) || text.contains(&shown.replace('_', " "))
        }
        _ => false,
    }
}

/// A remedy that tells the model to use `detail.<name>` is only
/// followable if the plain text it reads carries that value: the
/// structured copy does not reach the model. This renders every browser
/// refusal and every computer refusal that carries a remedy as the
/// tool-result/v1 text and checks each `detail.<name>` the text mentions.
#[tokio::test]
async fn every_detail_a_remedy_names_is_printed_with_its_value() {
    let mut replies = cerebellum_browser::for_tests::browser_error_replies().await;
    use crate::computer_grants::ConsentRefusal;
    for refusal in [
        ConsentRefusal::Pending {
            ask_id: "ask-1".into(),
        },
        ConsentRefusal::Denied {
            grant_kind: "app",
            remembered: true,
        },
        ConsentRefusal::Denied {
            grant_kind: "takeover",
            remembered: false,
        },
        ConsentRefusal::GrantedNotExecuted,
        ConsentRefusal::Unavailable {
            reason: "agent_run",
            remedy: "an agent run cannot ask a person",
        },
        ConsentRefusal::MissingFlowGrant {
            detail: json!({"reason":"missing_flow_grant","grant":{"bundle_identity":"com.example.Editor"},"grant_label":"Editor"}),
        },
        ConsentRefusal::Draining,
        ConsentRefusal::RouteClosed,
        ConsentRefusal::Cancelled,
        ConsentRefusal::QueueWaitExpired,
    ] {
        replies.push((
            format!("{refusal:?}"),
            refusal.reply(Some("com.example.Editor")),
        ));
    }
    for reason in cerebellum_computer::dispatch::NotFrontedReason::ALL {
        // The reply `not_fronted_reply` builds for this reason.
        replies.push((
            format!("{reason:?}"),
            json!({
                "outcome": "not_fronted",
                "remedy": format!("Nothing was done: {}.", reason.remedy()),
                "fronting": {"mode": "foreground", "fronted": false,
                    "not_fronted_reason": reason.as_str()},
            }),
        ));
    }
    let mut checked = 0;
    for (name, reply) in replies {
        if reply.get("remedy").is_none() {
            continue;
        }
        let text = model_text(&reply);
        let mut rest = text.as_str();
        while let Some(at) = rest.find("detail.") {
            rest = &rest[at + "detail.".len()..];
            let field: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let value = &reply["detail"][&field];
            assert!(
                !value.is_null(),
                "{name}: the text names detail.{field}, which the reply does not carry: {reply}"
            );
            assert!(
                shows_detail(&text, &field, value),
                "{name}: the text names detail.{field} without its value {value}:\n{text}"
            );
            checked += 1;
        }
    }
    // The guard is vacuous if no remedy names a detail.
    assert!(checked > 10, "only {checked} detail references checked");
}

#[test]
fn browser_handoff_schemas_accept_the_window_closed_replies() {
    assert!(validate_browser_result(
        crate::management::PRESENT,
        &json!({"outcome":"no_session","detail":{"reason_code":"window_closed"}}),
    )
    .is_ok());
    assert!(validate_browser_result(
        crate::management::RESUME,
        &json!({"outcome":"resumed","handoff":"window_closed","origin":"https://login.example"}),
    )
    .is_ok());
}
