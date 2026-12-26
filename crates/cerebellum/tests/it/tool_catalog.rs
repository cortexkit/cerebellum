//! Catalog and schema-pin checks enter the production frame dispatcher after
//! route.bind installs a verified caller identity on the tool-provider route.

#![cfg_attr(
    all(windows, not(windows_agent_browser_reviewed)),
    allow(
        dead_code,
        unused_imports,
        reason = "browser test calls need the Windows release key"
    )
)]

use crate::support::{new_mail_tool, HANG_GUARD};
use cerebellum::{BrowserConfig, JournalPersistence, Planes};
use cerebellum_core::health::HealthState;
use cortexkit_role_tool_provider::call::{SchemaPin, VersionedSchemaPin};
use cortexkit_role_tool_provider::catalog::{schema_digest, CatalogAnswer, ToolVersion};
use serde_json::{json, Value};
use std::sync::Arc;
use subc_protocol::session::ModuleControlRequest;
use subc_protocol::{
    BindIdentity, Flags, Frame, FrameType, Principal, Priority, RouteTarget, PROTOCOL_VERSION,
};
use tokio::sync::mpsc;

mod vectors;
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
mod versions;

fn planes(configured: bool) -> Planes {
    Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        configured.then_some(BrowserConfig {
            executable_path: None,
            expected_identity: None,
            launch_handshake_deadline_ms: 100,
            termination_grace_period_ms: 100,
            browser_idle_timeout_ms: 60_000,
            browser_exit_observation_deadline_ms: 100,
            navigation_settle_deadline_ms: 100,
        }),
        JournalPersistence::Isolated,
    )
}
async fn exchange(planes: &Planes, channel: u16, body: Value) -> Frame {
    exchange_frame(planes, request_frame(channel, body)).await
}

fn request_frame(channel: u16, body: Value) -> Frame {
    Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        channel,
        if channel == 0 { 0 } else { 3 },
        1,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

async fn exchange_frame(planes: &Planes, frame: Frame) -> Frame {
    let (tx, mut rx) = mpsc::channel(16);
    cerebellum::handle_frame_for_test(frame, &tx, planes)
        .await
        .unwrap();
    drop(tx);
    let reply = tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("no background elicitation may hold the writer")
            .is_none(),
        "request produced more than one frame (including an elicitation frame)"
    );
    reply
}
fn body(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.body).unwrap()
}
async fn bind(planes: &Planes, channel: u16, module: &str) {
    bind_with_scope(planes, channel, module, None).await;
}
async fn bind_with_scope(
    planes: &Planes,
    channel: u16,
    module: &str,
    scope: Option<subc_protocol::scope::ScopeStamp>,
) {
    bind_with_scope_mode(planes, channel, module, scope, None).await;
}
async fn bind_with_scope_mode(
    planes: &Planes,
    channel: u16,
    module: &str,
    scope: Option<subc_protocol::scope::ScopeStamp>,
    call_mode: Option<subc_protocol::call_mode::CallMode>,
) {
    bind_with_readers(
        planes,
        channel,
        module,
        scope,
        call_mode,
        Some(vec![
            cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into(),
        ]),
    )
    .await;
}
async fn bind_with_readers(
    planes: &Planes,
    channel: u16,
    module: &str,
    scope: Option<subc_protocol::scope::ScopeStamp>,
    call_mode: Option<subc_protocol::call_mode::CallMode>,
    consumer_capabilities: Option<Vec<String>>,
) {
    let request = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode,
        route_channel: channel,
        epoch: 3,
        target: RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        identity: BindIdentity::new("test", "test-session"),
        principal: Some(Principal::Reserved {
            module_id: module.into(),
        }),
        consumer_capabilities,
        scope,
        admission_facts: Some(
            json!({"agentProjectId":"catalog-test","sessionKind":"primary","effectiveCapabilityScope":["*"],"browserControlOperations":["browser.status"]}),
        ),
    };
    let reply = exchange(planes, 0, serde_json::to_value(request).unwrap()).await;
    assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
}
async fn catalog(planes: &Planes, arguments: Value) -> Frame {
    exchange(
        planes,
        9,
        json!({"name":"tool.catalog","arguments":arguments}),
    )
    .await
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn worker_provider_operations_bypass_unsynced_head() {
    use cortexkit_role_tool_provider::{describe::RoleDescribe, ops, PROVIDES};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use subc_protocol::scope::{ScopeKind, ScopeParent, ScopeStamp};

    let planes = planes(true);
    let (tx, mut rx) = mpsc::channel::<Frame>(8);
    assert!(planes.scopes.control.connect(&tx));
    let descriptions = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&descriptions);
    let responder_planes = planes.clone();
    let responder = tokio::spawn(async move {
        let _connection = tx;
        while let Some(frame) = rx.recv().await {
            let request: Value = serde_json::from_slice(&frame.body).unwrap();
            assert_eq!(frame.header.channel, 0);
            assert_eq!(
                request,
                json!({"op":"scope.describe", "owner":{"kind":"reserved","module_id":"prefrontal"}, "ref":"sc_head_alf"})
            );
            observed.fetch_add(1, Ordering::SeqCst);
            let reply = Frame::build(
                FrameType::Response,
                Flags::new(false, Priority::Passive, false),
                0,
                0,
                frame.header.corr,
                serde_json::to_vec(&json!({
                    "op":"scope.describe", "status":"live", "scope_epoch":7,
                    "daemon_incarnation":"daemon-test", "owner_synced":false, "owner_configured":true,
                    "scope":{"owner":request["owner"], "owner_authorized":true,
                        "ref":"sc_head_alf", "scope_epoch":7, "kind":"head", "attributes":{"agent_id":"catalog-test"}}
                })).unwrap(),
            ).unwrap();
            let (writer, _replies) = mpsc::channel(8);
            cerebellum::handle_frame_for_test(reply, &writer, &responder_planes)
                .await
                .unwrap();
        }
    });
    let owner = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let mut worker = ScopeStamp::new(owner.clone(), "sc_worker_catalog", 3, ScopeKind::Worker)
        .with_owner_authorized(true);
    worker.parent = Some(ScopeParent::new(owner, "sc_head_alf", 7));
    bind_with_scope(&planes, 9, "prefrontal", Some(worker)).await;

    // An unsynced owner must still prevent a tool call from using its head's grants.
    let browser = exchange(
        &planes,
        9,
        json!({"name":"browser_use", "arguments":{"action":"status"}}),
    )
    .await;
    assert_eq!(browser.header.ty, FrameType::Response);
    let reply = body(&browser);
    let result = &reply["structuredContent"];
    assert_eq!(result["outcome"], "consent_unavailable", "{reply}");
    assert_eq!(result["reason"], "worker_head_unavailable", "{reply}");
    assert_eq!(result["detail"]["retryable"], true, "{reply}");
    assert_eq!(descriptions.load(Ordering::SeqCst), 1);

    let description = exchange(&planes, 9, json!({"name":"role.describe", "arguments":{}})).await;
    assert_eq!(description.header.ty, FrameType::Response);
    let description: RoleDescribe = serde_json::from_slice(&description.body).unwrap();
    let major = description.major(PROVIDES).expect("tool-provider major");
    assert!(major.serves(ops::ROLE_DESCRIBE));
    assert!(major.serves(ops::TOOL_CATALOG));

    let catalog = catalog(&planes, json!({})).await;
    assert_eq!(catalog.header.ty, FrameType::Response);
    let catalog: CatalogAnswer = serde_json::from_slice(&catalog.body).unwrap();
    assert!(catalog.tools.iter().any(|tool| tool.name == "browser_use"));

    let withdrawal = exchange(
        &planes,
        9,
        json!({"name":"tool.withdraw", "arguments":{"call_key":"unknown-worker-call", "carrier":"reserved:prefrontal"}}),
    )
    .await;
    assert_eq!(
        withdrawal.header.ty,
        FrameType::Response,
        "{}",
        body(&withdrawal)
    );
    assert_eq!(body(&withdrawal), json!({"answer":"unknown_call"}));

    // Refused provider requests must be ERRORs, not success-shaped tool refusals.
    for name in [
        ops::ROLE_DESCRIBE,
        ops::TOOL_CATALOG,
        ops::TOOL_VIEWS,
        ops::LATE_RESULTS,
        ops::LATE_RESULTS_ACK,
        ops::TOOL_WITHDRAW,
    ] {
        let refusal = exchange(&planes, 9, json!({"name":name, "arguments":[]})).await;
        assert_eq!(
            refusal.header.ty,
            FrameType::Error,
            "{name}: {}",
            body(&refusal)
        );
        assert_eq!(body(&refusal)["code"], "invalid_request", "{name}");
    }
    assert_eq!(descriptions.load(Ordering::SeqCst), 1);
    responder.abort();
}

