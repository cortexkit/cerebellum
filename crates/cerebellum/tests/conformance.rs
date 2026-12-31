// Separate binary: re-executes current_exe() with exact child-test names.
//! Conformance tests: verify the wire-v2 registration exchange and
//! route.bind handling against the pinned conformance fixture.
//!
//! These tests drive the real module loop handlers with in-memory duplex
//! streams, asserting the exact frame shapes the pinned fixture requires:
//! - HELLO carries the manifest with protocol_ver=2 and exactly one
//!   `browser.status` capability with `execution_mode: pure`.
//! - route.bind from a first-party principal is acked.
//! - route.bind from an ineligible principal receives the pinned transport
//!   rejection (Error frame with `principal_denied`).
//! - health.check returns a mechanical report from the insulated lane.
//! - browser.status returns a flat result body with `no_session` and a
//!   resolved context.

#![cfg(test)]

#[path = "it/support/hang_guard.rs"]
mod hang_guard;
#[path = "support/managed_settings.rs"]
mod managed_settings;
mod support;
use hang_guard::HANG_GUARD;
#[path = "conformance/tool_provider.rs"]
mod tool_provider;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use subc_control::{CatalogState, ClientControlRequest, ClientControlResponse};
use subc_protocol::manifest::ProviderRole;
use subc_protocol::session::{
    ModuleControlRequest, ModuleControlResponse, MODULE_CONTROL_OP_HEALTH_CHECK,
};
use subc_protocol::{
    BindIdentity, Flags, Frame, FrameType, ModuleHelloBody, Principal, Priority, RouteTarget,
    PROTOCOL_VERSION,
};
use subc_transport::{authenticate_client, connection_file, read_frame, write_frame};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

use cerebellum::manifest;
use cerebellum_core::principal;

const MODULE_ID: &str = "cerebellum";

fn assert_field_set(body: &Value, expected: &[&str]) {
    let object = body.as_object().expect("response body must be an object");
    let mut actual: Vec<&str> = object.keys().map(String::as_str).collect();
    let mut expected = expected.to_vec();
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(actual, expected);
}

/// Read the pinned conformance fixture for route.bind and assert the module's
/// HELLO body shape matches the wire-v2 contract it implies.
#[tokio::test]
async fn hello_body_matches_wire_v2_contract() {
    let manifest = manifest::build(MODULE_ID);
    let hello = subc_protocol::ModuleHelloBody {
        manifest: manifest.clone(),
        protocol_ver: PROTOCOL_VERSION,
        control_ops: Some(vec![
            "route.bind".to_string(),
            "route.status".to_string(),
            MODULE_CONTROL_OP_HEALTH_CHECK.to_string(),
        ]),
        launch_nonce: None,
        module_capabilities: None,
        resume_token: None,
    };

    // The HELLO body must serialize to valid JSON with the required fields.
    let body: Value = serde_json::to_value(&hello).unwrap();
    assert_field_set(&body, &["manifest", "protocol_ver", "control_ops"]);
    assert_eq!(body["protocol_ver"], 2);
    assert_eq!(body["manifest"]["protocol_ver"], 2);
    assert_eq!(body["manifest"]["module_id"], MODULE_ID);
    // Absent, never `first_party`: the manifest diet (subc-protocol 0.19)
    // made the tier optional because the daemon never read it, and this
    // module stopped fabricating one.
    assert!(
        body["manifest"].get("trust_tier").is_none(),
        "trust_tier should be absent from the wire manifest, got {:?}",
        body["manifest"]["trust_tier"]
    );

    // An absent browser member keeps every browser operation unadvertised. The
    // tool role remains so independently gated computer capabilities can still
    // be composed by the production HELLO path.
    let provides = body["manifest"]["provides"].as_array().unwrap();
    let tool_role = provides
        .iter()
        .find(|role| role["role"] == "tool_provider")
        .expect("a tool_provider role");
    let tools = tool_role["tools"].as_array().unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        tools_without_a_browser(),
        "absent browser config advertises no browser tool"
    );

    // Control ops are advertised but are NOT application capabilities.
    let control_ops = body["control_ops"].as_array().unwrap();
    assert!(control_ops.contains(&json!("route.bind")));
    assert!(control_ops.contains(&json!("route.status")));
    assert!(control_ops.contains(&json!("health.check")));
}

/// The base manifest is the absent-browser configuration path.
#[tokio::test]
async fn manifest_omits_browser_capabilities_without_browser_configuration() {
    let manifest = manifest::build(MODULE_ID);
    let ProviderRole::ToolProvider { tools, .. } = &manifest.provides[0] else {
        panic!("expected ToolProvider");
    };
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        tools_without_a_browser()
    );
}

/// What the manifest lists, in order, when neither a browser nor a computer
/// tool is on offer.
fn tools_without_a_browser() -> Vec<&'static str> {
    vec![
        "ability_use",
        #[cfg(mail_source_reviewed)]
        "mail_apple",
    ]
}

/// A first-party route.bind (Direct principal) is acked with a RouteBindAck
/// response, matching the conformance fixture's route.bind exchange.
#[tokio::test]
async fn first_party_route_bind_is_acked() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());

    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: 42,
        epoch: 7,
        target: RouteTarget::ToolProvider {
            module_id: MODULE_ID.to_string(),
        },
        identity: BindIdentity::new("opencode", "session-0001"),
        principal: Some(Principal::Direct),
        consumer_capabilities: Some(vec!["elicitation".to_string(), "roots".to_string()]),
        admission_facts: Some(json!({"schema": 1, "verified_class": "member"})),
        scope: None,
    };
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Passive, false),
        0,
        0,
        7,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();

    cerebellum::handle_control_request_for_test(frame, &tx, &health_state)
        .await
        .unwrap();

    let response = rx.recv().await.expect("a response frame");
    assert_eq!(response.header.ty, FrameType::Response);
    assert_eq!(response.header.channel, 0);
    assert_eq!(response.header.corr, 7);
    let body: ModuleControlResponse = serde_json::from_slice(&response.body).unwrap();
    assert!(matches!(body, ModuleControlResponse::RouteBindAck {}));
}

/// An ineligible daemon-stamped principal (subc-mcp) receives the exact pinned
/// transport rejection before capability execution: an Error frame with
/// `principal_denied`.
#[tokio::test]
async fn ineligible_principal_receives_transport_rejection() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());

    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: 42,
        epoch: 7,
        target: RouteTarget::ToolProvider {
            module_id: MODULE_ID.to_string(),
        },
        identity: BindIdentity::new("opencode", "session-0001"),
        principal: Some(Principal::Reserved {
            module_id: "subc-mcp".to_string(),
        }),
        consumer_capabilities: None,
        admission_facts: None,
        scope: None,
    };
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Passive, false),
        0,
        0,
        7,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();

    cerebellum::handle_control_request_for_test(frame, &tx, &health_state)
        .await
        .unwrap();

    let response = rx.recv().await.expect("a response frame");
    assert_eq!(
        response.header.ty,
        FrameType::Error,
        "ineligible principal must receive an Error frame, not a Response"
    );
    assert_eq!(response.header.channel, 0);
    assert_eq!(response.header.corr, 7);
    let body: subc_protocol::ErrorBody = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body.code, "principal_denied");
    assert!(
        body.message.contains("subc-mcp"),
        "rejection message should name the principal: {}",
        body.message
    );
}

/// An absent principal is also rejected (fail-closed backstop).
/// A control op this build does not know (subc's drain notice will be one, on
/// channel 0 at drain start) must be answered and survived. Before this fence
/// the parse error propagated out of the module loop, so the first unknown
/// control frame ended the module; a drain notice would have produced an
/// instant exit instead of a graceful stop.
#[tokio::test]
async fn an_unknown_control_op_is_answered_and_the_loop_survives() {
    let (tx, mut rx) = mpsc::channel(4);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Passive, false),
        0,
        0,
        11,
        serde_json::to_vec(
            &json!({"op": "module.draining", "reason": "upgrade", "deadline_ms": 30000}),
        )
        .unwrap(),
    )
    .unwrap();

    cerebellum::handle_control_request_for_test(frame, &tx, &health_state)
        .await
        .expect("an unknown control op is not a module error");

    let response = rx.recv().await.expect("a reply on the control channel");
    assert_eq!(response.header.channel, 0);
    assert_eq!(response.header.corr, 11);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["code"], "unknown_control_op");
}
#[tokio::test]
async fn absent_principal_is_rejected() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());

    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: 42,
        epoch: 7,
        target: RouteTarget::ToolProvider {
            module_id: MODULE_ID.to_string(),
        },
        identity: BindIdentity::new("opencode", "session-0001"),
        principal: None,
        consumer_capabilities: None,
        admission_facts: None,
        scope: None,
    };
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Passive, false),
        0,
        0,
        7,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();

    cerebellum::handle_control_request_for_test(frame, &tx, &health_state)
        .await
        .unwrap();

    let response = rx.recv().await.expect("a response frame");
    assert_eq!(response.header.ty, FrameType::Error);
    let body: subc_protocol::ErrorBody = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body.code, "principal_denied");
}

