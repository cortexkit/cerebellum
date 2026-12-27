//! Held first replies use the production dispatcher and the published wire vectors.

use super::*;
use crate::test_support::HANG_GUARD;
use cortexkit_role_tool_provider::{result, HELD_REPLY_V1, TOOL_RESULT_V1_CAPABILITY};
use std::sync::atomic::Ordering;

#[path = "held_browser_tests.rs"]
pub(crate) mod held_browser_tests;
#[path = "held_program_card_tests.rs"]
mod program_card;

fn vectors() -> Value {
    serde_json::from_str(cortexkit_role_tool_provider::vectors::HELD_REPLY_V1_JSON).unwrap()
}

pub(crate) async fn exchange(planes: &Planes, channel: u16, corr: u64, body: Value) -> Frame {
    let (tx, mut rx) = mpsc::channel(16);
    handle_frame_for_test(request(channel, corr, body), &tx, planes)
        .await
        .unwrap();
    tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .expect("the provider must answer; consent may not park for 120 seconds")
        .unwrap()
}

async fn bind_held(planes: &Planes) {
    bind_head(planes).await;
    let mut bind = run_bind(run_stamp());
    if let ModuleControlRequest::RouteBind {
        consumer_capabilities,
        ..
    } = &mut bind
    {
        *consumer_capabilities = Some(vec![TOOL_RESULT_V1_CAPABILITY.into(), HELD_REPLY_V1.into()]);
    }
    assert_eq!(
        exchange(planes, 0, 2, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
}

pub(crate) fn decode(frame: Frame) -> Value {
    assert_eq!(
        frame.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&frame.body)
    );
    serde_json::from_slice(&frame.body).unwrap()
}

pub(crate) fn assert_held(reply: &Value, reason: &str) {
    assert_eq!(reply["held"]["reason"], reason, "{reply}");
    assert_ne!(reply["isError"], true, "{reply}");
    assert!(reply.get("errorCode").is_none(), "{reply}");
    let decoded: result::ToolResult = serde_json::from_value(reply.clone()).unwrap();
    result::validate(&decoded).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), *reply);
}

fn grant_request(key: Option<&str>) -> Value {
    let mut request = json!({"name":"browser_use","arguments":{
        "action":"open_grant","origins":["https://example.com"],"hazards":[]}});
    if let Some(key) = key {
        request["call_key"] = json!(key);
    }
    request
}

async fn late(planes: &Planes, channel: u16) -> Value {
    decode(
        exchange(
            planes,
            channel,
            50,
            json!({"name":"late_results","arguments":{"since":null}}),
        )
        .await,
    )
}