#[tokio::test]
async fn tool_views_are_advertised_and_match_catalog_pins() {
    use cortexkit_role_tool_provider::{
        describe::RoleDescribe,
        ops,
        views::{ViewEntry, ViewsReply, ViewsRequest},
        TOOL_VIEWS_CAPABILITY,
    };
    let planes = planes(true);
    bind(&planes, 9, "prefrontal").await;
    let description = exchange(&planes, 9, json!({"name":"role.describe","arguments":{}})).await;
    let description: RoleDescribe = serde_json::from_value(body(&description)).unwrap();
    assert_eq!(
        description.capabilities,
        [
            TOOL_VIEWS_CAPABILITY,
            "tool-catalog-tools/v1",
            "tool-catalog-tools-omit/v1",
            "tool-catalog-direct/v1"
        ]
    );
    assert!(description
        .major(cortexkit_role_tool_provider::PROVIDES)
        .unwrap()
        .serves(ops::TOOL_VIEWS));
    let catalog: CatalogAnswer =
        serde_json::from_value(body(&catalog(&planes, json!({})).await)).unwrap();
    let mut pins = catalog
        .tools
        .iter()
        .map(|tool| {
            SchemaPin::new(&tool.name, &tool.schema_digest, tool.semantics)
                .encode()
                .unwrap()
        })
        .collect::<Vec<_>>();
    pins.push("unpublished".into());
    let request = ViewsRequest::new(pins.clone());
    let reply = exchange(&planes, 9, json!({"name":"tool.views","arguments":request})).await;
    assert_eq!(reply.header.ty, FrameType::Response);
    let reply: ViewsReply = serde_json::from_value(body(&reply)).unwrap();
    reply.validate_for(&ViewsRequest::new(pins)).unwrap();
    for tool in catalog.tools {
        let pin = SchemaPin::new(&tool.name, &tool.schema_digest, tool.semantics)
            .encode()
            .unwrap();
        if tool.name == "ability_use" {
            assert!(matches!(reply.views[&pin], ViewEntry::Unknown));
            continue;
        }
        // Only automations call the tool for new mail. Its calls never appear in
        // a chat, so nothing would ever draw a view of one.
        if new_mail_tool() == Some(tool.name.as_str()) {
            assert!(matches!(reply.views[&pin], ViewEntry::Unknown));
            continue;
        }
        let ViewEntry::Manifest(view) = &reply.views[&pin] else {
            panic!("catalog pin has no view: {pin}");
        };
        assert_eq!(view.record_schema.name, "cerebellum_call");
        // A catalog change also raises the revision so readers replace retained views.
        assert_eq!(view.template_revision, 13, "{}", tool.name);
        assert!(view.reads.is_empty());
        assert_eq!(view.template["row"]["profile"], "tool_row");
        assert_eq!(view.template["page"]["profile"], "tool_page");
        for profile in ["row", "page"] {
            assert_eq!(
                view.template[profile]["catalog"]["digest"],
                "sha256:91c70fc8da7937f8c1acfa4d7b41c0ac4a716fde3a224d14124b65bcaaedc0e1"
            );
        }
        // The view carries the definition behind its pin, so the display server
        // can recompute the pin and read the schema even once the tool changes.
        let kept = view
            .tool
            .as_ref()
            .unwrap_or_else(|| panic!("catalog pin view carries no tool: {pin}"));
        assert_eq!(kept.name, tool.name);
        assert_eq!(kept.semantics, tool.semantics);
        assert_eq!(kept.schema_pin().unwrap(), pin);
        // A pin hashes the structural form of the argument schema, so the
        // served definition carries that form of the catalog's schema.
        assert_eq!(
            serde_json::to_vec(&cortexkit_role_tool_provider::catalog::structural_schema(
                &tool.input_schema
            ))
            .unwrap(),
            serde_json::to_vec(&kept.input_schema).unwrap()
        );
    }
    assert!(matches!(reply.views["unpublished"], ViewEntry::Unknown));
}

