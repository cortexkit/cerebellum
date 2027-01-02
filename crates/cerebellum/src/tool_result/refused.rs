use cortexkit_role_tool_provider::result::RefusedBy;
use serde_json::{Map, Value};

/// A tool error is a refusal only if the reply says why the call deliberately
/// did not run. Missing approval, an inability to ask, and stopping a running
/// call are not refusals. A code that isn't named here stays an ordinary error,
/// so a new one is safe to forget.
pub(super) fn refused_by(code: &str, reply: &Map<String, Value>) -> Option<RefusedBy> {
    let detail = reply.get("detail").unwrap_or(&Value::Null);
    let reason = reply.get("reason").and_then(Value::as_str);
    let decision = detail["decision"].as_str();
    let consent = detail["consent"].as_str();
    if matches!(
        reply.get("input_dispatched"),
        Some(Value::Bool(true) | Value::Null)
    ) || detail["dispatched"] == true
        || matches!(
            reply.get("effect_status").and_then(Value::as_str),
            Some("effect_observed" | "effect_indeterminate")
        )
        || reply
            .get("posts_returned")
            .and_then(Value::as_u64)
            .is_some_and(|count| count > 0)
        || reply.get("residual_message") == Some(&Value::Bool(true))
        || reply.get("target_fronted") == Some(&Value::Bool(true))
        || reply
            .get("fronting")
            .is_some_and(|fronting| fronting["fronted"] == true)
    {
        return None;
    }

    // A failed restore keeps the action's own outcome in `detail.reason`.
    let code = match detail["reason"].as_str() {
        Some(own) if code == "restore_failed" => own,
        _ => code,
    };
    match (code, reason) {
        ("declined", _)
        | ("refused", Some("consent_declined"))
        | ("capture_consent_not_given", Some("deny")) => Some(RefusedBy::Person),
        // An ability's consent_denied can also report a failed check of an
        // approval. Only a bare denial (or a remembered app denial) represents
        // the person's own choice.
        ("consent_denied", None | Some("denied_earlier_in_this_conversation"))
            if detail.is_null() =>
        {
            Some(RefusedBy::Person)
        }
        // Login import also uses `denied` when it can't copy from the chosen browser.
        ("denied", _) if consent == Some("denied") => Some(RefusedBy::Person),
        ("expired", _) if consent == Some("expired") => Some(RefusedBy::NoAnswer),
        ("no_answer", _) | ("capture_consent_not_given", Some("no_answer")) => {
            Some(RefusedBy::NoAnswer)
        }
        ("authorization_denied", _) => match decision {
            Some("declined") => Some(RefusedBy::Person),
            Some("no_answer") => Some(RefusedBy::NoAnswer),
            _ => None,
        },
        // Website requests put the ending in detail.reason and app/takeover
        // requests use reason. Saved login fills put it in detail.decision.
        ("consent_unavailable", _) => match (reason, detail["reason"].as_str(), decision) {
            (Some("no_answer"), _, _)
            | (None, Some("no_answer"), _)
            | (None, None, Some("no_answer")) => Some(RefusedBy::NoAnswer),
            (None, Some("declined"), _) | (None, None, Some("declined")) => Some(RefusedBy::Person),
            (Some("takeover_not_for_flows"), _, _) | (None, Some("takeover_not_for_flows"), _) => {
                Some(RefusedBy::Policy)
            }
            _ => None,
        },
        ("refused", Some("severity_ungrantable"))
        | ("target_not_frontmost", Some("blocked_menu_item"))
        | ("ability_off" | "blocked_menu_item" | "blocked_by_rule" | "writes_not_allowed", _)
        | (
            "chord_blocked",
            Some(
                "apple_menu_command" | "empty_trash" | "force_quit" | "hibernate" | "lock"
                | "logout" | "menu_focus" | "power" | "sleep" | "suspend" | "sysrq" | "vt_switch",
            ),
        ) => Some(RefusedBy::Policy),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn marks_only_the_reviewed_variant_of_shared_outcomes() {
        use RefusedBy::{NoAnswer, Person, Policy};
        for (reply, by) in [
            (
                json!({"outcome":"refused", "reason":"consent_declined"}),
                Person,
            ),
            (
                json!({"outcome":"refused", "reason":"severity_ungrantable"}),
                Policy,
            ),
            (
                json!({"outcome":"capture_consent_not_given", "reason":"deny"}),
                Person,
            ),
            (
                json!({"outcome":"capture_consent_not_given", "reason":"no_answer"}),
                NoAnswer,
            ),
            (
                json!({"outcome":"consent_denied", "reason":"denied_earlier_in_this_conversation"}),
                Person,
            ),
            (
                json!({"outcome":"consent_denied", "grant":"ability"}),
                Person,
            ),
            (
                json!({"outcome":"consent_unavailable", "reason":"no_answer"}),
                NoAnswer,
            ),
            (
                json!({"outcome":"consent_unavailable", "detail":{"reason":"declined"}}),
                Person,
            ),
            (
                json!({"outcome":"consent_unavailable", "detail":{"decision":"no_answer", "reason_code":"login_approval_not_given"}}),
                NoAnswer,
            ),
            (
                json!({"outcome":"consent_unavailable", "detail":{"reason":"takeover_not_for_flows"}}),
                Policy,
            ),
            (json!({"outcome":"chord_blocked", "reason":"lock"}), Policy),
            (
                json!({"outcome":"target_not_frontmost", "reason":"blocked_menu_item"}),
                Policy,
            ),
        ] {
            let body = crate::tool_result::encode(reply.clone()).unwrap();
            let result: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(result["refused"], json!({"by":by}), "{result}");
            assert_eq!(result["structuredContent"], reply);
        }
    }

    #[test]
    fn ambiguous_and_uncertain_results_are_not_marked() {
        for reply in [
            json!({"outcome":"outcome_unknown"}),
            json!({"outcome":"authorization_denied", "detail":{"decision":"declined","dispatched":true}}),
            json!({"outcome":"refused", "reason":"consent_declined", "input_dispatched":null}),
            json!({"outcome":"chord_blocked", "reason":"logout", "posts_returned":1}),
            json!({"outcome":"blocked_by_rule", "residual_message":true}),
            json!({"outcome":"authorization_denied"}),
            json!({"outcome":"authorization_denied", "reason":"operator_app_blocked"}),
            json!({"outcome":"refused", "reason":"no_grant"}),
            json!({"outcome":"consent_unavailable", "reason":"not_put_to_anyone"}),
            json!({"outcome":"consent_unavailable"}),
            json!({"outcome":"consent_denied", "grant":"ability", "detail":{"reason":"ability_changed"}}),
            json!({"outcome":"expired", "origin":"https://example.com"}),
            json!({"outcome":"denied", "domains_matched":[]}),
            json!({"outcome":"cancelled", "reason":"debugging_ended_by_person"}),
            json!({"outcome":"chord_blocked", "reason":"layout_unreadable"}),
        ] {
            let body = crate::tool_result::encode(reply.clone()).unwrap();
            let result: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(result["isError"], true, "{result}");
            assert!(result.get("refused").is_none(), "{result}");
            assert_eq!(result["structuredContent"], reply);
        }
    }
}
