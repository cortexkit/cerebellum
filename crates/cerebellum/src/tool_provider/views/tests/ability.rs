use super::*;

pub(super) const CHECK: &str = include_str!("../../../../resources/tool-views/ability-check.json");

const ERROR_REASONS: &[&str] = &[
    "ability_abi_violation",
    "ability_action_not_allowed",
    "ability_agent_required",
    "ability_args_invalid",
    "ability_card_busy",
    "ability_card_unsupported",
    "ability_changed",
    "ability_copy_invalid",
    "ability_deadline",
    "ability_failed",
    "ability_fuel_exhausted",
    "ability_grant_required",
    "ability_grants_unavailable",
    "ability_host_call_limit",
    "ability_host_unavailable",
    "ability_input_invalid",
    "ability_input_too_large",
    "ability_item_not_found",
    "ability_memory_limit",
    "ability_module_invalid",
    "ability_not_installed",
    "ability_nothing_to_pick",
    "ability_off",
    "ability_out_of_reach",
    "ability_out_of_scope",
    "ability_output_invalid",
    "ability_output_too_large",
    "ability_recurrence_unsupported",
    "ability_reply_dropped",
    "ability_request_invalid",
    "ability_scope_invalid",
    "ability_scope_stale",
    "ability_setup_declined",
    "ability_source_failed",
    "ability_source_timeout",
    "ability_store_unavailable",
    "ability_token_unknown",
    "ability_trapped",
    "ability_unknown",
    "ability_unknown_action",
    "ability_version_revoked",
    "action_deadline_exceeded",
    "call_mode_unsupported",
    "cancelled",
    "capability_denied",
    "classic_outlook_missing",
    "computer_plane_unavailable",
    "consent_denied",
    "consent_unavailable",
    "data_service_missing",
    "format_unrecognized",
    "helper_revision_mismatch",
    "helper_unverified",
    "internal_failure",
    "invalid_request",
    "journal_unavailable",
    "module_draining",
    "os_unsupported",
    "outlook_guard_may_prompt",
    "outlook_not_running",
    "package_invalid",
    "permission_missing",
    "platform_unlisted",
    "reach_unenforceable",
    "route_closed",
    "session_caller_not_admitted",
    "setup_needed",
    "source_missing",
    "tool_schema_changed",
    "tool_semantics_changed",
    "unavailable",
];

#[test]
fn ability_pin_keeps_its_schema_reads_and_tool_definition() {
    assert_eq!(
        manifest::sha256_hex(ABILITY_PUBLISHED.as_bytes()),
        "c536688b78009c51e8807db6c3efc172fbe01ab3971f2915de5c1bf148c6c6e6"
    );
}

