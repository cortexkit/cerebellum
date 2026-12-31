use crate::browser::{BrowserPlane, NAVIGATE};
use cerebellum_browser::for_tests::browser_tool_definitions_with;
use cerebellum_core::runtime::result_schema::ResultSchemaEnforcement;
use serde_json::{json, Value};

fn declared_navigate_reply() -> Value {
    json!({
        "outcome": "ok",
        "context": {
            "profile_uuid": null,
            "profile_name": "default",
            "session_kind_effective": "primary",
            "profile_disposition": "durable"
        }
    })
}

#[test]
fn every_browser_vocabulary_accepts_bounded_call_shapes() {
    let plane = BrowserPlane::new()
        .with_result_schemas(&crate::browser_startup::MODULE_RESULT_SCHEMAS)
        .with_result_schema_enforcement(ResultSchemaEnforcement::Withhold);
    for definition in
        browser_tool_definitions_with(crate::browser_startup::additional_result_schemas())
    {
        for step in [
            "admission",
            "queue",
            "consent",
            "preflight",
            "dispatch",
            "release",
        ] {
            let mut replies = vec![
                json!({"outcome":"action_deadline_exceeded","detail":{"dispatched":false,"step":step}}),
                json!({"outcome":"target_busy","detail":{"reason":"held_input_unconfirmed","dispatched":false,"step":step,"call":"browser.type","held_state":"unknown"},"remedy":"retry release before input"}),
                json!({"outcome":"blocking_capacity_exhausted","detail":{"dispatched":false,"step":step,"call":"session operation"}}),
            ];
            for reason in [
                "action_deadline_exceeded",
                "cancelled",
                "route_closed",
                "module_draining",
            ] {
                for held_state in ["none_held", "released", "unknown"] {
                    replies.push(json!({
                        "outcome":"dispatch_outcome_unknown",
                        "effect_status":"effect_indeterminate",
                        "detail":{"reason":reason,"dispatched":true,"step":step,"call":"Page.navigate","held_state":held_state},
                        "remedy":"read the state before retrying",
                    }));
                }
            }
            for reply in replies {
                assert_eq!(
                    plane
                        .finish_reply(definition.name, reply.clone())
                        .unwrap_or_else(|error| panic!(
                            "{} was withheld: {error}",
                            definition.name
                        )),
                    reply
                );
            }
        }
        let reason = json!({"outcome":"target_busy","detail":{"reason":"legacy_free_form_reason"}});
        assert_eq!(
            plane.finish_reply(definition.name, reason.clone()).unwrap(),
            reason
        );
    }
    assert!(plane.result_schema_findings().is_empty());
}

#[test]
fn bounded_browser_vocabulary_is_closed_and_preserves_legacy_contracts() {
    let plane = BrowserPlane::new()
        .with_result_schemas(&crate::browser_startup::MODULE_RESULT_SCHEMAS)
        .with_result_schema_enforcement(ResultSchemaEnforcement::Withhold);
    for definition in
        browser_tool_definitions_with(crate::browser_startup::additional_result_schemas())
    {
        for (field, value) in [
            ("dispatched", json!("false")),
            ("step", json!("settle")),
            ("step", json!("egress")),
            ("call", json!(true)),
            ("held_state", json!("held")),
            ("reason", json!(false)),
            ("misspelled_field", json!(true)),
        ] {
            let mut reply = json!({"outcome":"dispatch_outcome_unknown", "effect_status":"effect_indeterminate", "detail":{}});
            reply["detail"][field] = value;
            assert!(
                plane.finish_reply(definition.name, reply).is_err(),
                "{} accepted invalid {field}",
                definition.name
            );
        }
        let reply = json!({"outcome":"target_busy","detail":{},"misspelled_field":true});
        assert!(plane.finish_reply(definition.name, reply).is_err());
    }
    let mut legacy = declared_navigate_reply();
    legacy["misspelled_field"] = json!(true);
    assert!(plane.finish_reply(NAVIGATE, legacy).is_err());
    assert!(plane
        .finish_reply(NAVIGATE, json!({"outcome":"ok"}))
        .is_err());
    let context = declared_navigate_reply()["context"].clone();
    for (outcome, detail) in [
        (
            "command_timeout",
            json!({"step":"Input.dispatchKeyEvent","command_sent":true,"reason_code":"command_deadline_expired"}),
        ),
        (
            "internal_error",
            json!({"step":"Runtime.callFunctionOn","reason_code":"cdp_failure"}),
        ),
        (
            "authorization_denied",
            json!({"reason":"legacy_free_form_reason"}),
        ),
    ] {
        let legacy = json!({"outcome":outcome,"context":context,"detail":detail});
        assert_eq!(
            plane.finish_reply(NAVIGATE, legacy.clone()).unwrap(),
            legacy
        );
    }
}

#[test]
fn browser_bounded_call_vocabulary_is_frozen() {
    let definitions =
        browser_tool_definitions_with(crate::browser_startup::additional_result_schemas());
    assert_eq!(definitions.len(), 17);
    for definition in definitions {
        let terminal = &definition.result_schema["anyOf"][1];
        assert_eq!(terminal["additionalProperties"], false);
        assert_eq!(
            terminal["properties"]["outcome"]["enum"],
            json!([
                "action_deadline_exceeded",
                "dispatch_outcome_unknown",
                "target_busy",
                "blocking_capacity_exhausted",
            ])
        );
        let detail = &terminal["properties"]["detail"];
        assert_eq!(detail["additionalProperties"], false);
        assert_eq!(
            detail["properties"]["step"]["enum"],
            json!([
                "admission",
                "queue",
                "consent",
                "preflight",
                "dispatch",
                "release",
            ])
        );
        assert_eq!(
            detail["properties"]["held_state"]["enum"],
            json!(["none_held", "released", "unknown"])
        );
        assert_eq!(detail["properties"]["reason"]["type"], "string");
        assert!(detail["properties"]["reason"].get("enum").is_none());
        assert_eq!(
            terminal["properties"]["effect_status"]["enum"],
            json!([
                "effect_observed",
                "no_effect_observed",
                "effect_indeterminate"
            ])
        );
    }
}

#[test]
fn advertised_browser_use_bytes_match_the_reviewed_definition() {
    let names = crate::tool_provider::browser_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect::<Vec<_>>();
    let tool = crate::flat_tools::browser_tool(&names).unwrap();
    assert!(tool.schema.get("anyOf").is_none());
    let bytes = serde_json::to_vec(
        &json!({"name":tool.name,"description":tool.description,"input_schema":tool.schema}),
    )
    .unwrap();
    // Same frozen digest as tool_provider's definition pin: the result-schema
    // branches must never change the bytes agents are shown.
    assert_eq!(
        crate::manifest::sha256_hex(&bytes),
        crate::flat_tools::REVIEWED_BROWSER_DEFINITION_SHA256
    );
}
