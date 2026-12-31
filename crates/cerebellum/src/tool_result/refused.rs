use cortexkit_role_tool_provider::result::RefusedBy;
use serde_json::{Map, Value};

/// A tool error is a refusal only if the reply says why the call deliberately
/// did not run. Missing approval, an inability to ask, and stopping a running
/// call are not refusals.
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
    use std::collections::BTreeSet;

    fn schema_codes(value: &Value, codes: &mut BTreeSet<String>) {
        match value {
            Value::Object(object) => {
                for (key, value) in object {
                    if matches!(
                        key.as_str(),
                        "outcome" | "reason" | "reason_code" | "decision"
                    ) {
                        codes.extend(
                            value["enum"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(str::to_owned),
                        );
                        codes.extend(value["const"].as_str().map(str::to_owned));
                    }
                    schema_codes(value, codes);
                }
            }
            Value::Array(values) => values.iter().for_each(|value| schema_codes(value, codes)),
            _ => {}
        }
    }

    // Not all replies have a result schema. Check the literal codes in
    // the consent, dispatch and ability builders too, even when they supply
    // their own wording instead of using the refusal text table.
    const REPLY_BUILDERS: &[&str] = &[
        include_str!("../ability_use.rs"),
        include_str!("../ability_use/host_command/mail.rs"),
        include_str!("../ability_use/host_command/mail/send.rs"),
        include_str!("../ability_use/host_command/mail/reply.rs"),
        include_str!("../ability_runtime/reply.rs"),
        include_str!("../browser_consent.rs"),
        include_str!("../journal/call_records/late.rs"),
        include_str!("../login_fill_consent.rs"),
        include_str!("../tool_dispatch.rs"),
        include_str!("../user_browser.rs"),
        include_str!("../../../cerebellum-browser/src/login_capture/mod.rs"),
        include_str!("../../../cerebellum-browser/src/login_import.rs"),
        include_str!("../../../cerebellum-desktop/src/computer_capability/takeover.rs"),
        include_str!("../../../cerebellum-permissions/src/ability_grants/turn_on/settlement.rs"),
        include_str!("../../../cerebellum-permissions/src/computer_grants.rs"),
        include_str!("../../../cerebellum-permissions/src/website_grants/mod.rs"),
    ];

    fn literal_codes(source: &str, codes: &mut BTreeSet<String>) {
        for marker in [
            "\"outcome\":",
            "\"reason\":",
            "\"reason_code\":",
            "\"decision\":",
            "refusal(",
            "Refusal::new(",
            ".refused(",
        ] {
            for (index, _) in source.match_indices(marker) {
                let tail = &source[index + marker.len()..];
                if let Some((code, _)) = tail
                    .trim_start()
                    .strip_prefix('"')
                    .and_then(|tail| tail.split_once('"'))
                    .filter(|(code, _)| {
                        !code.is_empty()
                            && code.bytes().all(|byte| {
                                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                            })
                    })
                {
                    codes.insert(code.to_owned());
                }
            }
        }
    }

    #[test]
    fn all_declared_refusal_codes_have_a_reviewed_class() {
        let computer: Value = serde_json::from_slice(
            cerebellum_computer::platform::vocabulary::COMPUTER_ACTION_VOCABULARY_ARTIFACT,
        )
        .unwrap();
        let mut codes = BTreeSet::new();
        for row in computer["rows"].as_array().unwrap() {
            schema_codes(&row["result_schema"], &mut codes);
        }
        for definition in cerebellum_browser::for_tests::browser_tool_definitions_with(
            crate::browser_startup::additional_result_schemas(),
        ) {
            schema_codes(&definition.result_schema, &mut codes);
        }
        codes.extend(cerebellum_ability::changes::reply::REFUSALS.map(str::to_owned));
        codes.extend(
            crate::tool_result::refusal_text::TEXTS
                .iter()
                .map(|(code, _)| (*code).into()),
        );
        codes.extend(
            crate::tool_result::refusal_text::cancel_causes()
                .into_iter()
                .map(str::to_owned),
        );
        for source in REPLY_BUILDERS {
            literal_codes(source, &mut codes);
        }
        codes.retain(|code| !crate::tool_result::is_success(code));

        let mut reviewed = BTreeSet::new();
        for line in include_str!("refused_codes.txt")
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
        {
            let (code, class) = line.split_once(' ').expect("code followed by its class");
            assert!(
                matches!(
                    class,
                    "person" | "no_answer" | "policy" | "not_marked" | "by_reason"
                ),
                "unknown class for {code}: {class}"
            );
            assert!(reviewed.insert(code), "duplicate classification for {code}");
            let reply = Map::new();
            let bare = refused_by(code, &reply);
            match class {
                "by_reason" => {}
                "not_marked" => assert_eq!(bare, None, "{code}"),
                _ => assert_eq!(bare.as_ref().map(RefusedBy::as_str), Some(class), "{code}"),
            }
        }
        let missing: Vec<_> = codes
            .iter()
            .filter(|code| !reviewed.contains(code.as_str()))
            .collect();
        assert!(missing.is_empty(), "Classify each new code as person, no_answer, policy, not_marked, or by its exact reason before adding it to refused_codes.txt: {missing:?}");
    }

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