/// health.check returns a mechanical report from the insulated lane.
#[tokio::test]
async fn health_check_returns_insulated_report() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
    health_state.stamp_heartbeat();

    let request = ModuleControlRequest::HealthCheck {};
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Passive, false),
        0,
        0,
        42,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();

    cerebellum::handle_control_request_for_test(frame, &tx, &health_state)
        .await
        .unwrap();

    let response = rx.recv().await.expect("a response frame");
    assert_eq!(response.header.ty, FrameType::Response);
    assert_eq!(response.header.corr, 42);
    let wire_body: Value = serde_json::from_slice(&response.body).unwrap();
    assert!(wire_body.get("summary").is_none());
    let body: ModuleControlResponse = serde_json::from_value(wire_body).unwrap();
    match body {
        ModuleControlResponse::HealthCheck {
            status, metrics, ..
        } => {
            assert_eq!(status, subc_protocol::session::HealthStatus::Ok);
            let metrics = metrics.expect("metrics present");
            let obj = metrics.as_object().expect("metrics is an object");
            for key in [
                "heartbeatAgeSecs",
                "oldestQueuedAgeSecs",
                "oldestInFlightAgeSecs",
                "heartbeatThresholdSecs",
                "queueAgeThresholdSecs",
                "inFlightAgeThresholdSecs",
                "awaitingConsent",
                "turnEndedReceived",
                "turnEndedRefused",
                "turnEndedMatchedBadge",
                "turnEndedLastAtMs",
            ] {
                assert!(obj.contains_key(key), "metrics include {key}");
            }
            assert_eq!(obj["turnEndedLastAtMs"], serde_json::Value::Null);
            assert_eq!(
                obj["windowImageWithholding"],
                serde_json::json!({
                    "byStage": {}, "byPrepareError": {}
                })
            );
            // The background-mode preview's work counts, beside the other
            // agent-cursor gauges, which only macOS reports.
            #[cfg(target_os = "macos")]
            for key in [
                "turnHintSubscriptionsOpened",
                "turnHintSubscriptionsClosed",
                "turnHintNoticesReceived",
                "turnHintBadgesEnded",
            ] {
                assert!(obj[key].is_u64(), "metrics include {key}");
            }
            #[cfg(target_os = "macos")]
            for key in ["previewCaptureRequests", "previewFramesWritten"] {
                assert!(obj[key].is_u64(), "metrics include {key}");
            }
        }
        _ => panic!("expected HealthCheck response"),
    }
}

/// When no browser session exists, `browser.status` returns only the flat
/// no-session result and omits profile-related fields from older status responses.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn browser_status_returns_flat_no_session_result() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());

    let request = json!({
        "name": "browser.status",
        "arguments": {},
    });
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        5,
        1,
        99,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();

    cerebellum::handle_tool_request_for_test(frame, &tx, &health_state)
        .await
        .unwrap();

    let response = rx.recv().await.expect("a response frame");
    assert_eq!(response.header.ty, FrameType::Response);
    assert_eq!(response.header.channel, 5);
    assert_eq!(response.header.epoch, 1);
    assert_eq!(response.header.corr, 99);

    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert!(body.get("result").is_none(), "no {{result}} wrapper");
    assert_eq!(body["outcome"], "no_session");
    assert_field_set(&body, &["outcome"]);
    assert_ne!(body["outcome"], "ok");
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn tool_requests_serve_without_preset_and_refuse_named_presets() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
    for name in ["browser.status", "browser_use"] {
        for preset in [None, Some(Value::Null), Some(json!("head"))] {
            let mut request = json!({
                "name": name,
                "arguments": if name == "browser_use" { json!({"action":"status"}) } else { json!({}) },
            });
            if let Some(value) = &preset {
                request["preset"] = value.clone();
            }
            let frame = Frame::build_with_version(
                PROTOCOL_VERSION,
                FrameType::Request,
                Flags::new(false, Priority::Interactive, false),
                5,
                1,
                99,
                serde_json::to_vec(&request).unwrap(),
            )
            .unwrap();
            cerebellum::handle_tool_request_for_test(frame, &tx, &health)
                .await
                .unwrap();
            let response = rx.recv().await.unwrap();
            assert_eq!(response.header.ty, FrameType::Response);
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            if preset == Some(json!("head")) {
                assert_eq!(body["outcome"], "invalid_request", "{name}: {body}");
                assert_eq!(body["detail"]["field"], "preset");
                assert_eq!(body["detail"]["value"], "head");
                assert_eq!(body["detail"]["reason_code"], "unsupported_value");
            } else {
                assert_eq!(body, json!({"outcome":"no_session"}), "{name}");
            }
        }
    }
}

/// browser.status with an unknown field returns `invalid_request` with the
/// pinned detail shape (application-level rejection, not a transport Error).
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn browser_status_unknown_field_returns_invalid_request_in_body() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());

    let request = json!({
        "name": "browser.status",
        "arguments": {
            "zebra": true,
            "alpha": false,
        },
    });
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        5,
        1,
        99,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();

    cerebellum::handle_tool_request_for_test(frame, &tx, &health_state)
        .await
        .unwrap();

    let response = rx.recv().await.expect("a response frame");
    // The rejection is application-level: a Response frame (not an Error frame).
    assert_eq!(
        response.header.ty,
        FrameType::Response,
        "schema violations are application-level, not transport Error frames"
    );
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["outcome"], "invalid_request");
    assert_eq!(body["detail"]["field"], "alpha");
    assert_eq!(body["detail"]["reason_code"], "unknown_field");
    assert_field_set(&body, &["outcome", "detail"]);
}

/// The management-surface method/params envelope is not accepted on a tool
/// route; its members are ordinary unknown envelope fields here.
#[tokio::test]
async fn browser_status_rejects_management_envelope() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
    let request = json!({
        "method": "browser.status",
        "params": {},
    });
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        5,
        1,
        100,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();

    cerebellum::handle_tool_request_for_test(frame, &tx, &health_state)
        .await
        .unwrap();

    let response = rx.recv().await.expect("a response frame");
    assert_eq!(response.header.ty, FrameType::Response);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["outcome"], "invalid_request");
    assert_eq!(body["detail"]["field"], "method");
    assert_eq!(body["detail"]["reason_code"], "unknown_field");
    assert_field_set(&body, &["outcome", "context", "session", "detail"]);
}

/// Missing and wrongly typed tool-route envelope members are application
/// validation failures carried by normal Response frames.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn browser_status_rejects_malformed_tool_envelopes() {
    let cases = [
        (Value::Null, "$", "wrong_type"),
        (json!({"arguments": {}}), "name", "missing_field"),
        (json!({"name": 7, "arguments": {}}), "name", "wrong_type"),
        (
            json!({"name": "browser.status"}),
            "arguments",
            "missing_field",
        ),
    ];

    for (offset, (request, field, reason_code)) in cases.into_iter().enumerate() {
        let (tx, mut rx) = mpsc::channel::<Frame>(16);
        let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
        let frame = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            5,
            1,
            200 + offset as u64,
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();

        cerebellum::handle_tool_request_for_test(frame, &tx, &health_state)
            .await
            .unwrap();

        let response = rx.recv().await.expect("a response frame");
        assert_eq!(response.header.ty, FrameType::Response);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["outcome"], "invalid_request");
        assert_eq!(body["detail"]["field"], field);
        assert_eq!(body["detail"]["reason_code"], reason_code);
        assert_field_set(&body, &["outcome", "context", "session", "detail"]);
    }
}

/// Every non-object capability arguments value is rejected as a wrong type
/// in a normal Response frame, rather than being treated as a route error.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn browser_status_top_level_wrong_types_return_response_frames() {
    let values = [
        Value::Null,
        json!([]),
        json!("not an object"),
        json!(42),
        json!(true),
    ];

    for (offset, value) in values.into_iter().enumerate() {
        let (tx, mut rx) = mpsc::channel::<Frame>(16);
        let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
        let request = json!({
            "name": "browser.status",
            "arguments": value,
        });
        let frame = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            5,
            1,
            100 + offset as u64,
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();

        cerebellum::handle_tool_request_for_test(frame, &tx, &health_state)
            .await
            .unwrap();

        let response = rx.recv().await.expect("a response frame");
        assert_eq!(response.header.ty, FrameType::Response);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["outcome"], "invalid_request");
        assert_eq!(body["detail"]["field"], "$");
        assert_eq!(body["detail"]["reason_code"], "wrong_type");
        assert_field_set(&body, &["outcome", "detail"]);
    }
}

/// The full sessionKind matrix resolves correctly at the status layer without
/// opening a browser: primary → durable, subagent → disposable, ephemeral → none.
#[tokio::test]
async fn session_kind_matrix_resolves_profile_disposition() {
    use cerebellum_core::identity::{ProfileDisposition, SessionKind};

    assert_eq!(
        ProfileDisposition::for_session_kind(SessionKind::Primary),
        ProfileDisposition::Durable
    );
    assert_eq!(
        ProfileDisposition::for_session_kind(SessionKind::Subagent),
        ProfileDisposition::Disposable
    );
    assert_eq!(
        ProfileDisposition::for_session_kind(SessionKind::Ephemeral),
        ProfileDisposition::None
    );
}