#[test]
fn ability_templates_only_read_the_identity_and_display_status() {
    for source in [ABILITY_ROW, ABILITY_PAGE] {
        let inputs = source
            .split("input.")
            .skip(1)
            .map(|tail| {
                tail.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                    .next()
                    .unwrap()
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(inputs, ["ability", "action"].into_iter().collect());
        assert!(!source.contains("view.output"));
    }
    assert!(ABILITY_ROW.contains(
        r#"<ToolHeader icon="tool" title={input.ability} subtitle={input.action} truncate="middle""#
    ));
    assert_eq!(ABILITY_ROW.matches("<Slot ").count(), 1);
}

#[test]
fn ability_row_uses_call_phase_only_when_no_outcome_was_kept() {
    let (_, slot) = ABILITY_ROW.split_once("<Slot width=\"short\">").unwrap();
    let (slot, _) = slot.split_once("</Slot>").unwrap();
    // A valid record requires an outcome. The call phase distinguishes a
    // running call from an ended one when neither has a record.
    assert!(slot.contains(
        r#"outcome == null ? <Badge text={view.call.phase == "running" ? "Running" : "No outcome"}"#
    ));
}

#[test]
fn ability_samples_cover_the_literal_refusal_messages_and_keep_approved_text() {
    let check: Value = serde_json::from_str(CHECK).unwrap();
    assert_eq!(check["samples"], json!(samples()));
    for reason in ERROR_REASONS
        .iter()
        .copied()
        .chain(["effect_indeterminate"])
    {
        assert!(
            ABILITY_PAGE.contains(&format!(r#"reason == "{reason}""#)),
            "{reason}"
        );
    }
    let wording: Value = serde_json::from_str(include_str!(
        "../../../ability_catalog/goldens/refusals.json"
    ))
    .unwrap();
    for entry in wording.as_array().unwrap() {
        let code = entry["outcome"].as_str().unwrap();
        let message = entry["message"].as_str().unwrap();
        // The view names the Abilities section in the app. The tool reply's
        // remedy does not depend on a particular app's navigation labels.
        let remedy = if code == "ability_off" {
            "Open this Alfonso's Abilities and turn it on."
        } else {
            entry["remedy"].as_str().unwrap()
        };
        assert!(ABILITY_PAGE.contains(&format!(r#"reason == "{code}" ? "{message} {remedy}""#)));
    }
    assert!(ABILITY_PAGE.contains(
        r#"reason == "ability_grant_required" ? "Open this Alfonso's Abilities and turn this ability on.""#
    ));
    assert!(ABILITY_PAGE.contains(
        r#"reason == "ability_card_busy" ? "A turn-on card for this ability is already waiting. Answer it, or open this Alfonso's Abilities and turn it on there.""#
    ));
}

#[test]
fn ability_status_only_calls_confirmed_admission_errors_refused() {
    let (_, statuses) = ABILITY_PAGE.split_once("export const refused =\n").unwrap();
    let (refused, statuses) = statuses.split_once("\nexport const timedOut = ").unwrap();
    let (timed_out, _) = statuses.split_once('\n').unwrap();
    for reason in ["ability_off", "ability_input_invalid", "consent_denied"] {
        assert!(refused.contains(&format!(r#"reason == "{reason}""#)));
    }
    for reason in [
        "ability_grant_required",
        "ability_args_invalid",
        "journal_unavailable",
        "route_closed",
        "module_draining",
    ] {
        assert!(!refused.contains(&format!(r#"reason == "{reason}""#)));
    }
    for reason in [
        "ability_deadline",
        "action_deadline_exceeded",
        "ability_source_timeout",
    ] {
        assert!(timed_out.contains(&format!(r#"reason == "{reason}""#)));
    }
    assert!(ABILITY_ROW.contains(r#"{uncertain ? <Badge text="Unknown""#));
    assert!(ABILITY_PAGE.contains(r#"export const status = uncertain ? "Unknown""#));
}

fn samples() -> Vec<Value> {
    let input = json!({
        "ability":"@example/ability-project-updates",
        "action":"read_recent_project_updates",
        "input":{"query":"Sample private text that must not render"}
    });
    let mut samples = vec![json!({"input":input})];
    let mut add = |outcome: &str, reason: Option<&str>| {
        let mut record =
            json!({"plane":"ability", "outcome":outcome,"durationMs":1200,"queuedMs":12});
        if let Some(reason) = reason {
            record["reason"] = json!(reason);
        }
        samples.push(json!({"input":input,"record":record}));
    };
    add("success", None);
    add("held", Some("consent"));
    for reason in ERROR_REASONS {
        add("error", Some(reason));
    }
    add("partial", Some("effect_indeterminate"));
    add("partial", Some("ability_off"));
    samples
}

#[test]
#[ignore = "explicit fixture generator"]
fn export_ability_checker_input() {
    let root = std::env::var_os("CK_TOOL_VIEW_CHECK_OUTPUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/tool-views")
        });
    let tool = current_definitions()
        .into_iter()
        .find(|tool| tool.name == flat_tools::ABILITY_USE)
        .unwrap();
    let pin = pin(&tool);
    let view_tool = ViewTool::new(
        &tool.name,
        cortexkit_role_tool_provider::catalog::structural_schema(&tool.input_schema),
        tool.semantics,
    );
    let entry = json!({"record_schema":tool_display::schema(),"reads":[],"tool":view_tool});
    let view = view(&pin, &entry);
    let check = json!({"input_schema":tool.input_schema,"view":view,"samples":samples()});
    let write = |name, value| {
        std::fs::write(
            root.join(name),
            format!("{}\n", serde_json::to_string_pretty(&value).unwrap()),
        )
        .unwrap();
    };
    write("ability-check.json", check);
    // Print the pin entry for review; refreshing samples must not rewrite published-v7.json.
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({pin:entry})).unwrap()
    );
}