#[tokio::test]
async fn catalog_matches_hello_and_digest_is_stable() {
    let planes = planes(true);
    bind(&planes, 9, "prefrontal").await;
    let first = catalog(&planes, json!({"params":{}})).await;
    let repeated = catalog(&planes, json!({"params":{}})).await;
    assert_eq!(first.body, repeated.body);
    let full: CatalogAnswer = serde_json::from_slice(&first.body).unwrap();
    #[cfg(target_os = "linux")]
    {
        // Undo definition additions the historical browser-only catalog predates.
        let mut legacy = body(&first);
        let tools = legacy["tools"].as_array_mut().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools.pop().unwrap()["name"], "ability_use");
        let browser = tools.first_mut().unwrap();
        assert_eq!(browser["name"], "browser_use");
        assert!(browser.as_object_mut().unwrap().remove("version").is_some());
        browser_definition_history::restore_browser_definition_before_readback(browser);
        browser["schema_digest"] = json!(schema_digest(&browser["input_schema"]).unwrap());
        legacy["generation"] = json!("");
        legacy["catalog_digest"] = json!("");
        let historical =
            cerebellum::manifest::sha256_hex(&cerebellum::manifest::canonical_json_bytes(&legacy));
        legacy["generation"] = json!(historical);
        legacy["catalog_digest"] = json!(historical);
        assert_eq!(
            cerebellum::manifest::sha256_hex(&serde_json::to_vec(&legacy).unwrap()),
            "078e53e0bf1cb6544e2272ac1fc2f177f23b12ad08c2cfc5dfa160181ad8a51f"
        );
        assert_eq!(
            historical,
            "475ecf331aa83ae555a4e4f2b9c494d35ced756ebbc150de27f9e2fbe3a31675"
        );
        assert_eq!(catalog(&planes, json!({})).await.body, first.body);
    }
    let digest = catalog(&planes, json!({"params":{},"digest_only":true})).await;
    assert_eq!(
        body(&digest),
        json!({"generation":full.generation,"catalog_digest":full.catalog_digest})
    );
    let hello = cerebellum::serialize_manifest_with_browser_configuration(
        "cerebellum",
        &cerebellum::BrowserSurface::Available(planes.browser_config.clone().unwrap()),
    );
    let tools = hello["provides"][0]["tools"].as_array().unwrap();
    let flat: Vec<_> = tools
        .iter()
        .filter(|tool| {
            matches!(
                tool["name"].as_str(),
                Some("browser_use" | "computer_use" | "ability_use")
            ) || new_mail_tool().is_some_and(|name| tool["name"] == name)
        })
        .collect();
    assert_eq!(flat.len(), full.tools.len());
    for tool in &full.tools {
        assert!(matches!(tool.schema_pin(), VersionedSchemaPin::Tp2(_)));
        assert_eq!(tool.version, Some(expected_tool_version(&tool.name)));
        let old = flat.iter().find(|old| old["name"] == tool.name).unwrap();
        assert_eq!(
            serde_json::to_vec(&old["schema"]).unwrap(),
            serde_json::to_vec(&tool.input_schema).unwrap()
        );
        assert_eq!(
            serde_json::to_vec(&old["description"]).unwrap(),
            serde_json::to_vec(&tool.description).unwrap()
        );
        assert_eq!(
            tool.schema_digest,
            schema_digest(&tool.input_schema).unwrap()
        );
        assert_eq!(tool.semantics, 1);
        let every_mode = json!(["classic", "codemode", "flow"]);
        let (max_ms, modes) = match tool.name.as_str() {
            "computer_use" => (cerebellum::budgets::COMPUTER_REPLY_MAX_MS, every_mode),
            "browser_use" | "ability_use" => {
                (cerebellum::budgets::BROWSER_REPLY_MAX_MS, every_mode)
            }
            name if new_mail_tool() == Some(name) => (
                cerebellum::budgets::MAIL_ADDRESS_NEW_REPLY_MAX_MS,
                json!(["flow"]),
            ),
            _ => panic!("unexpected catalog tool: {}", tool.name),
        };
        assert_eq!(tool.reply.as_ref().unwrap().max_ms, max_ms);
        assert_eq!(serde_json::to_value(&tool.modes).unwrap(), modes);
        // The wire name is pinned literally: a tool-result/v1 reader renders
        // content parts only for a tool whose catalog entry carries exactly
        // this string.
        assert_eq!(
            tool.result_format.as_ref().unwrap().as_str(),
            "tool-result/v1"
        );
    }
    let composition = json!({"params":{},"composition":{"opaque":{"v":3}}});
    let composed = catalog(&planes, composition.clone()).await;
    assert_eq!(composed.body, catalog(&planes, composition).await.body);
    assert_eq!(
        body(&composed)["composition_digest"],
        cortexkit_role_tool_provider::catalog::composition_digest(&json!({"opaque":{"v":3}}))
            .unwrap()
    );
    assert_ne!(body(&composed)["catalog_digest"], full.catalog_digest);
}

#[cfg(target_os = "linux")]
#[path = "../support/browser_definition_history.rs"]
mod browser_definition_history;

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn catalog_direct_selects_only_model_tools_and_digests_the_result() {
    let planes = planes(true);
    #[cfg(any(target_os = "macos", windows))]
    let planes = {
        let mut planes = planes;
        planes.computer_admitted = Arc::new(["computer.wait".into()].into());
        planes
    };
    bind(&planes, 9, "prefrontal").await;
    let full_reply = catalog(&planes, json!({})).await;
    assert_eq!(full_reply.header.ty, FrameType::Response);
    let full = body(&full_reply);
    assert!(full.get("capability_guides").is_none());
    let entries = full["tools"].as_array().unwrap();
    let names: Vec<_> = entries
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    #[cfg(any(target_os = "macos", windows))]
    let expected = ["computer_use", "browser_use", "ability_use"];
    #[cfg(not(any(target_os = "macos", windows)))]
    let expected = ["browser_use", "ability_use"];
    let expected: Vec<_> = expected.into_iter().chain(new_mail_tool()).collect();
    assert_eq!(names, expected);
    for tool in entries {
        assert_eq!(
            tool["version"],
            json!(expected_tool_version(tool["name"].as_str().unwrap()))
        );
        assert_eq!(tool["semantics"], 1);
    }
    let reversed: Vec<_> = names.iter().rev().collect();
    let all_direct = catalog(
        &planes,
        json!({"params":{"tools":reversed,"direct":reversed}}),
    )
    .await;
    assert_eq!(
        all_direct.header.ty,
        FrameType::Response,
        "{}",
        body(&all_direct)
    );
    let all_selected = catalog(&planes, json!({"params":{"tools":reversed}})).await;
    assert_eq!(all_selected.header.ty, FrameType::Response);
    assert_eq!(all_direct.body, all_selected.body);
    let all_direct_body = body(&all_direct);
    assert_eq!(all_direct_body["tools"], full["tools"]);
    assert_eq!(all_direct_body["capabilities"], full["capabilities"]);
    assert_ne!(all_direct_body["catalog_digest"], full["catalog_digest"]);
    let guides = all_direct_body["capability_guides"].as_object().unwrap();
    #[cfg(any(target_os = "macos", windows))]
    assert_eq!(
        guides.keys().map(String::as_str).collect::<Vec<_>>(),
        ["browser.use/v1", "computer.use/v1"]
    );
    #[cfg(not(any(target_os = "macos", windows)))]
    assert_eq!(
        guides.keys().map(String::as_str).collect::<Vec<_>>(),
        ["browser.use/v1"]
    );

    let browser = entries
        .iter()
        .find(|entry| entry["name"] == "browser_use")
        .unwrap();
    let tools_only = catalog(&planes, json!({"params":{"tools":["browser_use"]}})).await;
    assert_eq!(
        tools_only.header.ty,
        FrameType::Response,
        "{}",
        body(&tools_only)
    );
    let tools_only_body = body(&tools_only);
    assert_eq!(tools_only_body["tools"], json!([browser]));
    assert_eq!(
        tools_only_body["capability_guides"],
        json!({"browser.use/v1": guides["browser.use/v1"]})
    );
    assert_ne!(tools_only_body["catalog_digest"], full["catalog_digest"]);
    let arguments = json!({"params":{"tools":reversed,"direct":["browser_use"]}});
    let direct = catalog(&planes, arguments.clone()).await;
    assert_eq!(direct.header.ty, FrameType::Response, "{}", body(&direct));
    assert_eq!(direct.body, tools_only.body);
    let mut digest_arguments = arguments;
    digest_arguments["digest_only"] = json!(true);
    let digest_only = catalog(&planes, digest_arguments).await;
    assert_eq!(digest_only.header.ty, FrameType::Response);
    assert_eq!(
        body(&digest_only),
        json!({"generation":tools_only_body["generation"],"catalog_digest":tools_only_body["catalog_digest"]})
    );

    let mut arguments = json!({"params":{"tools":reversed,"direct":[]}});
    let empty = catalog(&planes, arguments.clone()).await;
    assert_eq!(empty.header.ty, FrameType::Response, "{}", body(&empty));
    // The empty-catalog fixture pins the response and digest. Entries excluded
    // by an empty direct selection must not contribute to either.
    let expected_empty: Value = serde_json::from_str(include_str!(
        "../fixtures/windows-browser-unbound-catalog.json"
    ))
    .unwrap();
    assert_eq!(empty.body, serde_json::to_vec(&expected_empty).unwrap());
    let empty = body(&empty);
    arguments["digest_only"] = json!(true);
    let digest_only = catalog(&planes, arguments).await;
    assert_eq!(digest_only.header.ty, FrameType::Response);
    assert_eq!(
        body(&digest_only),
        json!({"generation":empty["generation"],"catalog_digest":empty["catalog_digest"]})
    );
}