/// Binds for two different agentProjectId values resolve to distinct profile
/// identities.
#[tokio::test]
async fn distinct_agent_project_ids_resolve_to_distinct_profiles() {
    use cerebellum_core::identity::RouteIdentity;

    let identity = BindIdentity::new("opencode", "session-1");
    let route_a = RouteIdentity::from_accepted_bind(
        &identity,
        &None,
        Some(&json!({"agentProjectId": "pj-a", "sessionKind": "primary"})),
    );
    let route_b = RouteIdentity::from_accepted_bind(
        &identity,
        &None,
        Some(&json!({"agentProjectId": "pj-b", "sessionKind": "primary"})),
    );
    assert_eq!(
        route_a.logical_profile_key(),
        Some(("pj-a".to_string(), "default".to_string()))
    );
    assert_eq!(
        route_b.logical_profile_key(),
        Some(("pj-b".to_string(), "default".to_string()))
    );
    assert_ne!(
        route_a.logical_profile_key(),
        route_b.logical_profile_key(),
        "distinct admitted projects resolve to distinct profiles even with the same bind root"
    );
}

/// Every `mcp:*` discovery surface omits cerebellum capabilities under the
/// pinned gateway-policy fixture. This is enforced by the subc-mcp gateway
/// (primary exclusion); the in-module backstop is tested above. This test
/// asserts the module-side policy mapping: subc-mcp is untrusted.
#[tokio::test]
async fn mcp_facade_principal_is_untrusted() {
    let trust = principal::trust_for_principal(&Some(Principal::Reserved {
        module_id: "subc-mcp".to_string(),
    }));
    assert!(!trust.is_first_party());
}

/// Eligible first-party principals discover browser.status (the module accepts
/// their bind). The capability is dispatched only when present in their
/// effective capability scope — which for Spec A is "first-party bind accepted"
/// (the single capability is available to all first-party binds).
#[tokio::test]
async fn eligible_first_party_principal_discovers_browser_status() {
    let trust = principal::trust_for_principal(&Some(Principal::Reserved {
        module_id: "prefrontal".to_string(),
    }));
    assert!(trust.is_first_party());
}

/// The HELLO frame is built on channel 0 with epoch 0 and the correct frame type.
#[tokio::test]
async fn hello_frame_is_channel_zero_epoch_zero() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let config = cerebellum::ModuleConfigForTest {
        module_id: MODULE_ID.to_string(),
    };
    cerebellum::send_hello_for_test(&tx, &config).await.unwrap();

    let frame = rx.recv().await.expect("a HELLO frame");
    assert_eq!(frame.header.ty, FrameType::Hello);
    assert_eq!(frame.header.channel, 0);
    assert_eq!(frame.header.epoch, 0);
    assert_eq!(frame.header.ver, PROTOCOL_VERSION);

    let body: ModuleHelloBody = serde_json::from_slice(&frame.body).unwrap();
    assert_eq!(body.protocol_ver, PROTOCOL_VERSION);
    assert_eq!(body.manifest.module_id, MODULE_ID);
}

/// Data-plane identity comes from the accepted bind facts. Fields added to the
/// tool request cannot change the resolved session kind or profile boundary.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn accepted_bind_facts_drive_profile_resolution() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
    let route_bindings = std::sync::Arc::new(cerebellum::RouteBindings::new());

    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: 9,
        epoch: 3,
        target: RouteTarget::ToolProvider {
            module_id: MODULE_ID.to_string(),
        },
        identity: BindIdentity::new("opencode", "conversation-subagent"),
        principal: cerebellum::session_caller_principal_for_test(),
        consumer_capabilities: None,
        admission_facts: Some(json!({
            "agentProjectId": "pj-accepted",
            "sessionKind": "subagent",
            "effectiveCapabilityScope": ["browser.status"],
            "browserControlOperations": ["browser.status"],
        })),
        scope: None,
    };
    let bind_frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Passive, false),
        0,
        0,
        301,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();
    cerebellum::handle_control_request_for_test_with_bindings(
        bind_frame,
        &tx,
        &health_state,
        &route_bindings,
    )
    .await
    .unwrap();
    let bind_response = rx.recv().await.expect("bind response");
    assert_eq!(bind_response.header.ty, FrameType::Response);

    let request = json!({
        "name": "browser.status",
        "arguments": {},
    });
    let tool_frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        9,
        3,
        302,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    cerebellum::handle_tool_request_for_test_with_bindings(
        tool_frame,
        &tx,
        &health_state,
        &route_bindings,
    )
    .await
    .unwrap();

    let response = rx.recv().await.expect("status response");
    assert_eq!(response.header.ty, FrameType::Response);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body, json!({"outcome": "no_session"}));
}

/// A bind with an explicit empty effective scope denies browser.status even
/// for a valid canonical tool-route request.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn accepted_effective_scope_is_not_widened_by_request_body() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
    let route_bindings = std::sync::Arc::new(cerebellum::RouteBindings::new());
    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: 10,
        epoch: 4,
        target: RouteTarget::ToolProvider {
            module_id: MODULE_ID.to_string(),
        },
        identity: BindIdentity::new("opencode", "conversation-scoped"),
        principal: cerebellum::session_caller_principal_for_test(),
        consumer_capabilities: None,
        admission_facts: Some(json!({
            "agentProjectId": "pj-scoped",
            "sessionKind": "primary",
            "effectiveCapabilityScope": [],
        })),
        scope: None,
    };
    let bind_frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Passive, false),
        0,
        0,
        401,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();
    cerebellum::handle_control_request_for_test_with_bindings(
        bind_frame,
        &tx,
        &health_state,
        &route_bindings,
    )
    .await
    .unwrap();
    let _ = rx.recv().await;

    let request = json!({
        "name": "browser.status",
        "arguments": {},
    });
    let tool_frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        10,
        4,
        402,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    cerebellum::handle_tool_request_for_test_with_bindings(
        tool_frame,
        &tx,
        &health_state,
        &route_bindings,
    )
    .await
    .unwrap();
    let response = rx.recv().await.expect("scope rejection");
    assert_eq!(response.header.ty, FrameType::Error);
    let error: subc_protocol::ErrorBody = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(error.code, "capability_denied");
}

/// Run the module through the real authenticated subc TCP daemon. The in-memory
/// handler tests above prove individual frame decisions; this test proves that
/// registration, route binding, and the flat capability response survive the
/// actual daemon splice without opening a browser.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    windows_agent_browser_reviewed
))]
async fn live_daemon_declares_browser_controls_without_an_executable() {
    let Some(home) = managed_settings::fenced_home(
        "live_daemon_declares_browser_controls_without_an_executable",
        HANG_GUARD,
    )
    .await
    else {
        return;
    };
    let (mut daemon, connection) = start_live_daemon_with_browser(false, home).await;
    managed_settings::record_phase("connecting and authenticating the client");
    let mut client = connect_client(&connection).await;

    managed_settings::record_phase("waiting for module registration in the catalog");
    let catalog = wait_for_cerebellum_catalog(&mut client).await;
    managed_settings::record_phase("checking the registered browser controls");
    let ClientControlResponse::CatalogList { modules, .. } = catalog else {
        panic!("expected catalog.list response");
    };
    let entry = modules
        .iter()
        .find(|module| module.module_id == MODULE_ID)
        .expect("real subc catalog must contain cerebellum");
    assert!(
        entry
            .capabilities
            .as_ref()
            .expect("module capability declarations survive HELLO registration")
            .provides
            .iter()
            .any(|name| name == manifest::SCOPE_ADMISSION_CAPABILITY),
        "catalog.list modules[i].capabilities.provides exposes scope admission to route openers"
    );
    assert!(
        entry
            .capabilities
            .as_ref()
            .unwrap()
            .provides
            .iter()
            .any(|name| name == subc_protocol::scope::FLOW_SCOPES_CAPABILITY),
        "live daemon must expose unattended flow support"
    );
    assert!(entry
        .capabilities
        .as_ref()
        .unwrap()
        .provides
        .iter()
        .any(|name| name == "permissions/v1"));
    assert!(entry
        .capabilities
        .as_ref()
        .unwrap()
        .provides
        .iter()
        .any(|name| name == "grant-revoke/v1"));
    // Connected Devices finds the modules that take signed permissions here.
    assert_eq!(
        serde_json::to_value(&entry.role_declarations).unwrap(),
        serde_json::json!({"fleet-guard/v1": {"kinds": ["fleet-grant/v1", "fleet-revoke/v1", "fleet-deny/v1", "fleet-deny-lift/v1"]}})
    );
    // And here the keys that sign after a mere tap, which it names only then.
    assert!(entry
        .capabilities
        .as_ref()
        .unwrap()
        .provides
        .iter()
        .any(|name| name == "fleet-guard-tap/v1"));
    assert!(entry
        .capabilities
        .as_ref()
        .unwrap()
        .provides
        .iter()
        .any(|name| name == "record-hold/v1"));
    // The supervising module checks for this before it reports turn endings.
    assert!(entry
        .capabilities
        .as_ref()
        .unwrap()
        .provides
        .iter()
        .any(|name| name == manifest::SESSION_TURN_ENDED_CAPABILITY));
    // Both roles survive registration with a real daemon and come back in its
    // catalogue. Asserted against the DAEMON's view rather than the manifest
    // builder's, which is the difference between advertising a surface and the
    // daemon accepting one: a role it declined would be absent here while every
    // local test still passed.
    let Some(ProviderRole::ManagementSurface { operations, .. }) = entry
        .roles
        .iter()
        .find(|role| matches!(role, ProviderRole::ManagementSurface { .. }))
    else {
        panic!("a real subc catalogue must carry cerebellum's management surface");
    };
    let expected = vec![
        cortexkit_role_tool_display::DISPLAY_READ,
        "ability_access.choices",
        "ability_access.grant",
        "ability_access.revoke",
        "ability_access.get",
        "ability_access.list",
        "ability_access.guides",
        "ability_access.automations",
        "grants.would_ask",
        "computer.open_target",
        "browser.open_grant",
        "browser.import_login",
        "browser.present",
        "browser.resume",
        "browser.rebind_profile_root",
        "browser.capture_login",
        "browser.clear_launch_recovery",
        "browser.detect",
        "restore.here",
        "browser.revoke_access",
        "permissions.list",
        "permissions.revoke",
        "permissions.record",
        "fleet.record_deliver",
        "fleet.records_held",
        "fleet.recovery_inventory",
        "fleet.records_caught_up",
        "private_content.query",
        "session.turn_ended",
        #[cfg(mail_source_reviewed)]
        "mail.source_addresses",
        #[cfg(mail_source_reviewed)]
        "mail.source_state",
        #[cfg(mail_source_reviewed)]
        "mail.source_state_watch",
        #[cfg(mail_source_reviewed)]
        "mail.gap_seen",
        #[cfg(mail_source_reviewed)]
        "mail.next_batch",
    ];
    assert_eq!(
        operations
            .iter()
            .map(|operation| operation.name.as_str())
            .collect::<Vec<_>>(),
        expected
    );

    let Some(tools) = entry.roles.iter().find_map(|role| match role {
        ProviderRole::ToolProvider { tools, .. } => Some(tools),
        _ => None,
    }) else {
        panic!("cerebellum must register as a tool provider");
    };
    // The test build has no release signing attestation, so it admits no computer tool.
    // The browser tools are declared whether or not an executable is configured.
    let names: std::collections::BTreeSet<_> =
        tools.iter().map(|tool| tool.name.as_str()).collect();
    let others: Vec<_> = names
        .iter()
        .copied()
        .filter(|name| !name.starts_with("browser"))
        .collect();
    assert_eq!(others, tools_without_a_browser(), "{names:?}");
    assert!(names.contains("browser.status"), "{names:?}");
    assert!(names.contains("browser_use"), "{names:?}");

    managed_settings::record_phase("opening a route that requires managed settings");
    let route = open_live_route(&mut client).await;

    managed_settings::record_phase("requesting browser status through the live route");
    let denied = send_live_tool_request(&mut client, route, 3, json!({"action":"status"})).await;
    managed_settings::record_phase("checking the browser status refusal");
    assert_eq!(
        denied.header.ty,
        FrameType::Error,
        "{}",
        String::from_utf8_lossy(&denied.body)
    );
    let denied: subc_protocol::ErrorBody = serde_json::from_slice(&denied.body).unwrap();
    assert_eq!(denied.code, "session_caller_not_admitted");

    // Close the client before the daemon and module guards are dropped so the
    // daemon can release the route deterministically.
    managed_settings::record_phase("closing the client and stopping the daemon");
    drop(client);
    daemon.stop().await;
    drop(daemon);
    managed_settings::record_phase("child finished its test body; parent still waiting for output");
}