pub(crate) async fn late_key(planes: &Planes, channel: u16, key: &str) -> Value {
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let reply = late(planes, channel).await;
            if reply["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["call_key"] == key)
            {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the original held call settles")
}

async fn capture_waiting(planes: &Planes) {
    tokio::time::timeout(HANG_GUARD, async {
        // A login-capture consent can already be pending for this scope. Wait
        // until the capture has actually transferred to its detached task.
        while !planes.capture.is_detached() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the resumed capture reaches its login hold");
}

fn answered(id: &str, choice: &str) -> Value {
    json!({"elicitation_id":id,"state":"answered","answered_choice_id":choice})
}

/// The elapsed reading at which this computer accepts an answer now: the
/// suspend-inclusive clock that the planes' grant store reads.
fn accepted_now(store: &crate::agent_grants::AgentGrants) -> Value {
    json!(store.accepted_uptime_ms())
}

/// [`answered`] for a timed website choice, accepted on this computer now.
fn answered_accepted(planes: &Planes, id: &str, choice: &str) -> Value {
    website_answer(planes.management.agent_grants(), id, choice)
}

fn website_answer(store: &agent_grants::AgentGrants, id: &str, choice: &str) -> Value {
    let mut record = answered(id, choice);
    record["answered_at_ms"] = json!(store.now_ms());
    record["answered_uptime_ms"] = accepted_now(store);
    record
}

/// A `consent.await` reply that answers once the card is awaited. A timed
/// website answer reports when this computer accepted it, which can only be
/// read after the card was raised, so the reply is built at that moment.
fn accepted_on_await(
    planes: &Planes,
    id: &'static str,
    choice: &'static str,
) -> cingulate_client::Reply {
    let (called, waiting) = tokio::sync::oneshot::channel();
    let (approve, reply) = tokio::sync::oneshot::channel();
    let store = Arc::clone(planes.management.agent_grants());
    tokio::spawn(async move {
        if waiting.await.is_ok() {
            let _ = approve.send(website_answer(&store, id, choice));
        }
    });
    cingulate_client::Reply::Controlled { called, reply }
}

#[tokio::test]
async fn declared_consent_is_held_immediately_without_parking() {
    let consent = tests::ScriptedConsent::new();
    consent.raises("held-site");
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    bind_held(&planes).await;
    let reply = tokio::time::timeout(
        HANG_GUARD,
        exchange(&planes, 9, 3, grant_request(Some("held-site-key"))),
    )
    .await
    .expect("a held reply must not spend the 120-second consent park");
    let reply = decode(reply);
    assert_held(&reply, "consent");
    assert_eq!(reply["held"]["detail"]["ask_id"], "held-site");
    assert_eq!(reply["held"]["detail"]["origin"], "https://example.com");
    assert_eq!(reply["held"]["detail"]["kind"], "website_access_in_advance");
    assert!(planes.calls.has_pending_consents());
    assert!(!consent
        .methods()
        .iter()
        .any(|method| method == cingulate_client::wire::CONSENT_AWAIT));
    for scope in consent.script.scopes() {
        assert_eq!(scope.scope_ref, "head");
    }
}

#[tokio::test]
async fn undeclared_codemode_route_keeps_held_unsupported() {
    let consent = tests::ScriptedConsent::new();
    detach(&consent, "old-carrier");
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    bind_head(&planes).await;
    let mut bind = run_bind(run_stamp());
    if let ModuleControlRequest::RouteBind {
        consumer_capabilities,
        ..
    } = &mut bind
    {
        *consumer_capabilities = None;
    }
    exchange(&planes, 0, 2, serde_json::to_value(bind).unwrap()).await;
    let reply = decode(exchange(&planes, 9, 3, grant_request(Some("old-key"))).await);
    assert_eq!(
        reply,
        json!({
            "outcome": "held_unsupported",
            "detail": {
                "action": "open_grant",
                "ask_id": "old-carrier",
                "origin": "https://example.com",
                "step": "consent"
            },
            "remedy": "This step needs the person, and this program can't wait for them. Make this call directly, outside the program."
        })
    );
    assert!(!planes.calls.has_pending_consents());
}

#[tokio::test]
async fn declared_route_without_call_key_never_holds() {
    let consent = tests::ScriptedConsent::new();
    detach(&consent, "no-key");
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    bind_held(&planes).await;
    let reply = decode(exchange(&planes, 9, 3, grant_request(None)).await);
    assert!(reply.get("held").is_none(), "{reply}");
    assert_eq!(reply["errorCode"], "held_unsupported");
    assert!(!planes.calls.has_pending_consents());
}

async fn projected(
    facts: AcceptedBindFacts,
    caps: Vec<String>,
    mode: CallMode,
    tool: &str,
    keyed: bool,
    body: Value,
) -> Value {
    decode(projected_frame(facts, caps, mode, tool, keyed, body).await)
}

/// The response frame `send_tool_response` emits for `body`, sent as `tool` on
/// a route whose bind declared `caps` and whose call mode is `mode`.
async fn projected_frame(
    mut facts: AcceptedBindFacts,
    caps: Vec<String>,
    mode: CallMode,
    tool: &str,
    keyed: bool,
    body: Value,
) -> Frame {
    facts.consumer_capabilities = caps;
    facts.call_mode = mode;
    let (tx, mut rx) = mpsc::channel(1);
    let send = codemode::CALL_DETAIL.scope(
        std::cell::RefCell::new(Some(json!({"origin":"https://example.com"}))),
        tool_result::RESULT_BIND.scope(Some((tool.into(), facts)), async {
            send_tool_response(&tx, PROTOCOL_VERSION, 9, 3, 7, body)
                .await
                .unwrap();
        }),
    );
    if keyed {
        call_context::CALL_KEY
            .scope("projection-key".into(), send)
            .await;
    } else {
        send.await;
    }
    rx.recv().await.unwrap()
}

#[tokio::test]
async fn held_gate_uses_bind_declarations_not_call_mode_and_requires_tool_opt_in() {
    let facts = bound_run().await.routes.get(9, 3).unwrap();
    for case in vectors()["gating"].as_array().unwrap() {
        let caps: Option<Vec<String>> =
            serde_json::from_value(case["consumer_capabilities"].clone()).unwrap();
        for mode in [CallMode::Classic, CallMode::Codemode] {
            let reply = projected(
                facts.clone(),
                caps.clone().unwrap_or_default(),
                mode,
                "browser_use",
                true,
                json!({"outcome":"consent_pending","ask_id":"gate"}),
            )
            .await;
            assert_eq!(
                reply.get("held").is_some(),
                case["held"].as_bool().unwrap(),
                "{}: {reply}",
                case["name"]
            );
        }
    }
    let reply = projected(
        facts,
        vec![TOOL_RESULT_V1_CAPABILITY.into(), HELD_REPLY_V1.into()],
        CallMode::Codemode,
        "tool.withdraw",
        true,
        json!({"outcome":"consent_pending","ask_id":"gate"}),
    )
    .await;
    assert!(reply.get("held").is_none());
}

/// The body a route declaring both `tool-result/v1` and `held-reply/v1` gets
/// for the consent question in `the_four_held_reply_declaration_sets_get_exact_bodies`.
const HELD_ENVELOPE: &str = r#"{"content":[{"type":"text","text":"Waiting for the person to answer a consent question (ask_id gate)."}],"structuredContent":{"ask_id":"gate","kind":"website_access_in_advance","origin":"https://example.com","outcome":"consent_pending"},"held":{"reason":"consent","detail":{"ask_id":"gate","kind":"website_access_in_advance","origin":"https://example.com"}}}"#;

/// The refusal for a route declaring `tool-result/v1` without `held-reply/v1`.
const HELD_UNSUPPORTED: &str = r#"{"content":[{"type":"text","text":"Held unsupported.\nThis step needs the person, and this program can't wait for them. Make this call directly, outside the program."}],"structuredContent":{"detail":{"ask_id":"gate","origin":"https://example.com","step":"consent"},"outcome":"held_unsupported","remedy":"This step needs the person, and this program can't wait for them. Make this call directly, outside the program."},"isError":true,"errorCode":"held_unsupported"}"#;

/// Routes without a `tool-result/v1` reader get the plain `content/v1` refusal.
const HELD_UNSUPPORTED_CONTENT: &str = r#"{"detail":{"ask_id":"gate","origin":"https://example.com","step":"consent"},"outcome":"held_unsupported","remedy":"This step needs the person, and this program can't wait for them. Make this call directly, outside the program."}"#;

/// CONTRACT §4.1 pairs `held-reply/v1` with `tool-result/v1`: a held envelope
/// goes only to a route that declared both. Each declaration set gets one keyed
/// consent question on a codemode run route, and each body is pinned byte for
/// byte.
///
/// A route without `tool-result/v1` gets the plain `content/v1` refusal even
/// when it declares `held-reply/v1`; the held marker needs both declarations.
#[tokio::test]
async fn the_four_held_reply_declaration_sets_get_exact_bodies() {
    let facts = bound_run().await.routes.get(9, 3).unwrap();
    for (label, caps, expected) in [
        (
            "both",
            vec![
                TOOL_RESULT_V1_CAPABILITY.to_string(),
                HELD_REPLY_V1.to_string(),
            ],
            HELD_ENVELOPE,
        ),
        (
            "tool-result/v1 only",
            vec![TOOL_RESULT_V1_CAPABILITY.to_string()],
            HELD_UNSUPPORTED,
        ),
        (
            "held-reply/v1 only",
            vec![HELD_REPLY_V1.to_string()],
            HELD_UNSUPPORTED_CONTENT,
        ),
        ("neither", vec![], HELD_UNSUPPORTED_CONTENT),
    ] {
        let frame = projected_frame(
            facts.clone(),
            caps,
            CallMode::Codemode,
            "browser_use",
            true,
            json!({"outcome":"consent_pending","ask_id":"gate",
                "origin":"https://example.com","kind":"website_access_in_advance"}),
        )
        .await;
        assert_eq!(frame.header.ty, FrameType::Response, "{label}");
        assert_eq!(
            String::from_utf8_lossy(&frame.body),
            expected,
            "{label}: body differs"
        );
    }
}

#[tokio::test]
async fn production_held_replies_round_trip_published_vectors() {
    let facts = bound_run().await.routes.get(9, 3).unwrap();
    let vectors = vectors();
    for (outcome, vector_name) in [
        ("consent_pending", "held_consent"),
        ("login_pending", "held_login_handoff"),
        ("capture_pending", "held_login_capture"),
    ] {
        let expected = vectors["valid"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["name"] == vector_name)
            .unwrap();
        let expected: result::ToolResult =
            serde_json::from_value(expected["body"].clone()).unwrap();
        result::validate(&expected).unwrap();
        let reply = projected(facts.clone(), vec![TOOL_RESULT_V1_CAPABILITY.into(), HELD_REPLY_V1.into()], CallMode::Codemode, "browser_use", true,
            json!({"outcome":outcome,"ask_id":"opaque-ask","origin":"https://example.com","expires_in_ms":60000})).await;
        assert_held(&reply, &expected.held.unwrap().reason);
        assert_eq!(reply["held"]["detail"]["expires_in_ms"], 60000);
    }
    for case in vectors["valid"].as_array().unwrap() {
        let decoded: result::ToolResult = serde_json::from_value(case["body"].clone()).unwrap();
        result::validate(&decoded).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), case["body"]);
    }
    for case in vectors["invalid"].as_array().unwrap() {
        let decoded: result::ToolResult = serde_json::from_value(case["body"].clone()).unwrap();
        let problem = result::validate(&decoded).unwrap_err();
        assert_eq!(problem.member, case["member"]);
        assert_eq!(problem.reason, case["reason"]);
    }
    for case in vectors["decode_invalid"].as_array().unwrap() {
        assert!(serde_json::from_value::<result::ToolResult>(case["body"].clone()).is_err());
    }
}

#[tokio::test]
async fn declared_terminal_refusals_never_hold() {
    let facts = bound_run().await.routes.get(9, 3).unwrap();
    for outcome in [
        "consent_unavailable",
        "profile_busy",
        "resource_busy",
        "credential_form_submit",
        "financial_form_submit",
        "invalid_request",
        "call_mode_unsupported",
        "no_session",
        "capture_url_outside_domain",
    ] {
        let reply = projected(
            facts.clone(),
            vec![TOOL_RESULT_V1_CAPABILITY.into(), HELD_REPLY_V1.into()],
            CallMode::Codemode,
            "browser_use",
            true,
            json!({"outcome":outcome}),
        )
        .await;
        assert!(reply.get("held").is_none(), "{reply}");
        assert_eq!(reply["errorCode"], outcome);
    }
}

#[tokio::test]
async fn approved_consent_resumes_basal_call_and_keeps_cached_result_until_acknowledged() {
    let consent = tests::ScriptedConsent::new();
    consent.script.advertise_answer_uptime();
    consent.raises("approved-site");
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    bind_held(&planes).await;
    assert_held(
        &decode(exchange(&planes, 9, 3, grant_request(Some("site-approval"))).await),
        "consent",
    );
    consent.feed(json!([answered_accepted(
        &planes,
        "approved-site",
        "allow_30m"
    )]));
    let entries = late_key(&planes, 9, "site-approval").await;
    let entry = &entries["entries"][0];
    assert_eq!(entry["kind"], "result", "{entries}");
    assert_eq!(entry["custodian"], "reserved:basal");
    assert_eq!(entry["call_key"], "site-approval");
    assert_eq!(
        entry["result"]["structuredContent"]["outcome"], "granted",
        "{entries}"
    );
    assert_eq!(planes.calls.browser_request_count(), 0);
    let after_delivery = late(&planes, 9).await;
    // A pull is not an acknowledgement: the consumer may have lost it.
    assert_eq!(
        after_delivery["entries"][0]["result"]["structuredContent"]["outcome"], "granted",
        "{after_delivery}"
    );
    let acked = decode(
        exchange(
            &planes,
            9,
            51,
            json!({"name":"late_results.ack","arguments":{"through":after_delivery["cursor"]}}),
        )
        .await,
    );
    assert_eq!(acked, json!({}), "{acked}");
    assert!(
        late(&planes, 9).await["entries"]
            .as_array()
            .unwrap()
            .is_empty(),
        "an acknowledged result is not pulled again"
    );
    assert!(
        late(&planes, 8).await["entries"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the head is not the custodian"
    );
    let retry = decode(exchange(&planes, 9, 4, grant_request(Some("site-retry"))).await);
    assert!(retry.get("held").is_none(), "{retry}");
    assert_ne!(retry["isError"], true, "{retry}");
    assert_eq!(consent.cards().len(), 1);
    assert!(!planes.calls.has_pending_consents());
}

#[tokio::test]
async fn held_open_grant_reports_public_edit_in_full_site_mode() {
    assert_held_open_grant_reports(
        "allow_all_sites_30m",
        agent_grants::GrantSubject::AllSites,
        authorization::Severity::new(3, false, false),
        &[],
        "mutate_reversible",
    )
    .await;
}

#[tokio::test]
async fn held_open_grant_reports_named_full_in_full_site_mode() {
    assert_held_open_grant_reports(
        "allow_30m",
        agent_grants::GrantSubject::Origin("https://example.com".into()),
        authorization::Severity::new(4, true, true),
        &authorization::HazardClass::ALL,
        "mutate_durable",
    )
    .await;
}

async fn assert_held_open_grant_reports(
    choice: &str,
    subject: agent_grants::GrantSubject,
    severity: authorization::Severity,
    hazards: &[authorization::HazardClass],
    level_name: &str,
) {
    use crate::agent_grants::{BrowserTarget, GrantDemand};

    let consent = tests::ScriptedConsent::new();
    consent
        .script
        .report_features(Some(cingulate_client::features::CingulateFeatures {
            option_group: true,
            card_picks: true,
            // The 30-minute answer below must be trusted on receipt.
            answer_uptime: true,
            ..Default::default()
        }));
    consent.raises("full-site-mode");
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    planes.approvals.write().unwrap().website_access =
        crate::website_access::WebsiteAccessMode::FullSite;
    bind_held(&planes).await;

    let mut request = grant_request(Some("full-site-mode-key"));
    request["arguments"]["severity_tier"] = json!(2);
    assert_held(&decode(exchange(&planes, 9, 3, request).await), "consent");
    consent.feed(json!([answered_accepted(
        &planes,
        "full-site-mode",
        choice
    )]));

    let entries = late_key(&planes, 9, "full-site-mode-key").await;
    let facts = planes.routes.get(9, 3).unwrap();
    let holder = permission_scope::authorizing_holder(&facts).unwrap();
    let selected = planes
        .management
        .agent_grants()
        .authorize(
            &holder,
            GrantDemand::Browser {
                target: BrowserTarget::AgentProfile,
                origin: "https://example.com".into(),
                severity,
                hazards: hazards.iter().copied().collect(),
            },
        )
        .expect("dispatch can use the permission the person selected");
    assert_eq!(selected.row().subject, subject);
    assert_eq!(selected.row().max_level, severity.tier);
    assert_eq!(selected.row().hazards, hazards);

    let result = &entries["entries"][0]["result"]["structuredContent"];
    assert_eq!(result["outcome"], "granted", "{entries}");
    assert_eq!(result["origins"], json!(["https://example.com"]));
    assert_eq!(result["hazards"], json!(hazards));
    assert_eq!(
        result["severity_ceiling"],
        json!({
            "tier":severity.tier,"name":level_name,
            "credential":severity.credential,"financial":severity.financial
        })
    );
}

#[tokio::test]
async fn denied_withdrawn_and_expired_consent_settle_terminally() {
    for (state, choice, expected) in [
        ("answered", Some("deny"), "denied"),
        ("withdrawn", None, "withdrawn"),
        ("expired", None, "expired"),
    ] {
        let consent = tests::ScriptedConsent::new();
        consent.raises("terminal-site");
        let planes = attach_consent(
            isolated_test_planes(&Arc::new(HealthState::new())),
            &consent,
        );
        bind_held(&planes).await;
        assert_held(
            &decode(exchange(&planes, 9, 3, grant_request(Some("terminal-key"))).await),
            "consent",
        );
        let mut record = json!({"elicitation_id":"terminal-site","state":state});
        if let Some(choice) = choice {
            record["answered_choice_id"] = json!(choice);
        }
        consent.feed(json!([record]));
        let entries = late(&planes, 9).await;
        let entry = &entries["entries"][0];
        assert_eq!(entry["detail"]["consent"], expected, "{entries}");
        assert_eq!(entry["result"]["isError"], true);
        assert_eq!(entry["result"]["errorCode"], expected);
        assert!(entry["result"].get("held").is_none());
        assert!(!planes.calls.has_pending_consents());
        assert_eq!(planes.calls.browser_request_count(), 0);
    }
}

fn capture_request(key: &str) -> Value {
    json!({"name":"browser_use","call_key":key,"arguments":{
        "action":"capture_login","credential_domain":"ollama.com","account":"work",
        "fetch_url":"https://ollama.com/settings","login_url":"https://ollama.com/signin"}})
}

#[tokio::test]
async fn consent_approval_resumes_original_capture_into_login_capture() {
    let fixture = login_capture::test_support::fixture_with(|env| {
        env.poll_interval = Duration::from_millis(20);
        env.handoff_duration = Duration::from_secs(60);
    });
    let consent = tests::ScriptedConsent::new();
    consent.raises("capture-approval");
    let planes = attach_consent(tests::capture_planes(&fixture), &consent);
    bind_held(&planes).await;
    assert_held(
        &decode(exchange(&planes, 9, 3, capture_request("capture-original")).await),
        "consent",
    );
    assert_eq!(fixture.launcher.launches.load(Ordering::SeqCst), 0);
    consent.feed(json!([answered("capture-approval", "allow")]));
    let entries = late(&planes, 9).await;
    tokio::time::timeout(HANG_GUARD, async {
        while fixture.launcher.launches.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("approval starts the original capture");
    assert_eq!(
        fixture.launcher.launches.load(Ordering::SeqCst),
        1,
        "the still-held original capture consumes approval: {entries}"
    );
    assert_eq!(planes.calls.browser_request_count(), 0);
    assert_eq!(consent.cards().len(), 1);
    assert_eq!(fixture.launcher.launches.load(Ordering::SeqCst), 1);
    let result = tokio::time::timeout(HANG_GUARD, async {
        loop {
            let entries = late(&planes, 9).await;
            if let Some(entry) = entries["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["call_key"] == "capture-original")
            {
                break entry.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the capture completion owes basal a late result");
    assert_eq!(result["kind"], "result");
    assert_eq!(result["custodian"], "reserved:basal");
    assert_eq!(
        result["result"]["structuredContent"]["outcome"], "captured",
        "{result}"
    );
}

#[tokio::test]
async fn consent_custody_survives_restart_and_uses_existing_retention_and_ack() {
    use cortexkit_role_tool_provider::late_results::{AckRequest, LateResultsRequest};
    use journal::call_records::{CallRecords, InMemoryCallRecordStorage};
    let storage = InMemoryCallRecordStorage::new();
    let consent = tests::ScriptedConsent::new();
    consent.raises("restart-card");
    let mut planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    planes.calls = Arc::new(CallRecords::open(
        Box::new(storage.clone()),
        wall_clock_ms(),
    ));
    bind_held(&planes).await;
    assert_held(
        &decode(exchange(&planes, 9, 3, grant_request(Some("restart-key"))).await),
        "consent",
    );
    let disk = String::from_utf8(storage.contents().unwrap()).unwrap();
    assert!(
        disk.starts_with("{\"format\":\"call-records\",\"version\":5}"),
        "{disk}"
    );
    drop(planes);
    let now = wall_clock_ms();
    let restarted = CallRecords::open(Box::new(storage.clone()), now);
    let reply = restarted
        .late_results("reserved:basal", &LateResultsRequest::new(), now)
        .unwrap();
    assert_eq!(reply.entries.len(), 1);
    let entry = &reply.entries[0];
    assert_eq!(entry.kind, "not_started");
    assert_eq!(entry.call_key, "restart-key");
    assert_eq!(entry.extra["detail"]["consent"], "withdrawn");
    let again = CallRecords::open(Box::new(storage.clone()), now + 1);
    let repeat = again
        .late_results("reserved:basal", &LateResultsRequest::new(), now + 1)
        .unwrap();
    assert_eq!(entry.event_id, repeat.entries[0].event_id);
    let expired = again
        .late_results(
            "reserved:basal",
            &LateResultsRequest::new(),
            now + 24 * 60 * 60 * 1000,
        )
        .unwrap();
    assert_eq!(expired.entries[0].kind, "expired");
    again
        .ack_late_results(
            "reserved:basal",
            &AckRequest {
                through: expired.cursor,
            },
            now + 24 * 60 * 60 * 1000,
        )
        .unwrap();
    let acked = CallRecords::open(Box::new(storage), now + 24 * 60 * 60 * 1000 + 1);
    assert!(acked
        .late_results(
            "reserved:basal",
            &LateResultsRequest::new(),
            now + 24 * 60 * 60 * 1000 + 1
        )
        .unwrap()
        .entries
        .is_empty());
}

struct LoginBrowser(Arc<std::sync::atomic::AtomicBool>);
impl browser_session::OwnedBrowserProcess for LoginBrowser {
    fn present(&mut self, _: &str, _: u64) -> Result<(), browser_session::NavigationDriveError> {
        Ok(())
    }
    fn cookie_names_for_origin(
        &mut self,
        _: &str,
        _: &str,
        _: u64,
    ) -> Result<std::collections::BTreeSet<String>, browser_session::NavigationDriveError> {
        Ok(if self.0.load(Ordering::SeqCst) {
            std::collections::BTreeSet::from(["session".into()])
        } else {
            std::collections::BTreeSet::new()
        })
    }
    fn has_credential_field(
        &mut self,
        _: &str,
        _: u64,
    ) -> Result<bool, browser_session::NavigationDriveError> {
        Ok(!self.0.load(Ordering::SeqCst))
    }
    fn main_frame_url(
        &mut self,
        _: &str,
        _: u64,
    ) -> Result<String, browser_session::NavigationDriveError> {
        Ok("https://example.com/signin".into())
    }
    fn generation_matches(&self) -> bool {
        true
    }
    fn request_graceful_termination(
        &mut self,
    ) -> Result<(), browser_session::ProcessControlFailure> {
        Ok(())
    }
    fn wait_for_exit(
        &mut self,
        _: Duration,
    ) -> Result<bool, browser_session::ProcessControlFailure> {
        Ok(true)
    }
    fn force_terminate(&mut self) -> Result<(), browser_session::ProcessControlFailure> {
        Ok(())
    }
    fn wait_until_reaped(&mut self) -> Result<(), browser_session::ProcessControlFailure> {
        Ok(())
    }
}
struct Cleanup;
impl browser_session::SessionCleanup for Cleanup {
    fn after_reap(
        &mut self,
    ) -> Result<browser_session::SessionCleanupOutcome, browser_session::CleanupStage> {
        Ok(browser_session::SessionCleanupOutcome::Complete)
    }
}

#[tokio::test]
async fn present_holds_login_handoff_and_settles_under_basal_call_key() {
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let config = Planes::short_test_browser_config();
    planes.browser_config = Some(config.clone());
    bind_held(&planes).await;
    assert!(matches!(
        planes.sessions.acquire_launch_slot("head-conversation"),
        browser_session::LaunchSlot::Acquired { .. }
    ));
    let logged_in = Arc::new(std::sync::atomic::AtomicBool::new(false));
    assert!(planes
        .sessions
        .establish_ready(
            "head-conversation",
            ProfileDisposition::Disposable,
            &config,
            planes.lease_clock.as_ref(),
            Box::new(LoginBrowser(logged_in.clone())),
            Box::new(Cleanup)
        )
        .is_some());
    let reply = tokio::time::timeout(HANG_GUARD, exchange(&planes, 9, 3, json!({"name":"browser_use","call_key":"present-held","arguments":{"action":"present","origin":"https://example.com"}}))).await.unwrap();
    assert_held(&decode(reply), "login_handoff");
    logged_in.store(true, Ordering::SeqCst);
    let entry = tokio::time::timeout(HANG_GUARD, async {
        loop {
            let entries = late(&planes, 9).await;
            if !entries["entries"].as_array().unwrap().is_empty() {
                break entries["entries"][0].clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the handoff poller owes basal the final answer");
    assert_eq!(entry["kind"], "result");
    assert_eq!(entry["custodian"], "reserved:basal");
    assert_eq!(entry["call_key"], "present-held");
    assert_eq!(
        entry["result"]["structuredContent"]["outcome"], "login_observed",
        "{entry}"
    );
}

async fn scope_end_fixture(login: bool) -> (Planes, tests::ScriptedConsent) {
    scope_end_fixture_calls(login, None).await
}

async fn scope_end_fixture_calls(
    login: bool,
    calls: Option<Arc<journal::call_records::CallRecords>>,
) -> (Planes, tests::ScriptedConsent) {
    let consent = tests::ScriptedConsent::new();
    consent.script.advertise_answer_uptime();
    consent.raises("scope-card");
    let mut planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    if let Some(calls) = calls {
        planes.calls = calls;
    }
    bind_held(&planes).await;
    let body = if login {
        let config = Planes::short_test_browser_config();
        planes.browser_config = Some(config.clone());
        assert!(matches!(
            planes.sessions.acquire_launch_slot("head-conversation"),
            browser_session::LaunchSlot::Acquired { .. }
        ));
        planes
            .sessions
            .establish_ready(
                "head-conversation",
                ProfileDisposition::Disposable,
                &config,
                planes.lease_clock.as_ref(),
                Box::new(LoginBrowser(Arc::new(std::sync::atomic::AtomicBool::new(
                    false,
                )))),
                Box::new(Cleanup),
            )
            .unwrap();
        json!({"name":"browser_use","call_key":"scope-held","arguments":{"action":"present","origin":"https://example.com"}})
    } else {
        grant_request(Some("scope-held"))
    };
    assert_held(
        &decode(exchange(&planes, 9, 3, body).await),
        if login { "login_handoff" } else { "consent" },
    );
    (planes, consent)
}

fn scope_push(reason: &str) -> Frame {
    Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Push,
        control_flags(),
        0,
        0,
        0,
        serde_json::to_vec(
            &json!({"op":"route.closed","module_id":"cerebellum","channels":[9],
            "reason":reason,"drained":false,"abandoned":0,"excluded_subscriptions":0}),
        )
        .unwrap(),
    )
    .unwrap()
}

fn held_scope_entries(planes: &Planes) -> Value {
    serde_json::to_value(
        planes
            .calls
            .late_results(
                "reserved:basal",
                &cortexkit_role_tool_provider::late_results::LateResultsRequest::new(),
                wall_clock_ms(),
            )
            .unwrap(),
    )
    .unwrap()
}

fn assert_scope_ended(entries: &Value) {
    assert_eq!(entries["entries"].as_array().unwrap().len(), 1, "{entries}");
    let entry = &entries["entries"][0];
    assert_eq!(entry["kind"], "not_started", "{entries}");
    assert_eq!(entry["reason"], "scope_ended", "{entries}");
    assert_eq!(entry["custodian"], "reserved:basal");
    assert_eq!(entry["call_key"], "scope-held");
}

fn confirm_scope_end(planes: &Planes) {
    let scope = journal::call_records::ScopeIdentity::from_stamp(
        planes.routes.get(9, 3).unwrap().scope.as_ref().unwrap(),
    );
    assert!(planes.calls.held_scope_ended(&scope));
}

async fn closed_scope_settles_once(login: bool) {
    let (planes, consent) = scope_end_fixture(login).await;
    let (tx, mut rx) = mpsc::channel(16);
    for reason in ["restart", "scope_carrier_removed", "not_live"] {
        handle_frame_for_test(scope_push(reason), &tx, &planes)
            .await
            .unwrap();
        assert!(held_scope_entries(&planes)["entries"]
            .as_array()
            .unwrap()
            .is_empty());
    }
    handle_frame_for_test(scope_push("scope_ended"), &tx, &planes)
        .await
        .unwrap();
    assert!(rx.try_recv().is_err());
    let first = tokio::time::timeout(HANG_GUARD, async {
        loop {
            let entries = held_scope_entries(&planes);
            if !entries["entries"].as_array().unwrap().is_empty() {
                break entries;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_scope_ended(&first);
    handle_frame_for_test(scope_push("scope_ended"), &tx, &planes)
        .await
        .unwrap();
    if login {
        assert!(
            planes
                .sessions
                .resume("head-conversation", planes.lease_clock.as_ref())
                .is_ok(),
            "the person's window keeps its normal handoff policy"
        );
        assert!(planes.sessions.has_open_session("head-conversation"));
    } else {
        // The program is gone with its scope. The head's next call hands the
        // still open card to the agent before it reads the answer.
        detached(&consent, "scope-card");
        consent.feed(json!([answered_accepted(
            &planes,
            "scope-card",
            "allow_30m"
        )]));
        let _ = late(&planes, 9).await;
        let retry = decode(exchange(&planes, 9, 4, grant_request(Some("scope-fresh"))).await);
        assert!(
            retry.get("held").is_none(),
            "approval still grants on the live head: {retry}"
        );
        assert_ne!(
            retry["isError"], true,
            "the retry must actually use the grant: {retry}"
        );
    }
    assert_eq!(
        held_scope_entries(&planes),
        first,
        "approval/poll/duplicate end cannot re-settle"
    );
    let withdrawn = decode(
        exchange(
            &planes,
            9,
            6,
            json!({"name":"tool.withdraw","arguments":{"call_key":"scope-held"}}),
        )
        .await,
    );
    assert_eq!(
        withdrawn,
        json!({"answer":"refused","reason":"scope_ended"})
    );
}

#[tokio::test]
async fn consent_scope_ended_route_closed_settles_once_and_late_approval_never_runs_it() {
    closed_scope_settles_once(false).await;
}

#[tokio::test]
async fn login_scope_ended_route_closed_settles_once_without_revoking_head_browser() {
    closed_scope_settles_once(true).await;
}

async fn described_scope_settles_once(login: bool) {
    let (planes, _consent) = scope_end_fixture(login).await;
    let key =
        scope_watch::ScopeKey::from_stamp(planes.routes.get(9, 3).unwrap().scope.as_ref().unwrap());
    let (tx, mut rx) = mpsc::channel(16);
    let goodbye = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Goodbye,
        control_flags(),
        9,
        3,
        0,
        Vec::new(),
    )
    .unwrap();
    handle_frame_for_test(goodbye, &tx, &planes).await.unwrap();
    assert!(
        held_scope_entries(&planes)["entries"]
            .as_array()
            .unwrap()
            .is_empty(),
        "plain close is not scope end"
    );
    // The next question shows that the watcher processed the preceding reply.
    // Synced absence fences the run but does not settle the held call.
    for (status, epoch, synced, configured, current_before_reply) in [
        ("not_live", None, false, false, true),
        ("live", Some(key.scope_epoch), true, false, true),
        ("not_live", None, true, false, true),
        ("not_live", None, true, true, false),
        ("live", Some(key.scope_epoch + 1), true, true, false),
        ("ended", Some(key.scope_epoch + 1), true, true, false),
        ("ended", Some(key.scope_epoch), true, true, false),
    ] {
        let question = tokio::time::timeout(HANG_GUARD, rx.recv())
            .await
            .expect("closed run with a held call asks scope.describe")
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&question.body).unwrap()["op"],
            "scope.describe"
        );
        assert!(
            held_scope_entries(&planes)["entries"]
                .as_array()
                .unwrap()
                .is_empty(),
            "only ended at the exact epoch settles a hold"
        );
        assert_eq!(
            planes
                .scopes
                .with_current_capture_epochs([&key], || ())
                .is_some(),
            current_before_reply,
            "unexpected run fence before {status}, synced={synced}, configured={configured}"
        );
        let answer = json!({"op":"scope.describe","status":status,"scope_epoch":epoch,
        "daemon_incarnation":"scope-test","owner_synced":synced,"owner_configured":configured});
        let response = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Response,
            control_flags(),
            0,
            0,
            question.header.corr,
            serde_json::to_vec(&answer).unwrap(),
        )
        .unwrap();
        handle_frame_for_test(response, &tx, &planes).await.unwrap();
        planes.scopes.closed_again(&key).notify_one();
    }
    let first = tokio::time::timeout(HANG_GUARD, async {
        loop {
            let entries = held_scope_entries(&planes);
            if !entries["entries"].as_array().unwrap().is_empty() {
                break entries;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("exact ended answer settles the held call");
    assert_scope_ended(&first);
    // A later handoff poll or consent decision cannot replace the terminal.
    planes
        .calls
        .finish_consent(
            "scope-card",
            journal::call_records::ConsentEnding::Approved,
            wall_clock_ms(),
        )
        .unwrap();
    planes
        .calls
        .finish_handoff(
            "reserved:basal",
            "scope-held",
            journal::call_records::HandoffEnding::LoginObserved,
            wall_clock_ms(),
        )
        .unwrap();
    assert_eq!(held_scope_entries(&planes), first);
    let journal::call_records::Lookup::Own(snapshot) =
        planes.calls.lookup("reserved:basal", "scope-held")
    else {
        panic!("call retained")
    };
    assert_eq!(
        journal::call_records::withdraw_answer(&snapshot),
        json!({"answer":"refused","reason":"scope_ended"})
    );
    assert!(
        planes.sessions.has_open_session("head-conversation") || !login,
        "ending a run never revokes the head browser"
    );
}

#[tokio::test]
async fn consent_scope_ended_describe_requires_the_exact_epoch() {
    described_scope_settles_once(false).await;
}

#[tokio::test]
async fn login_scope_ended_describe_requires_the_exact_epoch() {
    described_scope_settles_once(true).await;
}

#[tokio::test]
async fn capture_scope_ended_settles_once_and_disposes_without_deposit() {
    let fixture = login_capture::test_support::fixture_with(|env| {
        env.poll_interval = Duration::from_millis(10);
        env.handoff_duration = Duration::from_secs(60);
    });
    fixture.launcher.script.lock().unwrap().logs_in = false;
    let consent = tests::ScriptedConsent::new();
    consent.raises("scope-capture-card");
    let planes = attach_consent(tests::capture_planes(&fixture), &consent);
    bind_held(&planes).await;
    assert_held(
        &decode(exchange(&planes, 9, 3, capture_request("scope-held")).await),
        "consent",
    );
    let finalized = planes.capture.expect_detached_settlement();
    consent.feed(json!([answered("scope-capture-card", "allow")]));
    let waiting = late(&planes, 9).await;
    capture_waiting(&planes).await;
    assert!(
        waiting["entries"].as_array().unwrap().is_empty(),
        "{waiting}"
    );
    assert_eq!(fixture.launcher.launches.load(Ordering::SeqCst), 1);
    let (tx, mut rx) = mpsc::channel(16);
    handle_frame_for_test(scope_push("scope_ended"), &tx, &planes)
        .await
        .unwrap();
    confirm_scope_end(&planes);
    assert!(rx.try_recv().is_err());
    let first = held_scope_entries(&planes);
    assert_scope_ended(&first);
    tokio::time::timeout(HANG_GUARD, finalized)
        .await
        .expect("scope end stops the detached capture")
        .unwrap();
    assert_eq!(fixture.vault.calls(), 0);
    assert!(fixture.fs.files().is_empty());
    for placement in fixture.launcher.placements.lock().unwrap().iter() {
        assert!(!fixture.fs.exists(placement.profile_directory()));
    }
    handle_frame_for_test(scope_push("scope_ended"), &tx, &planes)
        .await
        .unwrap();
    assert_eq!(held_scope_entries(&planes), first);
    assert_eq!(
        decode(
            exchange(
                &planes,
                9,
                6,
                json!({"name":"tool.withdraw","arguments":{"call_key":"scope-held"}})
            )
            .await
        ),
        json!({"answer":"refused","reason":"scope_ended"})
    );
}

#[tokio::test]
async fn capture_scope_ended_before_consent_approval_never_launches_or_deposits() {
    let fixture = login_capture::test_support::fixture();
    let consent = tests::ScriptedConsent::new();
    consent.raises("scope-capture-card");
    let planes = attach_consent(tests::capture_planes(&fixture), &consent);
    bind_held(&planes).await;
    assert_held(
        &decode(exchange(&planes, 9, 3, capture_request("scope-held")).await),
        "consent",
    );
    assert_eq!(consent.cards().len(), 1);
    assert_eq!(fixture.launcher.launches.load(Ordering::SeqCst), 0);
    let (tx, mut rx) = mpsc::channel(16);
    handle_frame_for_test(scope_push("scope_ended"), &tx, &planes)
        .await
        .unwrap();
    confirm_scope_end(&planes);
    assert!(rx.try_recv().is_err());
    let first = held_scope_entries(&planes);
    assert_scope_ended(&first);
    detached(&consent, "scope-capture-card");
    consent.feed(json!([answered("scope-capture-card", "allow")]));
    let _ = late(&planes, 9).await;
    handle_frame_for_test(scope_push("scope_ended"), &tx, &planes)
        .await
        .unwrap();
    let _ = late(&planes, 9).await;
    assert_eq!(held_scope_entries(&planes), first);
    assert_eq!(planes.calls.browser_request_count(), 0);
    assert_eq!(consent.cards().len(), 1);
    assert_eq!(fixture.launcher.launches.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.vault.calls(), 0);
    assert!(fixture.fs.files().is_empty());
    assert!(fixture.launcher.placements.lock().unwrap().is_empty());
}

/// The person signed in, and the Fonso is deleted while the browser closes.
#[tokio::test]
async fn capture_of_a_fonso_deleted_while_its_browser_closes_saves_nothing() {
    for deleted in [true, false] {
        let fixture = login_capture::test_support::fixture_with(|env| {
            env.poll_interval = Duration::from_millis(10);
        });
        let closing = Arc::new(login_capture::test_support::BlockingGate::default());
        *fixture.launcher.close_gate.lock().unwrap() = Some(Arc::clone(&closing));
        let consent = tests::ScriptedConsent::new();
        consent.raises("deleted-card");
        let planes = attach_consent(tests::capture_planes(&fixture), &consent);
        bind_held(&planes).await;
        assert_held(
            &decode(exchange(&planes, 9, 3, capture_request("scope-held")).await),
            "consent",
        );
        let finalized = planes.capture.expect_detached_settlement();
        consent.feed(json!([answered("deleted-card", "allow")]));
        let _ = late(&planes, 9).await;
        capture_waiting(&planes).await;
        tokio::time::timeout(HANG_GUARD, async {
            while !closing.entered() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the cookies were read and the browser closes");
        if deleted {
            let agent = planes
                .routes
                .inner
                .read()
                .unwrap()
                .iter()
                .find(|((channel, _), _)| *channel == 9)
                .unwrap()
                .1
                .identity
                .agent_project_id
                .clone();
            planes.deleted_fonsos.agents().insert(&agent);
        }
        closing.open();
        tokio::time::timeout(HANG_GUARD, finalized)
            .await
            .expect("the capture ends")
            .unwrap();
        assert_eq!(fixture.vault.calls(), usize::from(!deleted));
        let result = held_scope_entries(&planes);
        let entry = &result["entries"][0];
        let outcome = if deleted {
            "handoff_interrupted"
        } else {
            "captured"
        };
        assert_eq!(entry["result"]["outcome"], outcome, "{entry}");
    }
}

#[tokio::test]
async fn capture_scope_ended_during_deposit_preserves_the_observed_result_or_unknown() {
    use login_capture::test_support::FakeReply;
    use login_capture::vault::VaultReachError;
    for (reply, expected) in [
        (
            FakeReply::Stored {
                outcome: "created",
                version: 1,
            },
            "captured",
        ),
        (
            FakeReply::refused("permanent", "not_found"),
            "handoff_interrupted",
        ),
        (
            FakeReply::Fails(VaultReachError::CallFailed { code: None }),
            "unknown",
        ),
        (FakeReply::Hangs, "unknown"),
    ] {
        let fixture = login_capture::test_support::fixture_with(|env| {
            env.poll_interval = Duration::from_millis(10);
            env.deposit_deadline = Duration::from_secs(20);
        });
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *fixture.vault.deposit_gate.lock().unwrap() = Some(gate.clone());
        fixture.vault.script([reply]);
        let consent = tests::ScriptedConsent::new();
        consent.raises("deposit-card");
        let planes = attach_consent(tests::capture_planes(&fixture), &consent);
        bind_held(&planes).await;
        assert_held(
            &decode(exchange(&planes, 9, 3, capture_request("scope-held")).await),
            "consent",
        );
        let finalized = planes.capture.expect_detached_settlement();
        consent.feed(json!([answered("deposit-card", "allow")]));
        let waiting = late(&planes, 9).await;
        capture_waiting(&planes).await;
        assert!(
            waiting["entries"].as_array().unwrap().is_empty(),
            "{waiting}"
        );
        assert_eq!(fixture.launcher.launches.load(Ordering::SeqCst), 1);
        tokio::time::timeout(HANG_GUARD, async {
            while fixture.vault.calls() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the vault holds a sent deposit before replying");
        assert_eq!(fixture.vault.calls(), 1);
        let (tx, _rx) = mpsc::channel(16);
        handle_frame_for_test(scope_push("scope_ended"), &tx, &planes)
            .await
            .unwrap();
        assert!(
            held_scope_entries(&planes)["entries"]
                .as_array()
                .unwrap()
                .is_empty(),
            "scope end cannot classify an in-flight deposit as not started"
        );
        gate.add_permits(1);
        tokio::time::timeout(HANG_GUARD, finalized)
            .await
            .expect("the deposit finishes under its existing deadline")
            .unwrap();
        let result = held_scope_entries(&planes);
        assert_eq!(result["entries"].as_array().unwrap().len(), 1);
        let entry = &result["entries"][0];
        assert_eq!(entry["kind"], "result", "{entry}");
        assert_eq!(entry["result"]["outcome"], expected, "{entry}");
        assert!(entry.get("reason").is_none(), "{entry}");
        assert_eq!(
            fixture.vault.calls(),
            1,
            "scope end must not re-send the deposit"
        );
        handle_frame_for_test(scope_push("scope_ended"), &tx, &planes)
            .await
            .unwrap();
        assert_eq!(held_scope_entries(&planes), result);
    }
}

#[tokio::test]
async fn scope_ended_floor_is_lazy_and_settlement_survives_restart_retention_and_ack() {
    use cerebellum_core::format_floor::{read_floors, FormatFloor};
    use journal::call_records::{
        withdraw_answer, CallRecords, FilesystemCallRecordStorage, Lookup,
    };
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let scratch = Scratch(std::env::temp_dir().join(format!(
        "cerebellum-scope-floor-{}-{}",
        std::process::id(),
        wall_clock_ms()
    )));
    std::fs::create_dir_all(&scratch.0).unwrap();
    let path = scratch.0.join("calls.jsonl");
    let floor = scratch.0.join("floor.json");
    std::fs::write(&path, b"{\"format\":\"call-records\",\"version\":5}\n").unwrap();
    FormatFloor::at(&floor)
        .raise(cerebellum_core::format_floor::DurableFormat::new(
            "call-records",
            5,
        ))
        .unwrap();
    let open = |now| {
        Arc::new(CallRecords::open(
            Box::new(
                FilesystemCallRecordStorage::new(&path).with_format_floor(FormatFloor::at(&floor)),
            ),
            now,
        ))
    };
    let calls = open(wall_clock_ms());
    let before = std::fs::read(&path).unwrap();
    let request = cortexkit_role_tool_provider::late_results::LateResultsRequest::new();
    calls
        .late_results("reserved:basal", &request, wall_clock_ms())
        .unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "startup and ordinary pull must not rewrite the file"
    );
    assert_eq!(read_floors(&floor).unwrap().get("call-records"), Some(&5));
    let (planes, _consent) = scope_end_fixture_calls(false, Some(calls.clone())).await;
    assert_eq!(
        read_floors(&floor).unwrap().get("call-records"),
        Some(&5),
        "a consent hold still needs only reader 5"
    );
    let (tx, mut rx) = mpsc::channel(16);
    handle_frame_for_test(scope_push("scope_ended"), &tx, &planes)
        .await
        .unwrap();
    confirm_scope_end(&planes);
    assert!(rx.try_recv().is_err());
    assert_eq!(read_floors(&floor).unwrap().get("call-records"), Some(&6));
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .starts_with("{\"format\":\"call-records\",\"version\":6}\n"));
    let first = calls
        .late_results("reserved:basal", &request, wall_clock_ms())
        .unwrap();
    assert_scope_ended(&serde_json::to_value(&first).unwrap());
    let reopened = open(wall_clock_ms());
    let replay = reopened
        .late_results("reserved:basal", &request, wall_clock_ms())
        .unwrap();
    assert_eq!(
        first.entries, replay.entries,
        "event identity survives restart"
    );
    assert!(reopened
        .late_results("reserved:other", &request, wall_clock_ms())
        .unwrap()
        .entries
        .is_empty());
    let expired = reopened
        .late_results(
            "reserved:basal",
            &request,
            wall_clock_ms() + 24 * 60 * 60 * 1000,
        )
        .unwrap();
    assert_eq!(expired.entries[0].kind, "expired");
    reopened
        .ack_late_results(
            "reserved:basal",
            &cortexkit_role_tool_provider::late_results::AckRequest {
                through: expired.cursor,
            },
            wall_clock_ms(),
        )
        .unwrap();
    let acked = open(wall_clock_ms());
    assert!(acked
        .late_results("reserved:basal", &request, wall_clock_ms())
        .unwrap()
        .entries
        .is_empty());
    let Lookup::Own(snapshot) = acked.lookup("reserved:basal", "scope-held") else {
        panic!("settled record retained")
    };
    assert_eq!(
        withdraw_answer(&snapshot),
        json!({"answer":"refused","reason":"scope_ended"})
    );

    // An unobserved deposit needs reader 6 even if no scope has ended.
    let unknown_path = scratch.0.join("unknown.jsonl");
    let unknown_floor = scratch.0.join("unknown-floor.json");
    std::fs::write(
        &unknown_path,
        b"{\"format\":\"call-records\",\"version\":5}\n",
    )
    .unwrap();
    FormatFloor::at(&unknown_floor)
        .raise(cerebellum_core::format_floor::DurableFormat::new(
            "call-records",
            5,
        ))
        .unwrap();
    let unknown_open = || {
        CallRecords::open(
            Box::new(
                FilesystemCallRecordStorage::new(&unknown_path)
                    .with_format_floor(FormatFloor::at(&unknown_floor)),
            ),
            wall_clock_ms(),
        )
    };
    let unknown_calls = unknown_open();
    unknown_calls
        .late_results("reserved:basal", &request, wall_clock_ms())
        .unwrap();
    assert_eq!(
        read_floors(&unknown_floor).unwrap().get("call-records"),
        Some(&5)
    );
    let scope = journal::call_records::ScopeIdentity::from_stamp(&run_stamp());
    assert!(matches!(
        unknown_calls.begin_scoped(
            "reserved:basal",
            "unknown-held",
            "c",
            Some(scope.clone()),
            wall_clock_ms()
        ),
        journal::call_records::Begin::Execute(_)
    ));
    unknown_calls
        .hold_capture(
            "reserved:basal",
            "unknown-held",
            scope,
            "https://example.com",
            wall_clock_ms(),
        )
        .unwrap();
    assert_eq!(
        read_floors(&unknown_floor).unwrap().get("call-records"),
        Some(&5)
    );
    assert!(unknown_calls.begin_capture_deposit("reserved:basal", "unknown-held"));
    unknown_calls
        .finish_handoff(
            "reserved:basal",
            "unknown-held",
            journal::call_records::HandoffEnding::Unknown,
            wall_clock_ms(),
        )
        .unwrap();
    assert_eq!(
        read_floors(&unknown_floor).unwrap().get("call-records"),
        Some(&6)
    );
    assert!(std::fs::read_to_string(&unknown_path)
        .unwrap()
        .starts_with("{\"format\":\"call-records\",\"version\":6}\n"));
    let unknown_entry = unknown_calls
        .late_results("reserved:basal", &request, wall_clock_ms())
        .unwrap();
    assert_eq!(unknown_entry.entries[0].kind, "result");
    assert_eq!(
        unknown_entry.entries[0].result.as_ref().unwrap()["outcome"],
        "unknown"
    );
    assert_eq!(
        unknown_open()
            .late_results("reserved:basal", &request, wall_clock_ms())
            .unwrap()
            .entries,
        unknown_entry.entries
    );
}

#[tokio::test]
async fn replay_negotiates_held_again_for_the_current_route() {
    let consent = tests::ScriptedConsent::new();
    consent.raises("replay-card");
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    bind_held(&planes).await;
    assert_held(
        &decode(exchange(&planes, 9, 3, grant_request(Some("replay-key"))).await),
        "consent",
    );
    for declares_held in [false, true] {
        let mut facts = planes.routes.get(9, 3).unwrap();
        facts.consumer_capabilities = vec![TOOL_RESULT_V1_CAPABILITY.into()];
        if declares_held {
            facts.consumer_capabilities.push(HELD_REPLY_V1.into());
        }
        planes.routes.insert(9, 3, facts);
        consent.feed(json!([]));
        let reply = decode(exchange(&planes, 9, 4, grant_request(Some("replay-key"))).await);
        if declares_held {
            assert_held(&reply, "consent");
        } else {
            assert!(reply.get("held").is_none(), "{reply}");
            assert_eq!(reply["errorCode"], "held_unsupported");
        }
    }
    assert_eq!(consent.cards().len(), 1);
}

#[tokio::test]
async fn app_and_takeover_cards_hold_as_consent_without_parking() {
    use computer_grants::{ConsentRefusal, GrantNeed, SignedByFixtureTeam};
    use journal::call_records::Begin;
    for need in [
        GrantNeed::App {
            bundle_identity: "com.example.Test".into(),
            display_name: "Test".into(),
            code: Arc::new(SignedByFixtureTeam),
        },
        GrantNeed::Takeover,
    ] {
        let consent = tests::ScriptedConsent::new();
        consent.raises("computer-held");
        let planes = attach_consent(
            isolated_test_planes(&Arc::new(HealthState::new())),
            &consent,
        );
        bind_held(&planes).await;
        let facts = planes.routes.get(9, 3).unwrap();
        assert!(matches!(
            planes.calls.begin_scoped(
                "reserved:basal",
                "computer-key",
                "head-conversation",
                facts
                    .scope
                    .as_ref()
                    .map(journal::call_records::ScopeIdentity::from_stamp),
                wall_clock_ms()
            ),
            Begin::Execute(_)
        ));
        let (tx, mut rx) = mpsc::channel(1);
        let operation = async {
            let context = consent_context(&planes, &facts, &tx, 9, 3);
            let refusal = planes
                .management
                .apps
                .computer_grants()
                .require(&need, &context, &CancelHandle::pending())
                .await
                .unwrap_err();
            assert!(matches!(refusal, ConsentRefusal::Pending { .. }));
            send_tool_response(&tx, PROTOCOL_VERSION, 9, 3, 3, refusal.reply(None))
                .await
                .unwrap();
        };
        call_context::ROUTE_GUARD
            .scope(
                Arc::new(planes.health.enter_request()),
                codemode::CALL_DETAIL.scope(
                    std::cell::RefCell::new(Some(json!({"action":"read_state"}))),
                    tool_result::RESULT_BIND.scope(
                        Some(("computer_use".into(), facts.clone())),
                        codemode::CALL_RECORDS.scope(
                            planes.calls.clone(),
                            call_context::CALL_KEY.scope("computer-key".into(), operation),
                        ),
                    ),
                ),
            )
            .await;
        let reply = decode(rx.recv().await.unwrap());
        assert_held(&reply, "consent");
        assert!(reply["held"]["detail"]["app"].is_string());
        assert!(planes.calls.has_pending_consents());
        assert!(!consent
            .methods()
            .iter()
            .any(|method| method == cingulate_client::wire::CONSENT_AWAIT));
    }
}

struct CustodyGate {
    block: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    released: std::sync::Mutex<bool>,
    wake: std::sync::Condvar,
}
impl CustodyGate {
    fn intercept(&self, version: u64) {
        if version == 5 && self.block.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            let mut released = self.released.lock().unwrap();
            while !*released {
                released = self.wake.wait(released).unwrap();
            }
        }
    }
}
struct ReleaseCustody(Arc<CustodyGate>);
impl Drop for ReleaseCustody {
    fn drop(&mut self) {
        *self.0.released.lock().unwrap() = true;
        self.0.wake.notify_all();
    }
}
struct GatedStorage {
    inner: journal::call_records::InMemoryCallRecordStorage,
    gate: Arc<CustodyGate>,
}
impl journal::call_records::CallRecordStorage for GatedStorage {
    fn load(&self) -> Result<Option<Vec<u8>>, journal::call_records::CallRecordError> {
        self.inner.load()
    }
    fn append(
        &self,
        bytes: &[u8],
        version: u64,
    ) -> Result<(), journal::call_records::CallRecordError> {
        self.gate.intercept(version);
        self.inner.append(bytes, version)
    }
    fn replace(
        &self,
        bytes: &[u8],
        version: u64,
    ) -> Result<(), journal::call_records::CallRecordError> {
        self.gate.intercept(version);
        self.inner.replace(bytes, version)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn consent_drain_cannot_overtake_the_held_custody_write() {
    let gate = Arc::new(CustodyGate {
        block: std::sync::atomic::AtomicBool::new(true),
        entered: tokio::sync::Notify::new(),
        released: std::sync::Mutex::new(false),
        wake: std::sync::Condvar::new(),
    });
    let release = ReleaseCustody(gate.clone());
    let consent = tests::ScriptedConsent::new();
    consent.script.advertise_answer_uptime();
    consent.raises("racing-card");
    let mut planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    planes.calls = Arc::new(journal::call_records::CallRecords::open(
        Box::new(GatedStorage {
            inner: journal::call_records::InMemoryCallRecordStorage::new(),
            gate: gate.clone(),
        }),
        wall_clock_ms(),
    ));
    bind_held(&planes).await;
    let planes = Arc::new(planes);
    let raising = {
        let planes = planes.clone();
        tokio::spawn(
            async move { exchange(&planes, 9, 3, grant_request(Some("racing-key"))).await },
        )
    };
    tokio::time::timeout(HANG_GUARD, gate.entered.notified())
        .await
        .expect("the real custody write was reached");
    consent.feed(json!([answered_accepted(
        &planes,
        "racing-card",
        "allow_30m"
    )]));
    let poll = late(&planes, 9);
    tokio::pin!(poll);
    tokio::select! {
        _ = &mut poll => panic!("an answer drain overtook the blocked custody write"),
        _ = tokio::time::sleep(Duration::from_millis(100)) => {}
    }
    assert!(
        !consent
            .methods()
            .iter()
            .any(|method| method == cingulate_client::wire::CONSENT_ANSWERS),
        "the feed must remain unread until the held obligation is durable"
    );
    drop(release);
    assert_held(&decode(raising.await.unwrap()), "consent");
    let _ = tokio::time::timeout(HANG_GUARD, poll).await.unwrap();
    let result = late_key(&planes, 9, "racing-key").await;
    assert_eq!(result["entries"][0]["kind"], "result");
    assert_eq!(
        result["entries"][0]["result"]["structuredContent"]["outcome"],
        "granted"
    );
}

struct FailingStorage {
    inner: journal::call_records::InMemoryCallRecordStorage,
    fail: Arc<std::sync::atomic::AtomicBool>,
}
impl journal::call_records::CallRecordStorage for FailingStorage {
    fn load(&self) -> Result<Option<Vec<u8>>, journal::call_records::CallRecordError> {
        self.inner.load()
    }
    fn append(
        &self,
        bytes: &[u8],
        version: u64,
    ) -> Result<(), journal::call_records::CallRecordError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(journal::call_records::CallRecordError::WriteFailed(
                "injected custody failure".into(),
            ));
        }
        self.inner.append(bytes, version)
    }
    fn replace(
        &self,
        bytes: &[u8],
        version: u64,
    ) -> Result<(), journal::call_records::CallRecordError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(journal::call_records::CallRecordError::WriteFailed(
                "injected custody failure".into(),
            ));
        }
        self.inner.replace(bytes, version)
    }
}

#[tokio::test]
async fn failed_consent_custody_settlement_does_not_ack_the_answer() {
    let consent = tests::ScriptedConsent::new();
    consent.script.advertise_answer_uptime();
    consent.raises("failed-custody");
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    planes.calls = Arc::new(journal::call_records::CallRecords::open(
        Box::new(FailingStorage {
            inner: journal::call_records::InMemoryCallRecordStorage::new(),
            fail: fail.clone(),
        }),
        wall_clock_ms(),
    ));
    bind_held(&planes).await;
    assert_held(
        &decode(exchange(&planes, 9, 3, grant_request(Some("failed-custody-key"))).await),
        "consent",
    );
    fail.store(true, Ordering::SeqCst);
    consent.feed(json!([answered_accepted(
        &planes,
        "failed-custody",
        "allow_30m"
    )]));
    let _ = exchange(
        &planes,
        9,
        4,
        json!({"name":"late_results","arguments":{"since":null}}),
    )
    .await;
    assert!(consent
        .methods()
        .iter()
        .any(|method| method == cingulate_client::wire::CONSENT_ANSWERS));
    assert!(
        !consent
            .methods()
            .iter()
            .any(|method| method == cingulate_client::wire::CONSENT_ACK),
        "an answer cannot be acknowledged before the promised late result is durable"
    );
    assert!(
        planes.consent.raised("failed-custody").unwrap().applied,
        "the grant is stored before its late result"
    );
}

#[tokio::test]
async fn ending_the_head_scope_settles_consent_locally_without_opening_cingulate() {
    let consent = tests::ScriptedConsent::new();
    consent.raises("ended-card");
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    bind_held(&planes).await;
    assert_held(
        &decode(exchange(&planes, 9, 3, grant_request(Some("ended-key"))).await),
        "consent",
    );
    let before = consent.methods();
    revoke_scope(
        &planes,
        &std::collections::BTreeSet::from(["head-conversation".into()]),
    )
    .await;
    assert!(
        !planes.calls.has_pending_consents(),
        "ending the head scope must settle every held consent obligation"
    );
    let entries = late(&planes, 9).await;
    assert_eq!(
        entries["entries"][0]["detail"]["consent"], "withdrawn",
        "{entries}"
    );
    assert_eq!(entries["entries"][0]["kind"], "not_started");
    assert!(!planes.calls.has_pending_consents());
    assert_eq!(
        consent.methods(),
        before,
        "an ended session cannot open a route to Cingulate"
    );
}

#[test]
fn a_late_custody_write_cannot_reopen_ended_consent() {
    use journal::call_records::{Begin, CallRecords, ScopeIdentity};
    let calls = CallRecords::in_memory();
    assert!(matches!(
        calls.begin_scoped(
            "reserved:basal",
            "ending-key",
            "head-conversation",
            Some(ScopeIdentity::from_stamp(&run_stamp())),
            1
        ),
        Begin::Execute(_)
    ));
    calls
        .end_consent_conversation("head-conversation", 2)
        .unwrap();
    assert!(calls
        .hold_consent("reserved:basal", "ending-key", "too-late-card", 3)
        .is_err());
    assert!(!calls.has_pending_consents());
}

/// A closed run with a held call is watched on its own, and that watcher's
/// definitive answer must reach the screenshot fence. Here the daemon reports
/// the run ended through epoch 2, a newer run whose screenshot a resolve has
/// already found live while it waits on the still-live head: the bytes must
/// not be released.
#[tokio::test]
async fn a_run_watchers_end_fences_an_in_flight_resolve_of_a_newer_run() {
    let (planes, _consent) = scope_end_fixture(false).await;
    let owner = session_caller_principal_for_test().unwrap();
    let mut newer = run_stamp();
    newer.scope_epoch = 2;
    let mut bind = run_bind(newer.clone());
    if let ModuleControlRequest::RouteBind { route_channel, .. } = &mut bind {
        *route_channel = 10;
    }
    assert_eq!(
        exchange(&planes, 0, 4, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
    let facts = planes.routes.get(10, 3).unwrap();
    let mut reply = json!({"image": {"mime": "image/png",
        "data_b64": cerebellum_core::serde_base64::encode(b"newer-run-pixels")}});
    image_handles::mint_reply(
        &planes,
        &facts,
        private_content::ReplyPlane::OwnBrowser,
        &mut reply,
    );
    let handle = reply["image_handle"].as_str().unwrap().to_owned();

    let (tx, mut rx) = mpsc::channel(16);
    assert!(planes.scopes.control.connect(&tx));
    async fn next_describe(rx: &mut mpsc::Receiver<Frame>) -> (u64, Value) {
        loop {
            let frame = tokio::time::timeout(HANG_GUARD, rx.recv())
                .await
                .expect("a scope.describe")
                .unwrap();
            let body: Value = serde_json::from_slice(&frame.body).unwrap_or_default();
            if frame.header.channel == 0 && body["op"] == "scope.describe" {
                return (frame.header.corr, body);
            }
        }
    }
    let live = |stamp: ScopeStamp| {
        json!({"op":"scope.describe","status":"live","scope_epoch":stamp.scope_epoch,
            "daemon_incarnation":"scope-test","owner_synced":true,"owner_configured":true,
            "scope":stamp})
    };
    let request = crate::broker_scopes::Requested {
        scope: scope_watch::ScopeKey::from_stamp(&newer),
        parent: Some(scope_watch::ScopeKey {
            owner: owner.clone(),
            scope_ref: "head".into(),
            scope_epoch: 7,
        }),
    };
    let resolve = planes
        .image_handles
        .resolve_live(&handle, &request, &planes.scopes, None);
    let drive = async {
        let (corr, body) = next_describe(&mut rx).await;
        assert_eq!(body["ref"], "run");
        assert!(planes.scopes.control.deliver(
            corr,
            scope_watch::ControlAnswer::Response(live(newer.clone()))
        ));
        let (head_corr, body) = next_describe(&mut rx).await;
        assert_eq!(body["ref"], "head");
        // The older run's route closes with its call still held, so its own
        // watcher asks about the run scope.
        let goodbye = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Goodbye,
            control_flags(),
            9,
            3,
            0,
            Vec::new(),
        )
        .unwrap();
        handle_frame_for_test(goodbye, &tx, &planes).await.unwrap();
        let (corr, body) = next_describe(&mut rx).await;
        assert_eq!(body["ref"], "run");
        assert!(planes.scopes.control.deliver(
            corr,
            scope_watch::ControlAnswer::Response(json!({
                "op":"scope.describe","status":"ended","scope_epoch":2,
                "daemon_incarnation":"scope-test","owner_synced":true,"owner_configured":true,
            }))
        ));
        // Let the watcher read its answer before the head's arrives. Without
        // a recorded end this gives up quietly; the resolve then decides.
        let newer_key = scope_watch::ScopeKey::from_stamp(&newer);
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while planes
                .scopes
                .with_current_capture_epochs([&newer_key], || ())
                .is_some()
            {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await;
        let head = ScopeStamp::new(owner.clone(), "head", 7, ScopeKind::Head)
            .with_owner_authorized(true)
            .with_attributes(ScopeAttributes::new().with_agent_id(Some("test-project".into())));
        assert!(planes
            .scopes
            .control
            .deliver(head_corr, scope_watch::ControlAnswer::Response(live(head))));
    };
    let (resolved, ()) = tokio::join!(resolve, drive);
    assert!(
        resolved.is_none(),
        "the newer run's screenshot resolved after the run watcher read its end"
    );
    assert_eq!(planes.image_handles.held(), 1);
}