fn expected_tool_version(name: &str) -> ToolVersion {
    match name {
        "browser_use" => ToolVersion::new(1, 6, 0),
        "computer_use" | "ability_use" => ToolVersion::new(1, 0, 0),
        name if new_mail_tool() == Some(name) => ToolVersion::new(1, 0, 0),
        _ => panic!("unexpected catalog tool: {name}"),
    }
}

#[tokio::test]
async fn catalog_carries_exact_browser_capability_tags() {
    let planes = planes(true);
    bind(&planes, 9, "prefrontal").await;
    let full: CatalogAnswer =
        serde_json::from_slice(&catalog(&planes, json!({})).await.body).unwrap();
    let browser = full.tools.iter().find(|tool| tool.name == "browser_use");
    if cfg!(all(windows, not(windows_agent_browser_reviewed))) {
        assert!(
            browser.is_none(),
            "unbound Windows must not advertise browser_use"
        );
        return;
    }
    let browser = browser.expect("configured browser tool");
    assert_eq!(
        browser.capabilities,
        ["browser.use/v1", "cerebellum:browser.use/v1"]
    );
    for tag in &browser.capabilities {
        cortexkit_role_tool_provider::check_capability_tag(tag).unwrap();
    }
}

#[test]
fn user_browser_budgets_are_target_specific_and_exhaustive() {
    use cerebellum::budgets;
    let expected = [
        ("open_tab", 82_000, 1, 0),
        ("claim_tab", 82_000, 1, 0),
        ("release_tab", 137_000, 2, 0),
        ("status", 76_000, 1, 0),
        ("close", 76_000, 1, 0),
        ("present", 82_000, 1, 0),
        ("resume", 6_000, 0, 0),
        ("snapshot", 128_000, 5, 1),
        ("screenshot", 122_000, 5, 1),
        ("navigate", 158_000, 5, 1),
        ("scroll", 118_000, 4, 1),
        ("click", 192_000, 9, 3),
        ("click_point", 208_000, 10, 3),
        ("type", 270_000, 15, 1),
        ("open_grant", 12_000, 0, 1),
        ("revoke_access", 12_000, 0, 0),
    ];
    assert_eq!(expected.len(), budgets::USER_BROWSER_ACTIONS.len());
    for (action, work_ms, plans, consent_cards) in expected {
        let budget = budgets::user_browser(action).unwrap();
        assert_eq!(budget.action, action);
        assert_eq!(budget.work_ms, work_ms, "{action}");
        assert_eq!(
            budget
                .phases
                .iter()
                .find(|phase| matches!(phase.name, "plan_acknowledgements" | "bridge_turn"))
                .map_or(0, |phase| phase.count),
            plans,
            "{action}"
        );
        assert_eq!(
            budgets::user_consent_count(action),
            consent_cards,
            "{action}"
        );
    }
    for action in ["launch", "import_login", "capture_login"] {
        assert_eq!(
            budgets::user_browser(action),
            Some(&budgets::USER_UNSUPPORTED)
        );
    }
    assert!(budgets::user_browser("not_an_action").is_none());
    let own = budgets::BROWSER_ACTIONS
        .iter()
        .map(|action| action.work_ms + budgets::CONSENT_PARK_LIMIT_MS);
    let user = budgets::USER_BROWSER_ACTIONS.iter().map(|action| {
        action.work_ms + budgets::user_consent_count(action.action) * budgets::USER_CONSENT_MS
    });
    let max_action = own.chain(user).max().unwrap();
    assert_eq!(
        budgets::BROWSER_REPLY_MAX_MS,
        budgets::CALL_RECORD_BEGIN_MS
            + budgets::BROWSER_QUEUE_WAIT_LIMIT_MS
            + max_action
            + budgets::TERMINAL_SUFFIX_MS
    );
    const { assert!(budgets::BROWSER_REPLY_MAX_MS < 31 * 60 * 1000) };
}