/// Check the configuration actually loaded by the daemon, not a second call to
/// the fence helper: forgetting an override must fail even if the operator has
/// no browser configured and the registration tests happen to pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_daemon_fences_every_operator_directory() {
    let Some(home) =
        managed_settings::fenced_home("live_daemon_fences_every_operator_directory", HANG_GUARD)
            .await
    else {
        return;
    };
    let (mut daemon, connection) = start_live_daemon_with_browser(false, home).await;
    let config: Value = serde_json::from_slice(
        &fs::read(daemon.directory.join("subc.jsonc")).expect("read loaded daemon configuration"),
    )
    .unwrap();
    let environment = &config["modules"][MODULE_ID]["env"];
    for variable in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "TMPDIR",
    ] {
        let value = environment[variable]
            .as_str()
            .unwrap_or_else(|| panic!("daemon module environment must fence {variable}"));
        let path = Path::new(value);
        assert!(
            path.starts_with(&daemon.directory) && path != daemon.directory && path.is_dir(),
            "daemon module {variable} escapes scratch: {value}"
        );
    }
    managed_settings::record_phase("connecting and authenticating the client");
    let mut client = connect_client(&connection).await;
    managed_settings::record_phase("waiting for module registration in the catalog");
    wait_for_cerebellum_catalog(&mut client).await;
    managed_settings::record_phase("closing the client and stopping the daemon");
    drop(client);
    daemon.stop().await;
}

/// Run Windows' own tool for access lists on `path`.
#[cfg(windows)]
fn change_access(path: &Path, arguments: &[&str]) -> bool {
    use std::process::{Command, Stdio};
    let icacls = cerebellum_windows::windows_system_directory()
        .unwrap()
        .join("icacls.exe");
    let mut command = Command::new(icacls);
    command
        .arg(path)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cerebellum_windows::spawn::spawn_command(&mut command).unwrap();
    child.wait().unwrap().success()
}

/// Let the user write to `folder` but not change its access list, while every
/// account can read it. The entry for the owner replaces the owner's own right to
/// change that list; it isn't inherited, so files made inside can be protected.
#[cfg(windows)]
fn keep_from_being_made_private(folder: &Path) {
    let user = cerebellum_windows::current_process_token_user_sid().unwrap();
    let user = format!("*{user}:(OI)(CI)M");
    let others = "*S-1-1-0:(OI)(CI)RX";
    let access = ["/inheritance:r", "/grant:r", &user, "*S-1-3-4:RX", others];
    assert!(change_access(folder, &access), "{}", folder.display());
}

/// How many folders and files the module says it couldn't make private.
#[cfg(windows)]
async fn private_state_failures(client: &mut TcpStream) -> Value {
    // Until the module can bind a route, its health reply has no metrics.
    managed_settings::record_phase("waiting for the module to bind a route");
    open_live_route(client).await;
    managed_settings::record_phase("reading health");
    let request = ClientControlRequest::SupervisorHealthProbe {
        module_id: MODULE_ID.into(),
    };
    let frame = send_control_request(client, 1 << 33, request).await;
    let health: Value = serde_json::from_slice(&frame.body).unwrap();
    health["metrics"]["privateStateTightenFailures"].clone()
}

/// A module that can't make its folders private must still start, because one
/// that doesn't can't tell anyone what is wrong. Its stores refuse to write.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_module_starts_and_reports_folders_it_cannot_make_private() {
    use cerebellum::agent_grants::{
        AgentGrantStorage, AgentGrantStoreState, FilesystemAgentGrantStorage,
    };

    let Some(home) = managed_settings::fenced_home(
        "live_module_starts_and_reports_folders_it_cannot_make_private",
        HANG_GUARD,
    )
    .await
    else {
        return;
    };
    let data_home = cortexkit_test_support::fenced_subc_env_dir(&home, "XDG_DATA_HOME");
    let module = cerebellum_core::format_floor::module_directory(&data_home);
    let folders = [
        module.clone(),
        module.join("journal"),
        module.join("browser"),
    ];
    for folder in &folders {
        fs::create_dir_all(folder).unwrap();
    }
    for folder in &folders {
        keep_from_being_made_private(folder);
    }

    let (mut daemon, connection) = start_live_daemon_with_browser(false, home).await;
    let mut client = connect_client(&connection).await;
    managed_settings::record_phase("waiting for module registration in the catalog");
    wait_for_cerebellum_catalog(&mut client).await;
    let failures = private_state_failures(&mut client).await;
    // An elevated user can still make some of them private, so look at the
    // folders themselves for the number that health must give.
    let open = folders
        .iter()
        .filter(|folder| cortexkit_lease::verify_private(folder).is_err())
        .count();
    assert!(open > 0, "the setup must keep a folder from being private");
    assert_eq!(failures, open);

    managed_settings::record_phase("saving a permission");
    let store = FilesystemAgentGrantStorage::production().unwrap();
    assert!(store.path().starts_with(&module), "{:?}", store.path());
    let error = store.save(&AgentGrantStoreState::default()).unwrap_err();
    assert!(
        error.to_string().contains("create directory"),
        "the folder check must be what refuses: {error}"
    );
    assert!(!store.path().exists());
    drop(client);
    daemon.stop().await;
}

/// The module takes a start lock before it registers. A lock file that an
/// elevated start left behind belongs to Administrators, and the user may not be
/// allowed to change that. The module must start with it and report it.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_module_starts_with_a_start_lock_it_cannot_make_private() {
    let Some(home) = managed_settings::fenced_home(
        "live_module_starts_with_a_start_lock_it_cannot_make_private",
        HANG_GUARD,
    )
    .await
    else {
        return;
    };
    let data_home = cortexkit_test_support::fenced_subc_env_dir(&home, "XDG_DATA_HOME");
    let browser = cerebellum_core::format_floor::module_directory(&data_home).join("browser");
    fs::create_dir_all(&browser).unwrap();
    let lock = browser.join(".ck-cerebellum-module.flock");
    fs::write(&lock, b"").unwrap();

    let given = change_access(&lock, &["/setowner", "*S-1-5-32-544"]);
    assert!(
        given || std::env::var_os("GITHUB_ACTIONS").is_none(),
        "the hosted runner must be able to change the owner"
    );
    let user = cerebellum_windows::current_process_token_user_sid().unwrap();
    let user = format!("*{user}:M");
    let access = ["/inheritance:r", "/grant:r", &user, "*S-1-1-0:RX"];
    assert!(change_access(&lock, &access));
    if !given {
        managed_settings::record_phase(&format!(
            "{}NOT VERIFIED: a start lock owned by Administrators, which needs an elevated token",
            managed_settings::DIAGNOSTIC_PREFIX
        ));
    }
    // An owner may always change the list, and an elevated user counts as one for
    // a file that belongs to Administrators. This entry takes that right away.
    assert!(change_access(&lock, &["/grant", "*S-1-3-4:RX"]));

    let (mut daemon, connection) = start_live_daemon_with_browser(false, home).await;
    let mut client = connect_client(&connection).await;
    managed_settings::record_phase("waiting for module registration in the catalog");
    wait_for_cerebellum_catalog(&mut client).await;
    let failures = private_state_failures(&mut client).await;
    // An elevated user can have ways left to make the file private. Then health
    // has nothing to report, so read the file itself for the number to expect.
    let open = cortexkit_lease::verify_private(&lock).is_err();
    assert!(
        open || given,
        "the setup must keep the lock from being private"
    );
    assert_eq!(failures, usize::from(open));
    drop(client);
    daemon.stop().await;
}

