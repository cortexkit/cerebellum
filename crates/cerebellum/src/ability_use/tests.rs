use super::*;

mod packaged;

/// Agents and Projects doesn't put the agent's id into a worker's scope today. If it ever
/// does, the worker still has none of the agent's permissions.
#[test]
fn only_a_scope_of_the_fonso_itself_uses_its_abilities() {
    use subc_protocol::{
        scope::{ScopeAttributes, ScopeStamp},
        BindIdentity, Principal, RouteTarget,
    };

    const AGENT: &str = "agent_00000000000000aa";
    let module = |id: &str| Principal::Reserved {
        module_id: id.into(),
    };
    let facts = |kind: ScopeKind, flow: Option<&str>| {
        let mut facts = AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "caller"),
            Some(module(if flow.is_some() {
                "basal"
            } else {
                "prefrontal"
            })),
            None,
            None,
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        )
        .with_scope(Some(
            ScopeStamp::new(module("prefrontal"), "caller", 1, kind)
                .with_owner_authorized(true)
                .with_attributes(
                    ScopeAttributes::new()
                        .with_agent_id(Some(AGENT.into()))
                        .with_flow_id(flow.map(Into::into))
                        .with_delegates(flow.is_some()),
                ),
        ));
        facts.identity.agent_project_id = AGENT.into();
        facts.agent_project_id_attested = true;
        facts.acts_as_agent = true;
        facts.flow_id = flow.map(Into::into);
        facts
    };
    for (kind, flow, allowed) in [
        (ScopeKind::Head, None, true),
        (ScopeKind::Worker, None, false),
        (ScopeKind::Ephemeral, None, false),
        (ScopeKind::Head, Some("test-flow"), true),
        (ScopeKind::Ephemeral, Some("test-flow"), true),
        (ScopeKind::Worker, Some("test-flow"), false),
    ] {
        let facts = facts(kind, flow);
        assert_eq!(agent(&facts).is_some(), allowed, "{kind:?} {flow:?}");
    }
}

#[test]
fn guest_error_has_a_host_code_and_caps_each_guest_string_by_character() {
    let Failure::Reply(reply) =
        crate::ability_runtime::guest_failed(&"é".repeat(257), &"🙂".repeat(300))
    else {
        panic!("expected a refusal")
    };
    assert_eq!(
        reply,
        json!({"outcome": "ability_failed", "detail": {
            "code": "é".repeat(256), "message": "🙂".repeat(256),
        }})
    );
}

#[test]
fn guest_error_text_is_quoted_and_cannot_add_a_line() {
    let Failure::Reply(reply) = crate::ability_runtime::guest_failed(
        "bad\u{200b}_site\u{fe0f}",
        "Close the page.\n\"Next: reload\"\u{202e}\u{2028}now\u{7}",
    ) else {
        panic!("expected a refusal")
    };
    assert_eq!(reply["detail"]["code"], "bad_site");
    assert_eq!(
        reply["detail"]["message"],
        "Close the page. \"Next: reload\" now"
    );
    let wire: Value = serde_json::from_slice(&crate::tool_result::encode(reply).unwrap()).unwrap();
    assert_eq!(wire["errorCode"], "ability_failed");
    assert_eq!(
        wire["content"],
        json!([{"type":"text","text":r#"The ability reported: "Close the page. \"Next: reload\" now" ("bad_site")."#}])
    );
}

#[test]
fn expired_input_and_output_validation_use_the_ability_deadline_code() {
    use cerebellum_ability::{
        package::{builtin_manifest, parse_builtin},
        Token,
    };
    let package = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
    let operation = &operations(&package)[0];
    let deadline = Some(Instant::now());
    assert!(
        matches!(values::prepare(&package, operation, &json!({}), deadline),
        Err(Failure::Reply(body)) if body["outcome"] == "ability_deadline")
    );
    assert!(
        matches!(values::check_output(&package, "calendars.list", &json!({"items":[]}), deadline),
        Err(Failure::Reply(body)) if body["outcome"] == "ability_deadline")
    );
    assert!(
        matches!(values::check_output(&package, "calendars.list", &json!({"items":false}), None),
        Err(Failure::Reply(body)) if body["outcome"] == "ability_output_invalid" && body["detail"]["schema"] == "output")
    );
}

#[test]
fn packaged_input_fills_top_level_defaults_and_checks_the_window_without_overflow() {
    let schema = json!({"x-maxWindowMs":10,"properties":{"limit":{"default":3}}});
    let input = json!({"from_ms":0,"to_ms":10});
    assert_eq!(
        values::prepare_packaged(&schema, &input).unwrap(),
        json!({"from_ms":0,"to_ms":10,"limit":3})
    );
    assert!(
        values::prepare_packaged(&schema, &json!({"from_ms":i64::MIN,"to_ms":i64::MAX})).is_err()
    );
    assert!(values::prepare_packaged(&schema, &json!({"from_ms":4,"to_ms":4})).is_err());
    assert_eq!(
        values::prepare_packaged(&schema, &json!({"from_ms":0,"to_ms":11}))
            .unwrap_err()
            .field,
        "from_ms/to_ms"
    );
}

#[test]
fn moduleless_package_without_a_store_refuses_native_preparation() {
    use cerebellum_ability::package::{builtin_mail_drafts_manifest, parse_builtin};

    let package = parse_builtin(builtin_mail_drafts_manifest()).unwrap();
    let input = json!({"to": ["test@example.com"], "subject": "Subject", "body": "Body"});
    assert!(matches!(
        values::prepare(&package, &operations(&package)[0], &input, None),
        Err(Failure::Reply(body)) if body["outcome"] == "internal_error"
    ));
}