#[tokio::test]
async fn catalog_refuses_unknown_inputs_and_omits_disabled_browser() {
    let configured = planes(true);
    bind(&configured, 9, "prefrontal").await;
    for (arguments, field) in [
        (json!({"preset":"unknown"}), "preset"),
        (json!({"preset":null}), "preset"),
        (json!({"params":{"unknown":true}}), "params"),
        (json!({"params":null}), "params"),
        (json!({"digest_only":"yes"}), "digest_only"),
        (json!({"composition":null}), "composition"),
        (json!({"system_text":{"preset":"unknown"}}), "system_text"),
        (json!({"unknown":3}), "unknown"),
    ] {
        let reply = catalog(&configured, arguments).await;
        assert_eq!(reply.header.ty, FrameType::Error);
        assert_eq!(body(&reply)["code"], "invalid_request");
        assert_eq!(body(&reply)["detail"]["field"], field);
    }
    let disabled = planes(false);
    bind(&disabled, 9, "prefrontal").await;
    let answer = catalog(&disabled, json!({})).await;
    assert!(!body(&answer)["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "browser_use"));
    for params in [
        json!({"tools":["browser_use"]}),
        json!({"tools":["browser_use",false],"direct":[]}),
    ] {
        let refusal = catalog(&disabled, json!({"params":params})).await;
        assert_eq!(refusal.header.ty, FrameType::Error);
        assert_eq!(body(&refusal)["code"], "invalid_request");
        assert_eq!(body(&refusal)["detail"]["field"], "params.tools[0]");
    }
    // Prefrontal names all three tools at once. A computer without a browser
    // must still get the others.
    let asked = ["browser_use", "computer_use", "ability_use"];
    let answer = catalog(
        &disabled,
        json!({"params":{"tools":asked,"tools_missing":"omit"}}),
    )
    .await;
    assert_eq!(answer.header.ty, FrameType::Response);
    let answer = body(&answer);
    let served: Vec<_> = answer["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(served.contains(&"ability_use"), "{served:?}");
    assert!(!served.contains(&"browser_use"), "{served:?}");
    let missing: Vec<_> = asked
        .into_iter()
        .filter(|name| !served.contains(name))
        .collect();
    assert_eq!(answer["omitted"], json!(missing));
    let refused = exchange(
        &disabled,
        9,
        json!({"name":"browser_use","arguments":{"action":"status"}}),
    )
    .await;
    assert_eq!(refused.header.ty, FrameType::Error);
    assert_eq!(body(&refused)["code"], "tool_disabled");
    assert_eq!(body(&refused)["detail"]["tool"], "browser_use");
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn mismatched_schema_pins_are_refused_before_dispatch() {
    let planes = planes(true);
    bind(&planes, 9, "prefrontal").await;
    let full: CatalogAnswer =
        serde_json::from_slice(&catalog(&planes, json!({})).await.body).unwrap();
    let tool = full
        .tools
        .iter()
        .find(|tool| tool.name == "browser_use")
        .unwrap();
    let call =
        json!({"name":"browser_use","arguments":{"action":"status"},"tool_call_id":"display-only"});
    let unpinned = exchange(&planes, 9, call.clone()).await;
    assert_eq!(unpinned.header.ty, FrameType::Response);
    assert_eq!(
        body(&unpinned)["structuredContent"]["outcome"],
        "no_session"
    );
    let mut pinned = call.clone();
    pinned["schema_pin"] = json!(
        SchemaPin::new(&tool.name, &tool.schema_digest, tool.semantics)
            .encode()
            .unwrap()
    );
    assert_eq!(unpinned.body, exchange(&planes, 9, pinned).await.body);
    for (schema, semantics, code) in [
        ("0".repeat(64), tool.semantics, "tool_schema_changed"),
        (
            tool.schema_digest.clone(),
            tool.semantics + 1,
            "tool_semantics_changed",
        ),
    ] {
        let mut request = call.clone();
        request["schema_pin"] = json!(SchemaPin::new(&tool.name, &schema, semantics)
            .encode()
            .unwrap());
        request["call_key"] = json!(format!("pin:{code}"));
        let reply = exchange(&planes, 9, request).await;
        assert_eq!(reply.header.ty, FrameType::Error, "{}", body(&reply));
        assert_eq!(body(&reply)["code"], code);
        assert_eq!(body(&reply)["detail"]["tool"], tool.name);
        if code == "tool_schema_changed" {
            assert_eq!(body(&reply)["detail"]["expected"], schema);
            assert_eq!(body(&reply)["detail"]["current"], tool.schema_digest);
        } else {
            assert_eq!(body(&reply)["detail"]["expected"], semantics);
            assert_eq!(body(&reply)["detail"]["current"], tool.semantics);
        }
    }
    for pin in [
        json!(null),
        json!(3),
        json!("broken"),
        json!(SchemaPin::new("other", &tool.schema_digest, 1)
            .encode()
            .unwrap()),
    ] {
        let mut request = call.clone();
        request["schema_pin"] = pin;
        let reply = exchange(&planes, 9, request).await;
        assert_eq!(body(&reply)["code"], "invalid_request");
        assert_eq!(body(&reply)["detail"]["field"], "schema_pin");
    }
    let unknown = exchange(&planes, 9, json!({"name":"missing","arguments":{},"schema_pin":SchemaPin::new("missing", &tool.schema_digest, 1).encode().unwrap()})).await;
    assert_eq!(body(&unknown)["code"], "unknown_tool");
}

async fn browser_status_pin(planes: &Planes) -> String {
    let answer = body(&catalog(planes, json!({})).await);
    let catalog: CatalogAnswer = serde_json::from_value(answer).unwrap();
    let tool = catalog
        .tools
        .iter()
        .find(|t| t.name == "browser_use")
        .unwrap();
    SchemaPin::new(&tool.name, &tool.schema_digest, tool.semantics)
        .encode()
        .unwrap()
}

fn assert_fork_refusal(reply: &Frame, case: &str) {
    assert_eq!(reply.header.ty, FrameType::Error, "{case}: {}", body(reply));
    assert_eq!(
        body(reply),
        json!({
            "code": "fork_calls_unsupported",
            "message": "this provider does not serve fork tool calls",
            "detail": {"field": "fork_id", "retryable": false},
        }),
        "{case}"
    );
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn fork_tool_call_vectors_are_refused() {
    for (host, sample) in [
        (
            "claude-code",
            include_str!("../vectors/fork-tools-v1/claude-code.json"),
        ),
        (
            "opencode2",
            include_str!("../vectors/fork-tools-v1/opencode2.json"),
        ),
        ("pi", include_str!("../vectors/fork-tools-v1/pi.json")),
    ] {
        let planes = planes(true);
        bind(&planes, 9, "prefrontal").await;
        let sample: Value = serde_json::from_str(sample).unwrap();
        let mut request = sample["tool.call"]["request"].clone();
        let original = exchange(&planes, 9, request.clone()).await;
        request["name"] = json!("browser_use");
        request["arguments"] = json!({"action": "status"});
        request["schema_pin"] = json!(browser_status_pin(&planes).await);
        let browser = exchange(&planes, 9, request).await;
        assert_fork_refusal(&original, &format!("{host} original"));
        assert_fork_refusal(&browser, &format!("{host} browser_use"));
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn fork_tool_call_writes_no_call_record_or_journal_row() {
    use cerebellum::journal::call_records::{CallRecords, InMemoryCallRecordStorage};

    let mut planes = planes(true);
    let records = InMemoryCallRecordStorage::new();
    planes.calls = Arc::new(CallRecords::open(Box::new(records.clone()), 0));
    bind(&planes, 9, "prefrontal").await;
    let pin = browser_status_pin(&planes).await;
    let journal_before = planes.browser.journal_export_for_test().await;
    let records_before = records.contents();
    let reply = exchange(
        &planes,
        9,
        json!({
            "name": "browser_use",
            "arguments": {"action": "status"},
            "schema_pin": pin,
            "call_key": "fork:browser-status",
            "fork_id": "fork_11111111111111111111111111111111",
            "preset": "worker",
        }),
    )
    .await;
    assert_eq!(
        planes.browser.journal_export_for_test().await,
        journal_before
    );
    assert!(
        records.contents() == records_before,
        "fork call wrote a call record: {}",
        body(&reply)
    );
    assert_fork_refusal(&reply, "keyed browser status");
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn fork_tool_call_leaves_absent_and_null_ids_unchanged() {
    let planes = planes(true);
    bind(&planes, 9, "prefrontal").await;
    let mut request = json!({
        "name": "browser_use",
        "arguments": {"action": "status"},
        "schema_pin": browser_status_pin(&planes).await,
    });
    let ordinary = exchange(&planes, 9, request.clone()).await;
    assert_eq!(ordinary.header.ty, FrameType::Response);
    assert_eq!(
        body(&ordinary)["structuredContent"]["outcome"],
        "no_session"
    );
    request["fork_id"] = Value::Null;
    let null_fork_id = exchange(&planes, 9, request).await;
    assert_eq!(null_fork_id.header.ty, FrameType::Response);
    assert_eq!(
        body(&null_fork_id)["structuredContent"]["detail"],
        json!({"field": "fork_id", "reason_code": "unknown_field"})
    );
}

#[tokio::test]
async fn another_principals_key_is_an_unknown_call() {
    let planes = planes(true);
    bind(&planes, 9, "striatum").await;
    bind(&planes, 10, "aft").await;
    exchange(
        &planes,
        9,
        json!({"name":"browser_use","arguments":{"action":"status"},"call_key":"private:key"}),
    )
    .await;
    let own = exchange(
        &planes,
        9,
        json!({"name":"tool.withdraw","arguments":{"call_key":"private:key"}}),
    )
    .await;
    assert_ne!(
        body(&own)["answer"],
        "unknown_call",
        "control: principal A must have a recorded key"
    );
    let other = exchange(
        &planes,
        10,
        json!({"name":"tool.withdraw","arguments":{"call_key":"private:key"}}),
    )
    .await;
    assert_eq!(other.header.ty, FrameType::Response);
    assert_eq!(body(&other), json!({"answer":"unknown_call"}));
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn withdrawal_checks_the_carriers_own_record_scope() {
    use cerebellum::journal::call_records::{CallState, Lookup};

    let planes = planes(true);
    let scope = subc_protocol::scope::ScopeStamp::new(
        Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        "scope-one",
        1,
        subc_protocol::scope::ScopeKind::Head,
    )
    .with_attributes(subc_protocol::scope::ScopeAttributes::default())
    .with_owner_authorized(true);
    bind_with_scope(&planes, 9, "striatum", Some(scope.clone())).await;
    let result = exchange(
        &planes,
        9,
        json!({"name":"browser_use","arguments":{"action":"status"},"call_key":"scoped:key"}),
    )
    .await;
    // A reply can outrun its record worker; scope assertions need the settled refusal.
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let Lookup::Own(snapshot) = planes.calls.lookup("reserved:striatum", "scoped:key")
            else {
                panic!("the keyed call must already have its begin record");
            };
            if snapshot.state != CallState::Started {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the keyed call's record settles");
    let own = exchange(
        &planes,
        9,
        json!({"name":"tool.withdraw","arguments":{"call_key":"scoped:key"}}),
    )
    .await;
    assert_eq!(body(&result)["code"], "session_caller_not_admitted");
    assert_eq!(
        body(&own),
        json!({"answer":"refused","reason":"session_caller_not_admitted"})
    );
    let mut other_scope = scope;
    other_scope.scope_ref = "scope-two".into();
    bind_with_scope(&planes, 10, "striatum", Some(other_scope)).await;
    let other = exchange(&planes, 10, json!({"name":"tool.withdraw","arguments":{"call_key":"scoped:key","carrier":"reserved:striatum"}})).await;
    assert_eq!(other.header.ty, FrameType::Error);
    assert_eq!(body(&other)["code"], "withdraw_not_permitted");
}

#[tokio::test]
async fn withdrawal_validation_is_a_contract_route_error() {
    let planes = planes(true);
    bind(&planes, 9, "prefrontal").await;
    for (request, field) in [
        (
            json!({"name":"tool.withdraw","arguments":{"call_key":""}}),
            "arguments.call_key",
        ),
        (
            json!({"name":"tool.withdraw","arguments":{"call_key":3}}),
            "arguments.call_key",
        ),
        (
            json!({"name":"tool.withdraw","arguments":{"call_key":"key"},"call_key":"other"}),
            "call_key",
        ),
    ] {
        let reply = exchange(&planes, 9, request).await;
        assert_eq!(reply.header.ty, FrameType::Error);
        assert_eq!(body(&reply)["code"], "invalid_request");
        assert_eq!(body(&reply)["detail"]["field"], field);
    }
    let named_scope = exchange(&planes, 9, json!({"name":"tool.withdraw","arguments":{"call_key":"key","scope":{"owner":"reserved:prefrontal","ref":"claim","scope_epoch":1}}})).await;
    assert_eq!(named_scope.header.ty, FrameType::Error);
    assert_eq!(body(&named_scope)["code"], "withdraw_scope_mismatch");
}

fn mode_scope(
    mode: &subc_protocol::call_mode::CallMode,
) -> Option<subc_protocol::scope::ScopeStamp> {
    use subc_protocol::call_mode::CallMode;
    use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
    let attributes = ScopeAttributes::new()
        .with_agent_id(Some("catalog-test".into()))
        .with_delegates(true);
    let attributes = match mode {
        CallMode::Codemode => attributes.with_run_id(Some("run-test".into())),
        CallMode::Flow => attributes.with_flow_id(Some("flow-test".into())),
        _ => return None,
    };
    Some(
        ScopeStamp::new(
            Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            "head",
            1,
            ScopeKind::Head,
        )
        .with_attributes(attributes)
        .with_owner_authorized(true),
    )
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn served_modes_reach_status_on_the_production_handler() {
    use subc_protocol::call_mode::CallMode;
    for mode in [CallMode::Classic, CallMode::Codemode, CallMode::Flow] {
        let planes = planes(true);
        let module = if mode == CallMode::Flow {
            "basal"
        } else {
            "prefrontal"
        };
        bind_with_scope_mode(&planes, 9, module, mode_scope(&mode), Some(mode.clone())).await;
        let response = exchange(
            &planes,
            9,
            json!({"name":"browser_use", "arguments":{"action":"status"}}),
        )
        .await;
        assert_eq!(
            response.header.ty,
            FrameType::Response,
            "{mode:?}: {}",
            body(&response)
        );
        assert_eq!(
            body(&response)["structuredContent"]["outcome"],
            "no_session",
            "{mode:?}"
        );
        let result: cortexkit_role_tool_provider::result::ToolResult =
            serde_json::from_slice(&response.body).unwrap();
        cortexkit_role_tool_provider::result::validate(&result).unwrap();
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn browser_use_own_tab_actions_explain_how_to_open_a_page() {
    let planes = planes(true);
    bind(&planes, 9, "prefrontal").await;
    let remedy = r#"open_tab and claim_tab act only on the person's Chrome (browser: "user"). In your own browser, use navigate: it opens the page and starts the browser if needed."#;
    for action in ["open_tab", "claim_tab"] {
        for browser in [None, Some("own")] {
            let mut arguments = json!({"action": action});
            if let Some(browser) = browser {
                arguments["browser"] = json!(browser);
            }
            let response = exchange(
                &planes,
                9,
                json!({"name":"browser_use", "arguments":arguments}),
            )
            .await;
            let reply = body(&response);
            assert_eq!(response.header.ty, FrameType::Response, "{arguments}");
            assert_eq!(
                reply["content"],
                json!([{"type":"text", "text":format!("Invalid request.\n{remedy}\nField action: unsupported value.")}]),
                "{arguments}"
            );
            assert_eq!(reply["structuredContent"]["remedy"], remedy, "{arguments}");
        }
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn release_tab_on_own_browser_has_its_own_remedy() {
    let planes = planes(true);
    bind(&planes, 9, "prefrontal").await;
    for arguments in [
        json!({"action":"release_tab","tab":"tab-1"}),
        json!({"action":"release_tab","browser":"own","tab":"tab-1"}),
    ] {
        let response = exchange(
            &planes,
            9,
            json!({"name":"browser_use","arguments":arguments}),
        )
        .await;
        assert_eq!(response.header.ty, FrameType::Response);
        let reply = body(&response);
        let remedy = r#"release_tab acts only on the person's Chrome (browser: "user"). Your own browser has no single-tab return; use close to end its session."#;
        assert_eq!(
            reply["structuredContent"],
            json!({"outcome":"invalid_request","context":null,"session":null,"detail":{"field":"action","reason_code":"unsupported_value"},"remedy":remedy})
        );
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn model_call_step_does_not_change_dispatch() {
    let planes = planes(true);
    bind(&planes, 9, "prefrontal").await;
    let mut request = json!({"name":"browser_use","arguments":{"action":"status"}});
    let plain = exchange(&planes, 9, request.clone()).await;
    assert_eq!(plain.header.ty, FrameType::Response);
    assert_eq!(body(&plain)["structuredContent"]["outcome"], "no_session");

    for step in [
        json!({"message_id":"message","index":1,"earlier":[0],"done":[]}),
        Value::Null,
    ] {
        request["step"] = step;
        let with_step = exchange(&planes, 9, request.clone()).await;
        assert_eq!(with_step.header.ty, plain.header.ty);
        assert_eq!(with_step.body, plain.body, "{}", body(&with_step));
    }
}

#[tokio::test]
async fn unknown_mode_refused_before_grants_and_argument_dispatch() {
    use subc_protocol::call_mode::CallMode;
    let planes = planes(true);
    bind_with_scope_mode(
        &planes,
        9,
        "prefrontal",
        None,
        Some(CallMode::Unknown("future-mode".into())),
    )
    .await;
    let response = exchange(&planes, 9, json!({"name":"browser_use", "arguments":{"action":"open_grant", "origins":["https://example.com"], "hazards":[]}, "call_key":"unknown-mode-key"})).await;
    assert_eq!(response.header.ty, FrameType::Error);
    assert_eq!(body(&response)["code"], "call_mode_unsupported");
    assert_eq!(
        body(&response)["detail"],
        json!({"tool":"browser_use", "mode":"future-mode"})
    );
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn codemode_never_elicits_a_consent_card() {
    use subc_protocol::call_mode::CallMode;
    let service = super::support::computer::cingulate::ScriptedCarrier::default();
    let planes = service.install(planes(true));
    let typed = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: Some(CallMode::Codemode),
        route_channel: 9,
        epoch: 3,
        target: RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        identity: BindIdentity::new("test", "test-session"),
        principal: Some(Principal::Reserved {
            module_id: "prefrontal".into(),
        }),
        consumer_capabilities: Some(vec![
            "elicitation".into(),
            cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into(),
        ]),
        scope: mode_scope(&CallMode::Codemode),
        admission_facts: Some(
            json!({"agentProjectId":"catalog-test", "sessionKind":"primary", "effectiveCapabilityScope":["*"]}),
        ),
    };
    let ack = exchange(&planes, 0, serde_json::to_value(typed).unwrap()).await;
    assert_eq!(ack.header.ty, FrameType::Response);
    let reply = exchange(&planes, 9, json!({"name":"browser_use", "arguments":{"action":"open_grant", "origins":["https://example.com"], "hazards":[]}})).await;
    assert_eq!(reply.header.ty, FrameType::Response);
    let reply = body(&reply);
    assert_eq!(reply["structuredContent"]["outcome"], "consent_unavailable");
    assert_eq!(reply["structuredContent"]["detail"]["reason"], "agent_run");
    assert_eq!(reply["isError"], true);
    assert_eq!(reply["errorCode"], "consent_unavailable");
    assert!(
        service.questions().is_empty(),
        "codemode raises no permission card"
    );
    assert!(
        service.calls().is_empty(),
        "codemode opens no consent request"
    );
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn flow_still_refuses_consent_on_the_production_handler() {
    use subc_protocol::call_mode::CallMode;
    let planes = planes(true);
    bind_with_scope_mode(
        &planes,
        9,
        "basal",
        mode_scope(&CallMode::Flow),
        Some(CallMode::Flow),
    )
    .await;
    let response = exchange(&planes, 9, json!({"name":"browser_use", "arguments":{"action":"open_grant", "origins":["https://example.com"], "hazards":[]}})).await;
    assert_eq!(response.header.ty, FrameType::Response);
    assert_eq!(
        body(&response)["structuredContent"]["outcome"],
        "consent_unavailable"
    );
    assert_eq!(
        body(&response)["structuredContent"]["detail"]["reason"],
        "unattended_flow"
    );
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn classic_still_elicits_a_consent_card() {
    let service = super::support::computer::cingulate::ScriptedCarrier::default();
    let mut planes = service.install(planes(true));
    planes.management = std::sync::Arc::new(
        cerebellum::management::ManagementPlane::new(std::sync::Arc::new(
            cerebellum::management::PlatformResolver::new(),
        ))
        .with_agent_grants(std::sync::Arc::new(
            cerebellum::agent_grants::AgentGrants::in_memory(Some("catalog-test-machine".into())),
        )),
    );
    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: Some(subc_protocol::call_mode::CallMode::Classic),
        route_channel: 9,
        epoch: 3,
        target: RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        identity: BindIdentity::new("test", "test-session"),
        principal: Some(Principal::Reserved {
            module_id: "prefrontal".into(),
        }),
        consumer_capabilities: Some(vec![
            "elicitation".into(),
            cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into(),
        ]),
        scope: Some(super::support::computer::cingulate::stamp("catalog-test")),
        admission_facts: Some(
            json!({"agentProjectId":"catalog-test", "sessionKind":"primary", "effectiveCapabilityScope":["*"]}),
        ),
    };
    assert_eq!(
        exchange(&planes, 0, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
    let (tx, mut rx) = mpsc::channel(8);
    let request = Frame::build_with_version(PROTOCOL_VERSION, FrameType::Request,
        Flags::new(false, Priority::Interactive, false), 9, 3, 2,
        serde_json::to_vec(&json!({"name":"browser_use", "arguments":{"action":"open_grant", "origins":["https://example.com"], "hazards":[]}})).unwrap()).unwrap();
    cerebellum::handle_frame_for_test(request, &tx, &planes)
        .await
        .unwrap();
    let frame = tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        frame.header.ty,
        FrameType::Response,
        "the agent receives no permission Request frame"
    );
    let reply = body(&frame);
    assert_eq!(reply["structuredContent"]["outcome"], "consent_pending");
    let card = service.card(9, 3).await;
    assert_eq!(reply["structuredContent"]["ask_id"], body(&card)["id"]);
    assert_eq!(
        service
            .calls()
            .iter()
            .map(|(method, _)| method.as_str())
            .collect::<Vec<_>>(),
        ["consent.request", "consent.detach"]
    );
    assert!(
        rx.try_recv().is_err(),
        "no reverse request or duplicate reply"
    );
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn call_members_cannot_enable_a_result_reader() {
    let planes = planes(true);
    bind_with_readers(&planes, 9, "prefrontal", None, None, None).await;
    let response = exchange(
        &planes,
        9,
        json!({"name":"browser_use",
        "arguments":{"action":"status"}, "consumer_capabilities":[cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY]}),
    )
    .await;
    assert_eq!(response.header.ty, FrameType::Response);
    let reply = body(&response);
    assert_eq!(reply["outcome"], "invalid_request");
    assert_eq!(reply["detail"]["field"], "consumer_capabilities");
    assert!(reply.get("content").is_none());
    let status = exchange(
        &planes,
        9,
        json!({"name":"browser_use", "arguments":{"action":"status"}}),
    )
    .await;
    assert_eq!(status.body.as_slice(), br#"{"outcome":"no_session"}"#);
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn keyed_replays_use_the_current_routes_result_reader() {
    for first_reads in [false, true] {
        let planes = planes(true);
        let declaration = |reads| {
            if reads {
                Some(vec![
                    cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into(),
                ])
            } else {
                None
            }
        };
        bind_with_readers(
            &planes,
            9,
            "prefrontal",
            None,
            None,
            declaration(first_reads),
        )
        .await;
        bind_with_readers(
            &planes,
            10,
            "prefrontal",
            None,
            None,
            declaration(!first_reads),
        )
        .await;
        let call = json!({"name":"browser_use", "arguments":{"action":"status", "unexpected":true}, "call_key":"format-replay"});
        let first = exchange(&planes, 9, call.clone()).await;
        assert_eq!(first.header.ty, FrameType::Response);
        let first_body = body(&first);
        let legacy = first_body.get("structuredContent").unwrap_or(&first_body);
        assert_eq!(legacy["outcome"], "invalid_request");
        let second = exchange(&planes, 10, call.clone()).await;
        assert_eq!(second.header.ty, FrameType::Response, "{}", body(&second));
        let second_body = body(&second);
        if first_reads {
            assert_eq!(second.body, serde_json::to_vec(legacy).unwrap());
        } else {
            let result: cortexkit_role_tool_provider::result::ToolResult =
                serde_json::from_slice(&second.body).unwrap();
            cortexkit_role_tool_provider::result::validate(&result).unwrap();
            assert_eq!(second_body["structuredContent"], *legacy);
        }
        assert_eq!(second.body, exchange(&planes, 10, call).await.body);
    }
}

/// Capture the exact `tool.catalog` response bodies Chat Views fetches to learn
/// the current catalog `generation` before it retains a `tool.views` view.
/// The capture goes through the production frame dispatcher.
///
/// Chat Views sends `{"name":"tool.catalog","arguments":{}}`. The provider
/// serves no presets: a non-null outer `preset` is refused. The default reply
/// carries `generation` (equal to `catalog_digest`); preset refusals are ERROR
/// bodies with no generation.
#[tokio::test]
#[ignore = "generator: explicit phone-reader sample generator"]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn export_phone_reader_provider_catalog() {
    use std::path::PathBuf;

    let output = std::env::var_os("CK_PHONE_READER_VIEW_OUTPUT")
        .map(PathBuf::from)
        .expect("set CK_PHONE_READER_VIEW_OUTPUT to an empty capture directory");
    std::fs::create_dir_all(&output).unwrap();

    #[cfg(any(target_os = "macos", windows))]
    let mut planes = planes(true);
    #[cfg(not(any(target_os = "macos", windows)))]
    let planes = planes(true);
    #[cfg(any(target_os = "macos", windows))]
    {
        planes.computer_admitted = Arc::new(["computer.wait".into()].into());
    }
    bind(&planes, 9, "prefrontal").await;

    // Default request, as Chat Views sends it: empty arguments.
    let reply = catalog(&planes, json!({})).await;
    assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
    let answer: CatalogAnswer = serde_json::from_slice(&reply.body).unwrap();
    assert!(
        !answer.generation.is_empty(),
        "catalog reply carries generation"
    );
    assert_eq!(answer.generation, answer.catalog_digest);
    let digest_prefix = answer
        .generation
        .get(..8)
        .unwrap_or(&answer.generation)
        .to_owned();
    let platform = std::env::consts::OS;
    std::fs::write(
        output.join(format!(
            "tool-catalog_{platform}_catalog-{digest_prefix}_default.json"
        )),
        &reply.body,
    )
    .unwrap();

    // Head and worker presets are not distinguished: the provider serves no
    // presets, so capture the actual refusal bodies.
    for preset in ["head", "worker"] {
        let refusal = exchange(
            &planes,
            9,
            json!({"name":"tool.catalog","arguments":{},"preset":preset}),
        )
        .await;
        assert_eq!(refusal.header.ty, FrameType::Error, "{preset}");
        let refusal_body = body(&refusal);
        assert_eq!(refusal_body["code"], "invalid_request");
        assert_eq!(refusal_body["detail"]["field"], "preset");
        std::fs::write(
            output.join(format!("tool-catalog_preset-{preset}.json")),
            &refusal.body,
        )
        .unwrap();
    }
}