struct LiveDaemonGuard {
    task: Option<JoinHandle<Result<(), subc_daemon::bootstrap::BootstrapError>>>,
    directory: PathBuf,
    /// False for homes that `fenced_home` created in the parent test process.
    owns_directory: bool,
    /// Where the daemon writes everything the spawned module printed.
    module_output: PathBuf,
}

impl LiveDaemonGuard {
    async fn stop(&mut self) {
        if let Some(task) = self.task.as_mut() {
            task.abort();
            let result = timeout(HANG_GUARD, task)
                .await
                .expect("live daemon task did not stop after cancellation");
            self.task = None;
            match result {
                Err(error) if error.is_cancelled() => {}
                Err(error) => panic!("live daemon task failed: {error}"),
                Ok(Err(error)) => panic!("live daemon failed: {error}"),
                Ok(Ok(())) => panic!("live daemon exited before cancellation"),
            }
        }
        self.remove_owned_directory()
            .expect("remove stopped live daemon's scratch directory");
    }

    fn remove_owned_directory(&mut self) -> std::io::Result<()> {
        if std::mem::take(&mut self.owns_directory) {
            fs::remove_dir_all(&self.directory)?;
        }
        Ok(())
    }
}

impl Drop for LiveDaemonGuard {
    fn drop(&mut self) {
        // A live test that fails has usually watched the module die: the daemon
        // log says only that it "exited abnormally (crash) exit_code=Some(1)",
        // and the reason is the `Error: ...` line std printed to the module's
        // stderr when `main` returned an error. The daemon captures that stream
        // into the scratch directory. Print it while the panic is unwinding
        // so libtest shows it beside the assertion that failed.
        if std::thread::panicking() {
            eprintln!(
                "{}",
                module_output_report(&self.module_output, Duration::from_secs(2))
            );
        }
        if let Some(task) = &self.task {
            task.abort();
            // Drop cannot wait for cancellation. Leave an owned directory in
            // place if the task can still be using it.
            if !task.is_finished() {
                return;
            }
        }
        if let Err(error) = self.remove_owned_directory() {
            eprintln!(
                "could not remove live daemon scratch directory {}: {error}",
                self.directory.display()
            );
        }
    }
}

/// What the spawned module wrote to stdout and stderr, for a failure report.
///
/// The module writes nothing to either stream in normal operation, so any text
/// here is the module's own account of why it stopped. The daemon copies the
/// child's output into the file from a background task, line by line, so the
/// last line can land a moment after the test has already seen the module's
/// connection close; waiting up to `wait` for a non-empty file covers that.
/// The guard only waits on a test that is already failing.
fn module_output_report(path: &Path, wait: Duration) -> String {
    let deadline = std::time::Instant::now() + wait;
    let captured = loop {
        let text = fs::read_to_string(path).unwrap_or_default();
        if !text.trim().is_empty() || std::time::Instant::now() >= deadline {
            break text;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if captured.trim().is_empty() {
        format!(
            "---- spawned module output ({}) ----\n(the module wrote nothing)",
            path.display()
        )
    } else {
        format!(
            "---- spawned module output ({}) ----\n{}",
            path.display(),
            captured.trim_end()
        )
    }
}

/// The browser surface survives the real daemon splice.
///
/// Asserted against the DAEMON's catalogue rather than the manifest builder's
/// output: the difference is between advertising a surface and the daemon
/// accepting one. A tool the daemon declined would be absent here while every
/// local manifest test stayed green.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    windows_agent_browser_reviewed
))]
async fn live_daemon_registers_the_browser_surface_when_a_browser_is_configured() {
    let Some(home) = managed_settings::fenced_home(
        "live_daemon_registers_the_browser_surface_when_a_browser_is_configured",
        HANG_GUARD,
    )
    .await
    else {
        return;
    };
    let (mut daemon, connection) = start_live_daemon_with_browser(true, home).await;
    let mut client = connect_client(&connection).await;

    let catalog = wait_for_cerebellum_catalog(&mut client).await;
    let ClientControlResponse::CatalogList { modules, .. } = catalog else {
        panic!("expected catalog.list response");
    };
    let entry = modules
        .iter()
        .find(|module| module.module_id == MODULE_ID)
        .expect("real subc catalog must contain cerebellum");

    let Some(tools) = entry.roles.iter().find_map(|role| match role {
        ProviderRole::ToolProvider { tools, .. } => Some(tools),
        _ => None,
    }) else {
        panic!("cerebellum must register as a tool provider");
    };
    let registered: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();

    for expected in [
        "browser.launch",
        "browser.status",
        "browser.close",
        "browser.navigate",
        "browser.snapshot",
        "browser.click",
        "browser.screenshot",
        "browser.click_point",
        "browser.scroll",
        "browser_use",
    ]
    .into_iter()
    .chain(tools_without_a_browser())
    {
        assert!(
            registered.contains(&expected),
            "the daemon's catalogue is missing {expected}: {registered:?}"
        );
    }
    // The test build has no release signing attestation, so it admits no computer tool.
    assert!(
        registered.iter().all(|name| !name.starts_with("computer")),
        "a build with no release signing attestation offered a computer tool: {registered:?}"
    );

    // Typing ordinary form values is a production browser capability.
    assert!(registered.contains(&"browser.type"), "{registered:?}");

    assert_eq!(
        registered.len(),
        11 + tools_without_a_browser().len(),
        "expected ten browser tools, the flat browser_use adapter, and the tools that need no \
         browser: {registered:?}"
    );

    // The catalog is static. A bind also requires the service to have
    // accepted the managed settings, without starting Chrome.
    managed_settings::record_phase("binding the browser route with Automatic selected");
    let _route = open_live_route(&mut client).await;

    // Close the client before the daemon and module guards are dropped so the
    // daemon can release the route deterministically.
    drop(client);
    daemon.stop().await;
}

/// Give the in-process daemon somewhere to say what it saw.
///
/// `bootstrap::run_with_config` installs no tracing subscriber (a library must
/// not fight the host's), and `tracing` discards every event when none is
/// installed, so a daemon booted by these tests emits nothing: a bind the
/// daemon refused and a bind it never received read identically. The test
/// writer keeps the lines under libtest's capture, so they surface only when a
/// test fails, beside the client-side string that was previously the only
/// evidence that could exist.
fn install_daemon_trace_subscriber() {
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_test_writer()
            .try_init();
    });
}

fn live_module_binary() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_ck-cerebellum")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_ck-cerebellum")))
}

fn assert_fits_managed_settings_capture(binary: &Path) {
    const CAPTURE_LIMIT: u64 = 512 * 1024 * 1024;
    // Leave 25% headroom below subc-daemon's executable hash limit so growth
    // fails here instead of leaving the module waiting for a settings view.
    const FIXTURE_BUDGET: u64 = CAPTURE_LIMIT * 3 / 4;
    let size = fs::metadata(binary)
        .unwrap_or_else(|err| panic!("stat live module fixture {}: {err}", binary.display()))
        .len();
    assert!(
        size <= FIXTURE_BUDGET,
        "live module fixture {} is {size} bytes, above the 384 MiB budget for the daemon's \
         512 MiB managed-settings capture limit; build tests with [profile.test] \
         debug = \"line-tables-only\" and check for CARGO_PROFILE_TEST_DEBUG overrides",
        binary.display()
    );
}

#[test]
fn managed_settings_fixture_fits_daemon_capture_limit() {
    assert_fits_managed_settings_capture(&live_module_binary());
}

#[test]
fn managed_settings_timeout_reports_only_complete_checkpoints() {
    let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-settings-phase-report");
    let log = scratch.path().join("phases");
    fs::write(&log, "").unwrap();
    assert_eq!(
        managed_settings::last_phase(&log),
        "child did not record entry into the exact test"
    );

    fs::write(
        &log,
        "entered exact child test\nopening a route\nrequesting",
    )
    .unwrap();
    assert_eq!(managed_settings::last_phase(&log), "opening a route");

    fs::write(&log, "opening a route\nchild finished its test body\n").unwrap();
    assert_eq!(
        managed_settings::last_phase(&log),
        "child finished its test body"
    );
}

/// Start the real daemon, optionally giving the spawned module a browser
/// configuration in its isolated home.
///
/// The isolated HOME supplies the startup settings without depending on what
/// is configured on the machine running the test.
async fn start_live_daemon_with_browser(
    browser: bool,
    directory: PathBuf,
) -> (LiveDaemonGuard, subc_transport::ConnectionInfo) {
    install_daemon_trace_subscriber();
    let module_env = support::fenced_module_env(&directory);
    let config_home = cortexkit_test_support::fenced_subc_env_dir(&directory, "XDG_CONFIG_HOME");
    let data_home = cortexkit_test_support::fenced_subc_env_dir(&directory, "XDG_DATA_HOME");
    let connection_file_path = directory.join("subc-connection.json");
    let binary = live_module_binary();
    managed_settings::record_phase("checking and staging the module executable");
    assert_fits_managed_settings_capture(&binary);
    let binary = cortexkit_test_support::ckdev_binary(binary);
    let binary = support::daemon_binary("ckdev-cerebellum", binary);
    // Pay the first-exec cost of a freshly built binary before the registration
    // deadline starts.  macOS validates a newly written executable's signature on
    // its first exec and caches the result: measured 5-22s for the first run of a
    // fresh copy of this binary, and 0.00s for every run afterwards. Cargo
    // rebuilds ck-cerebellum, and the test daemon's first exec used to put that
    // validation inside the registration deadline. The test first gives the
    // binary a content-addressed ckdev copy so this test process never launches
    // a production-named image or a hard link to a concurrently rebuilt binary.
    // The module exits immediately without --subc, so this costs nothing once
    // the binary is already validated.
    managed_settings::record_phase("warming the staged module executable");
    let mut command = tokio::process::Command::new(&binary);
    command
        .envs(cortexkit_test_support::fenced_subc_daemon_env(&directory))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    let _ = cerebellum_windows::spawn::status_tokio_command(&mut command).await;
    #[cfg(not(windows))]
    let _ = command.status().await;

    managed_settings::record_phase("preparing the isolated daemon configuration");
    if browser {
        let config_dir = config_home.join("cortexkit");
        fs::create_dir_all(&config_dir).expect("create isolated module config directory");
        fs::write(
            config_dir.join("cerebellum.jsonc"),
            serde_json::to_vec(&json!({
                "browser": {
                    "mode": "automatic",
                    "launch_handshake_deadline_ms": 10_000,
                    "termination_grace_period_ms": 5_000,
                    "browser_idle_timeout_ms": 60_000,
                    "browser_exit_observation_deadline_ms": 5_000,
                    "navigation_settle_deadline_ms": 10_000
                }
            }))
            .unwrap(),
        )
        .expect("write isolated browser configuration");
    }

    // The daemon names the capture file `<module id>.stderr.log` inside this
    // directory, and it holds both of the child's output streams.
    let run = data_home.join("cortexkit/run");
    let capture_logs_dir = run.join("logs");
    let daemon_config_path = directory.join("subc.jsonc");
    fs::write(
        &daemon_config_path,
        serde_json::to_vec(&json!({
            "version": 1,
            "modules": {
                MODULE_ID: {
                    "program": binary,
                    // The daemon inherits the runner's environment. Explicitly
                    // fence every directory root so the child cannot discover
                    // installed modules or configuration in the operator's homes.
                    "env": module_env,
                    "reserved": true,
                }
            }
        }))
        .unwrap(),
    )
    .expect("write isolated subc daemon configuration");
    let daemon_config = subc_daemon::bootstrap::BootstrapConfig::new(&connection_file_path, 0)
        .with_privacy_trampoline(support::privacy_trampoline())
        .with_daemon_config_path(&daemon_config_path)
        .expect("load isolated subc daemon configuration")
        // Keep the daemon's run files in the same fence as the child so the
        // guard can find captured output even when startup fails.
        .with_live_children_record(run.join("live-children.json"))
        .with_machine_id_path(data_home.join("cortexkit/machine-id"))
        .with_capture_logs_dir(&capture_logs_dir)
        // Same reason, one file over: the terminal journal also defaults into
        // the daemon's own run dir, where the live daemon appends every
        // module exit and `ck module terminals` reads them. A fixture module
        // that exits abnormally here must not land beside the real ones.
        .with_terminal_journal_path(run.join("terminals.jsonl"));
    fs::create_dir_all(data_home.join("cortexkit")).unwrap();
    let daemon_config = daemon_config
        .with_config_store_root(data_home.join("cortexkit/config-store"))
        .unwrap();
    managed_settings::record_phase("starting the daemon and waiting for its connection file");
    let daemon = LiveDaemonGuard {
        task: Some(tokio::spawn(subc_daemon::bootstrap::run_with_config(
            daemon_config,
        ))),
        directory,
        owns_directory: false,
        module_output: capture_logs_dir.join(format!("{MODULE_ID}.stderr.log")),
    };

    // Same reasoning as `wait_for_cerebellum_catalog`: this is a startup race
    // against a real daemon process, not a network operation, so the bound is
    // generous and only decides how long a genuinely broken boot takes to fail.
    let connection = timeout(managed_settings::remaining_wait(HANG_GUARD), async {
        loop {
            if let Ok(connection) = connection_file::read(&connection_file_path) {
                break connection;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("real subc daemon must publish a connection file");

    (daemon, connection)
}

/// A guard-owned scratch directory name for tests that stand in for the daemon.
/// The process id and counter keep concurrent tests separate even when their
/// timestamps are the same.
fn live_daemon_directory(nonce: u128) -> PathBuf {
    static LIVE_DAEMONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = LIVE_DAEMONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "cerebellum-conformance-{}-{sequence}-{nonce}",
        std::process::id()
    ))
}

/// Two live daemons started at the same clock reading get different
/// directories. Sharing one makes the second daemon defer to the first and
/// leaves its test talking to a daemon that another test owns and tears down.
#[test]
fn live_daemons_started_at_the_same_instant_get_separate_directories() {
    let first = live_daemon_directory(1_790_000_000_000_000_000);
    let second = live_daemon_directory(1_790_000_000_000_000_000);
    assert_ne!(
        first, second,
        "two live daemons with the same timestamp were given one directory"
    );
}

#[tokio::test]
async fn live_daemon_stop_joins_before_removing_the_directory() {
    use std::future::{pending, Future};
    use std::task::{Context, Waker};

    let directory = live_daemon_directory(0);
    fs::create_dir(&directory).expect("create a scratch directory");
    let (started, running) = tokio::sync::oneshot::channel();
    let mut daemon = LiveDaemonGuard {
        task: Some(tokio::spawn(async move {
            started.send(()).unwrap();
            pending().await
        })),
        directory: directory.clone(),
        owns_directory: true,
        module_output: directory.join(format!("{MODULE_ID}.stderr.log")),
    };
    timeout(HANG_GUARD, running)
        .await
        .expect("stand-in daemon task did not start")
        .expect("stand-in daemon task dropped its startup signal");

    // On this single-thread runtime, one poll requests cancellation but does
    // not let the daemon task run again to finish it.
    let mut stop = std::pin::pin!(daemon.stop());
    let first_poll = stop.as_mut().poll(&mut Context::from_waker(Waker::noop()));
    assert!(
        directory.is_dir(),
        "stop removed the directory before the daemon task could finish"
    );
    assert!(first_poll.is_pending(), "stop returned before joining");
    stop.await;
    assert!(!directory.exists(), "stop did not remove the directory");
}

/// Set only in the child process that
/// `a_failing_live_test_prints_what_the_module_wrote` starts, which is meant to
/// fail.
const FAILING_LIVE_CHILD: &str = "CEREBELLUM_CONFORMANCE_FAILING_LIVE_CHILD";

/// A failing live test prints what the module wrote, so a module that exited
/// with an error names the error instead of leaving only the daemon's
/// "exited abnormally" line.
///
/// The report is printed by the guard's `Drop` while a panic unwinds, and
/// libtest only shows a test's output when the test fails, so the property can
/// only be observed from outside a failing test. This test therefore runs
/// itself again as a child that holds a guard over a stand-in capture file and
/// panics, and reads the child's output the way a CI log would show it.
#[test]
fn a_failing_live_test_prints_what_the_module_wrote() {
    const MODULE_ERROR: &str = "Error: Message(\"egress channel closed\")";
    if std::env::var_os(FAILING_LIVE_CHILD).is_some() {
        let directory = live_daemon_directory(0);
        fs::create_dir(&directory).expect("create a scratch directory");
        let module_output = directory.join(format!("{MODULE_ID}.stderr.log"));
        fs::write(
            &module_output,
            format!("2026-09-29T22:35:29.498Z {MODULE_ERROR}\n"),
        )
        .expect("write a stand-in capture file");
        let _guard = LiveDaemonGuard {
            task: None,
            directory,
            owns_directory: true,
            module_output,
        };
        panic!("a live test failing while the module's output is on disk");
    }

    let mut command =
        std::process::Command::new(std::env::current_exe().expect("test binary path"));
    command
        .args([
            "--exact",
            "a_failing_live_test_prints_what_the_module_wrote",
            "--test-threads=1",
        ])
        .env(FAILING_LIVE_CHILD, "1");
    #[cfg(windows)]
    let output = cerebellum_windows::spawn::capture_command(&mut command);
    #[cfg(not(windows))]
    let output = command.output();
    let output = output.expect("run the failing child");
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // A filter that matched nothing would also leave no report, having tested
    // nothing; the child must have run the one test and failed it.
    assert!(
        !output.status.success() && shown.contains("1 failed"),
        "the child was meant to fail exactly one test:\n{shown}"
    );
    assert!(
        shown.contains(MODULE_ERROR),
        "a failing live test must show the module's own error line:\n{shown}"
    );

    // An empty capture says so, rather than printing a header over nothing
    // that reads like truncated output.
    let directory = live_daemon_directory(0);
    fs::create_dir(&directory).expect("create a scratch directory");
    let silent = directory.join(format!("{MODULE_ID}.stderr.log"));
    fs::write(&silent, "").expect("write an empty capture file");
    let nothing = module_output_report(&silent, Duration::ZERO);
    let _ = fs::remove_dir_all(&directory);
    assert!(
        nothing.contains("(the module wrote nothing)"),
        "an empty capture must say so: {nothing}"
    );
}

async fn connect_client(connection: &subc_transport::ConnectionInfo) -> TcpStream {
    let endpoint = connection
        .endpoints
        .first()
        .expect("real daemon must publish an endpoint");
    let mut stream = TcpStream::connect(format!("{}:{}", endpoint.host, endpoint.port))
        .await
        .expect("connect to real subc daemon");
    authenticate_client(&mut stream, connection, Duration::from_secs(5))
        .await
        .expect("authenticate client against real subc daemon");
    stream
}

async fn send_control_request(
    stream: &mut TcpStream,
    corr: u64,
    request: ClientControlRequest,
) -> Frame {
    let frame = Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        0,
        0,
        corr,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    write_frame(stream, &frame)
        .await
        .expect("write control request to real subc");
    timeout(
        managed_settings::remaining_wait(HANG_GUARD),
        read_frame(stream),
    )
    .await
    .expect("real subc response deadline")
    .expect("read real subc response")
    .expect("real subc connection remains open")
}

/// Poll until cerebellum registers, not just until its installed entry appears.
///
/// The bound is wall-clock rather than an iteration count.  An iteration count
/// silently encodes an assumption about how long one poll takes, and this test
/// spawns a real daemon and a real module process while the rest of the
/// workspace suite competes for the same cores -- exactly when a poll is
/// slowest.  A generous wall-clock deadline costs nothing on an idle machine
/// (the loop returns as soon as the module registers) and still fails a genuinely
/// unregistrable module, just later.
async fn wait_for_cerebellum_catalog(stream: &mut TcpStream) -> ClientControlResponse {
    let deadline = std::time::Instant::now() + managed_settings::remaining_wait(HANG_GUARD);
    for corr in 10.. {
        if std::time::Instant::now() >= deadline {
            break;
        }
        let frame = send_control_request(
            stream,
            corr,
            ClientControlRequest::CatalogList {
                module_id: Some(MODULE_ID.to_string()),
            },
        )
        .await;
        assert_eq!(frame.header.ty, FrameType::Response);
        let response: ClientControlResponse = serde_json::from_slice(&frame.body).unwrap();
        if let ClientControlResponse::CatalogList { modules, .. } = &response {
            if modules.iter().any(|module| {
                module.module_id == MODULE_ID && module.state == Some(CatalogState::Running)
            }) {
                return response;
            }
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("real subc did not register cerebellum before the deadline");
}

async fn open_live_route(stream: &mut TcpStream) -> (u16, u32) {
    // Registration makes the module visible in the catalog before it has
    // installed managed settings. Retry only that startup refusal.
    let response = timeout(managed_settings::remaining_wait(HANG_GUARD), async {
        // Use a separate correlation-ID range from wait_for_cerebellum_catalog.
        const FIRST_BIND_CORR: u64 = 1_u64 << 32;
        let mut corr = FIRST_BIND_CORR;
        loop {
            let response = send_control_request(
                stream,
                corr,
                ClientControlRequest::RouteOpen {
                    busy_refusals: None,
                    role_versions: None,
                    target: RouteTarget::ToolProvider {
                        module_id: MODULE_ID.to_string(),
                    },
                    identity: BindIdentity::new("conformance", "conversation-live"),
                    consumer_identity: None,
                    consumer_capabilities: None,
                    admission_facts: None,
                    scope: None,
                },
            )
            .await;
            if response.header.ty != FrameType::Error
                || !serde_json::from_slice::<subc_protocol::ErrorBody>(&response.body)
                    .is_ok_and(|error| error.code == "not_ready")
            {
                return response;
            }
            if corr == FIRST_BIND_CORR {
                managed_settings::record_phase("route bind returned not_ready; retrying");
            }
            corr += 1;
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("cerebellum did not become ready to bind a route before the deadline");
    assert_eq!(
        response.header.ty,
        FrameType::Response,
        "route.open failed: {}",
        String::from_utf8_lossy(&response.body)
    );
    match serde_json::from_slice::<ClientControlResponse>(&response.body).unwrap() {
        ClientControlResponse::RouteOpen {
            route_channel,
            route_epoch,
            ..
        } => (route_channel, route_epoch),
        other => panic!("expected route.open response, got {other:?}"),
    }
}

#[tokio::test]
async fn live_route_waits_for_managed_settings_after_registration() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let daemon = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut first_corr = None;
        // Hold back readiness until the caller has seen the startup refusal.
        for (ty, body) in [
            (
                FrameType::Error,
                json!({"code":"not_ready","message":"Cerebellum is waiting for managed settings"}),
            ),
            (
                FrameType::Response,
                json!({"op":"route.open","route_channel":23,"route_epoch":42}),
            ),
        ] {
            let request = read_frame(&mut stream).await.unwrap().unwrap();
            assert_eq!(request.header.ty, FrameType::Request);
            let body_request: ClientControlRequest = serde_json::from_slice(&request.body).unwrap();
            assert!(matches!(
                body_request,
                ClientControlRequest::RouteOpen { .. }
            ));
            if let Some(corr) = first_corr.replace(request.header.corr) {
                assert_ne!(corr, request.header.corr);
            }
            let response = Frame::build(
                ty,
                cerebellum::control_flags(),
                0,
                0,
                request.header.corr,
                serde_json::to_vec(&body).unwrap(),
            )
            .unwrap();
            write_frame(&mut stream, &response).await.unwrap();
        }
    };
    let (route, ()) = tokio::join!(open_live_route(&mut client), daemon);
    assert_eq!(route, (23, 42));
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    windows_agent_browser_reviewed
))]
async fn send_live_tool_request(
    stream: &mut TcpStream,
    (channel, epoch): (u16, u32),
    corr: u64,
    arguments: Value,
) -> Frame {
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&json!({
            "name": "browser_use",
            "arguments": arguments,
        }))
        .unwrap(),
    )
    .unwrap();
    write_frame(stream, &frame)
        .await
        .expect("write live capability request");
    timeout(
        managed_settings::remaining_wait(HANG_GUARD),
        read_frame(stream),
    )
    .await
    .expect("live capability response deadline")
    .expect("read live capability response")
    .expect("real subc connection remains open")
}

#[cfg(feature = "test-observer")]
#[tokio::test]
async fn feature_gated_identity_observer_records_resolved_facts() {
    use cerebellum::take_test_observations;
    use cerebellum_core::identity::{RouteIdentity, SessionKind};

    let _ = take_test_observations();
    let identity = RouteIdentity::from_accepted_bind(
        &BindIdentity::new("conformance", "observer-conversation"),
        &Some(Principal::Direct),
        Some(&json!({
            "agentProjectId": "pj-observer",
            "sessionKind": "subagent",
        })),
    );
    let resolution = identity.resolve_profile();
    assert_eq!(resolution.profile_disposition.as_str(), "disposable");
    let observations = take_test_observations();
    assert!(observations.iter().any(|observation| {
        observation.conversation_key == "observer-conversation"
            && observation.agent_project_id == "pj-observer"
            && observation.session_kind == SessionKind::Subagent
            && observation.logical_profile_key
                == Some((
                    "pj-observer".to_string(),
                    "observer-conversation".to_string(),
                ))
    }));
}

/// A computer capability is served by the computer plane, not the browser one.
///
/// The two planes share a request envelope and nothing else, so a computer
/// capability that fell through to the browser handler would come back as an
/// unknown method -- a refusal naming the wrong subsystem, and indistinguishable
/// from the module not having the capability at all.
///
/// A scripted pair of instances gives the computer plane a distinctive refusal
/// to send without asking ScreenCaptureKit for the host's windows.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_computer_capability_reaches_the_computer_plane() {
    use cerebellum::computer_capability::apps::TargetResolver;
    use cerebellum::management::ManagementPlane;
    use cerebellum_computer::platform::{TargetCandidate, TargetResolution};
    use std::sync::Arc;

    struct TwoInstances;

    impl TargetResolver for TwoInstances {
        fn resolve(&self, bundle_identity: &str) -> TargetResolution {
            assert_eq!(bundle_identity, "com.example.App");
            TargetResolution::Ambiguous(vec![
                TargetCandidate {
                    pid: 101,
                    window_count: 2,
                },
                TargetCandidate {
                    pid: 202,
                    window_count: 3,
                },
            ])
        }
    }

    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let mut planes = cerebellum::Planes::new(Arc::new(cerebellum_core::health::HealthState::new()));
    planes.management = Arc::new(ManagementPlane::new(Arc::new(TwoInstances)));
    planes.computer_admitted = cerebellum::test_admitted_computer_capabilities();
    let request = json!({
        "name": "computer.wait",
        "arguments": {
            "app": "com.example.App",
            "predicate": {
                "kind": "element_present",
                "element": {"Identifier": "ready"},
            },
            "timeout_ms": 5,
        },
    });
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        6,
        1,
        101,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();

    cerebellum::handle_tool_request_for_test_with_planes(frame, &tx, &planes)
        .await
        .unwrap();

    let response = rx.recv().await.expect("a response frame");
    let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();

    // The check-only session reading may stop the call before target resolution.
    if body["outcome"] == "screen_locked" {
        return;
    }
    assert_eq!(body["outcome"], "ambiguous", "{body}");
    assert_eq!(body["bundle_identity"], "com.example.App", "{body}");
    assert_eq!(
        body["instances"],
        json!([
            {"pid": 101, "window_count": 2},
            {"pid": 202, "window_count": 3},
        ]),
        "{body}"
    );
}

#[cfg(target_os = "macos")]
async fn one_reply(request: Value, admitted: Option<&[&str]>, channel: u16) -> Frame {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        channel,
        1,
        102,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    match admitted {
        Some(admitted) => {
            cerebellum::handle_tool_request_for_test_admitting(frame, &tx, &health_state, admitted)
                .await
                .unwrap()
        }
        None => cerebellum::handle_tool_request_for_test(frame, &tx, &health_state)
            .await
            .unwrap(),
    }
    rx.recv().await.expect("exactly one reply frame")
}

/// A retired computer capability is refused with a typed route error, never a
/// panic and never an empty reply.
///
/// `click`, `screenshot`, `move`, `drag` and `scroll` were served before, so
/// callers and published vocabularies name them; the module must still answer
/// them. A capability the current vocabulary carries but nothing serves yet is
/// refused as not admitted, which tells the caller it exists and is withheld.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn every_retired_or_unserved_computer_name_gets_a_typed_refusal() {
    for (name, code) in [
        ("computer.click", "unknown_tool"),
        ("computer.screenshot", "unknown_tool"),
        ("computer.move", "unknown_tool"),
        ("computer.drag", "unknown_tool"),
        ("computer.scroll", "unknown_tool"),
        ("computer.press_element", "capability_not_admitted"),
        ("computer.takeover_move", "capability_not_admitted"),
    ] {
        let reply = one_reply(json!({"name": name, "arguments": {}}), None, 7).await;
        assert_eq!(reply.header.ty, FrameType::Error, "{name}");
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body["code"], code, "{name}: {body}");
    }
    // Through the flat tool the retired names are not actions at all.
    for action in [
        "click",
        "screenshot",
        "move",
        "drag",
        "scroll",
        "open_target",
    ] {
        let reply = one_reply(
            json!({"name": "computer_use", "arguments": {"action": action}}),
            None,
            7,
        )
        .await;
        assert!(!reply.body.is_empty(), "{action} answered with nothing");
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        let text = body.to_string();
        assert!(
            text.contains("invalid_request") && text.contains("unsupported_value"),
            "{action}: {body}"
        );
    }
}

/// A served keystroke capability cannot be served when its review gate
/// withholds it.
///
/// The request is valid enough to reach compose authority if the admission check
/// is removed, so an argument refusal cannot make this tripwire pass by accident.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_unadmitted_keystroke_is_refused_before_its_serving_handler() {
    let reply = one_reply(
        json!({
            "name": "computer.keys",
            "arguments": {"keys": ["s"], "target": "com.example.App"},
        }),
        Some(&[]),
        8,
    )
    .await;
    let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    // The same code the browser plane answers for a withheld tool: one
    // meaning, one spelling, on both planes.
    assert_eq!(
        body["code"], "capability_not_admitted",
        "an unadmitted keystroke reached its serving handler: {body}"
    );
    assert_ne!(body["outcome"], "no_lease");
}

/// A capability the release gates withhold is not served on request.
///
/// Advertisement derives from dispatchability, which stops the module offering
/// something it cannot serve. It does not stop the reverse: a build whose
/// release identifiers are unbound advertises nothing, and until this check
/// existed it still served a capability a caller named directly.
///
/// The manifest is not a secret. Every capability name is frozen in the action
/// vocabulary, so withholding one from the manifest hides nothing from a caller
/// who reads the vocabulary — it only hides it from one who looks at the
/// manifest. A gate that governs what the module SAYS rather than what it DOES
/// is not a gate.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_capability_the_release_gates_withhold_is_refused_at_dispatch() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
    let request = json!({
        "name": "computer.wait",
        "arguments": {
            "app": "com.example.App",
            "predicate": {
                "kind": "element_present",
                "element": {"Identifier": "ready"},
            },
            "timeout_ms": 5,
        },
    });
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        6,
        1,
        101,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();

    // Admitting nothing, which is what an unbound release build resolves to.
    cerebellum::handle_tool_request_for_test_admitting(frame, &tx, &health_state, &[])
        .await
        .unwrap();

    let response = rx.recv().await.expect("a response frame");
    let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();

    assert_eq!(
        body["code"], "capability_not_admitted",
        "a withheld capability was served on request: {body}"
    );
    assert_ne!(
        body["outcome"], "timeout",
        "the request reached wait handling despite the gate withholding it"
    );
}

/// Navigation is routable when browser support is configured, but a request has
/// no transport to drive until its route owns a ready browser session. The
/// refusal is therefore a session state rather than an unknown method.
///
/// Driven with a fully valid request so schema validation cannot satisfy the
/// assertion before session admission is reached.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn navigation_without_an_open_session_is_refused_at_the_wire() {
    let (tx, mut rx) = mpsc::channel::<Frame>(16);
    let health_state = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
    let request = json!({
        "name": "browser.navigate",
        "arguments": {
            "url": "https://example.com/",
            "intent": "probe",
            "wait": "none",
            "severity": { "tier": 1, "credential": false, "financial": false },
        },
    });
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        6,
        1,
        101,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();

    cerebellum::handle_tool_request_for_test(frame, &tx, &health_state)
        .await
        .unwrap();

    let response = rx.recv().await.expect("a response frame");
    let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();

    // Public observation is authorized by the baseline even without a stored
    // grant, so this request must reach the ready-session check.
    assert_eq!(body["outcome"], "no_session", "{body}");
    assert_eq!(body["detail"]["reason_code"], "no_session", "{body}");
    assert!(body.get("url_final").is_none(), "{body}");
}

/// Advertisement and dispatch agree about the browser surface.
///
/// Both sets are derived from the manifest rather than restated, so they cannot
/// drift: every advertised capability must be served, and every served
/// capability must be advertised. Both directions are checked because they fail
/// independently — a capability can be offered and refused, or served and never
/// offered, and neither implies the other.
#[test]
fn every_advertised_browser_tool_is_dispatchable_and_no_other_is() {
    let context = cerebellum::default_computer_context();
    let manifest = cerebellum::build_manifest_with_computer_plane("cerebellum", &context);

    let advertised: Vec<String> = manifest
        .provides
        .iter()
        .flat_map(|role| match role {
            subc_protocol::manifest::ProviderRole::ToolProvider { tools, .. } => {
                tools.iter().map(|tool| tool.name.clone()).collect()
            }
            _ => Vec::new(),
        })
        .filter(|name| name.starts_with("browser."))
        .collect();

    for name in &advertised {
        assert!(
            cerebellum::dispatchable_tool(name).is_some(),
            "{name} is advertised and would be refused at dispatch"
        );
    }

    // The reverse direction: every browser capability the parser recognises must
    // either be advertised, or refused at dispatch when it is not.
    for name in [
        "browser.navigate",
        "browser.click",
        "browser.click_point",
        "browser.snapshot",
        "browser.type",
        "browser.scroll",
    ] {
        if !advertised.iter().any(|a| a == name) {
            assert!(
                cerebellum::dispatchable_tool(name).is_none(),
                "{name} is not advertised yet dispatch would serve it"
            );
        }
    }
}

#[tokio::test]
async fn busy_signal_is_declared_and_anchored_to_a_gauge_the_health_report_emits() {
    use subc_protocol::manifest::{SelfSignalEffect, SelfSignalKind, SignalAnchor};
    let manifest = manifest::build(MODULE_ID);
    let signals = manifest.self_signals.expect("self-signals declared");
    assert_eq!(signals.len(), 3);
    for name in [
        "dispatch_heartbeat_restamp",
        "browser_session_idle_sweep",
        "route_requests_in_flight",
    ] {
        assert_eq!(
            signals.iter().filter(|signal| signal.name == name).count(),
            1
        );
    }
    let signal = signals
        .iter()
        .find(|signal| signal.name == "route_requests_in_flight")
        .unwrap();
    assert_eq!(signal.kind, SelfSignalKind::Busy);
    assert_eq!(signal.effect, SelfSignalEffect::Observe);
    assert!(signal.cadence.is_none());
    let SignalAnchor::HealthGauges { gauges } = &signal.anchored_to else {
        panic!("health gauge anchor")
    };
    assert_eq!(gauges, &["inFlightActions"]);
    let (tx, mut rx) = mpsc::channel(8);
    let request = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Passive, false),
        0,
        0,
        1,
        serde_json::to_vec(&ModuleControlRequest::HealthCheck {}).unwrap(),
    )
    .unwrap();
    let health = std::sync::Arc::new(cerebellum_core::health::HealthState::new());
    cerebellum::handle_control_request_for_test(request, &tx, &health)
        .await
        .unwrap();
    let reply = rx.recv().await.unwrap();
    let ModuleControlResponse::HealthCheck {
        metrics: Some(metrics),
        ..
    } = serde_json::from_slice(&reply.body).unwrap()
    else {
        panic!("health reply")
    };
    for gauge in gauges {
        assert_eq!(metrics[gauge].as_u64(), Some(0));
    }
}
