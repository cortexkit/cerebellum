//! The published role suite enters the production frame dispatcher with real
//! route binds. A separate test checks catalog bytes through the real daemon.

#![cfg_attr(
    all(windows, not(windows_agent_browser_reviewed)),
    allow(
        dead_code,
        unused_imports,
        reason = "browser test routes need the Windows release key"
    )
)]

use super::*;
use crate::hang_guard::HANG_GUARD;
use async_trait::async_trait;
use cerebellum::journal::call_records::{CallRecords, FilesystemCallRecordStorage};
use cerebellum::{BrowserConfig, JournalPersistence, Planes};
use cerebellum_core::health::HealthState;
use cortexkit_role_tool_provider::catalog::ToolVersion;
use cortexkit_role_tool_provider::result;
use cortexkit_role_tool_provider::scope::ScopeIdentity;
use cortexkit_role_tool_provider_conformance::{
    harness::{
        Harness, HarnessError, KillPoint, KillReport, PointDeclaration, RouteStamp, Trigger,
    },
    run_suite, CallModeProbe, CallSpec, Capability, CaseOutcome, Exchange,
    InitialToolVersionFixture, MinorVersionProbe, ObservedFrame, RouteFailure, ScopedPrincipals,
    SuiteReport, SuiteVerdict, ToolProviderSubject, ToolRoute, ToolVersionFixture,
};
use std::collections::BTreeSet;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use subc_protocol::call_mode::CallMode;
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};

struct Subject {
    computer: Option<ComputerVersion>,
}
struct ComputerVersion {
    schema: Value,
    shipped_tp1: Option<&'static str>,
}
struct Route {
    planes: Arc<Planes>,
    channel: u16,
    /// A second route, opened as an automation's own. Calls to the tool for new
    /// mail go over it, because the provider answers them on no other kind.
    automation_channel: Option<u16>,
}
static NEXT: AtomicU64 = AtomicU64::new(1);
const OWNER: &str = "reserved:prefrontal";
const HEAD_REF: &str = "conformance-head";
const BROWSER: Subject = Subject { computer: None };

fn computer_probe_arguments() -> Value {
    json!({"action":"takeover_move","image_id":"fixture-image","to":{"x":1,"y":1}})
}

/// The first check of an automation, which has no cursor yet. The Fonso has no
/// address here, so the reply says that and nobody's Mail is asked.
fn new_mail_call(tool: &str) -> CallSpec {
    (tool.into(), json!({}))
}

fn frame(channel: u16, body: Value) -> Frame {
    Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        channel,
        if channel == 0 { 0 } else { 3 },
        NEXT.fetch_add(1, Ordering::Relaxed),
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}
fn principal(label: &str) -> Principal {
    Principal::Reserved {
        module_id: label.strip_prefix("reserved:").unwrap().into(),
    }
}
fn config() -> BrowserConfig {
    BrowserConfig {
        executable_path: None,
        expected_identity: None,
        launch_handshake_deadline_ms: 100,
        termination_grace_period_ms: 100,
        browser_idle_timeout_ms: 60_000,
        browser_exit_observation_deadline_ms: 100,
        navigation_settle_deadline_ms: 100,
    }
}

async fn bind_reader_route(
    planes: &Arc<Planes>,
    stamp: &RouteStamp,
    consumer_capabilities: Option<Vec<String>>,
) -> Result<Route, HarnessError> {
    let scope = stamp.scope.as_ref().map(|scope| {
        ScopeStamp::new(
            principal(&scope.owner),
            scope.scope_ref.clone(),
            scope.scope_epoch,
            ScopeKind::Ephemeral,
        )
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some("conformance".into()))
                .with_run_id(Some(scope.scope_ref.clone())),
        )
        .with_owner_authorized(true)
        .with_parent(Some(ScopeParent::new(principal(OWNER), HEAD_REF, 1)))
        .with_parent_state(Some(ParentState::Linked))
    });
    bind_route(
        planes,
        principal(&stamp.principal),
        scope,
        (stamp.principal == "reserved:basal").then_some(CallMode::Codemode),
        consumer_capabilities,
    )
    .await
}

async fn bind_route(
    planes: &Arc<Planes>,
    principal: Principal,
    scope: Option<ScopeStamp>,
    call_mode: Option<CallMode>,
    consumer_capabilities: Option<Vec<String>>,
) -> Result<Route, HarnessError> {
    let channel = u16::try_from(NEXT.fetch_add(1, Ordering::Relaxed)).unwrap();
    let browser_operations: Vec<_> = cerebellum::browser_wire_surface(true)
        .into_iter()
        .filter_map(|(name, reachable)| reachable.then_some(name))
        .collect();
    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode,
        route_channel: channel,
        epoch: 3,
        target: RouteTarget::ToolProvider {
            module_id: MODULE_ID.into(),
        },
        identity: BindIdentity::new("conformance", "test-session"),
        principal: Some(principal),
        consumer_capabilities,
        admission_facts: Some(
            json!({"agentProjectId":"conformance","sessionKind":"primary","effectiveCapabilityScope":["*"],"browserControlOperations":browser_operations}),
        ),
        scope,
    };
    let (tx, mut rx) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(frame(0, serde_json::to_value(bind).unwrap()), &tx, planes)
        .await
        .map_err(|error| HarnessError::new(error.to_string()))?;
    let reply = rx.recv().await.unwrap();
    assert_eq!(
        reply.header.ty,
        FrameType::Response,
        "bind refused: {}",
        String::from_utf8_lossy(&reply.body)
    );
    Ok(Route {
        planes: planes.clone(),
        channel,
        automation_channel: None,
    })
}

/// The route of an automation that may act for its Fonso.
async fn bind_automation_route(
    planes: &Arc<Planes>,
    consumer_capabilities: Option<Vec<String>>,
) -> Result<Route, HarnessError> {
    let flow = ScopeStamp::new(principal(OWNER), "conformance-flow", 1, ScopeKind::Head)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some("conformance".into()))
                .with_flow_id(Some("conformance-flow".into()))
                .with_delegates(true),
        )
        .with_owner_authorized(true);
    bind_route(
        planes,
        principal("reserved:basal"),
        Some(flow),
        Some(CallMode::Flow),
        consumer_capabilities,
    )
    .await
}

impl Subject {
    async fn bind_reader(
        &self,
        planes: &Arc<Planes>,
        stamp: &RouteStamp,
        consumer_capabilities: Option<Vec<String>>,
    ) -> Result<Route, HarnessError> {
        if self.computer.is_some() && stamp.scope.is_none() {
            // A flow route refuses takeover after admitting the schema pin,
            // without dispatching input or requiring a desktop.
            return bind_automation_route(planes, consumer_capabilities).await;
        }
        let mut route = bind_reader_route(planes, stamp, consumer_capabilities.clone()).await?;
        if new_mail_tool().is_some() {
            let automation = bind_automation_route(planes, consumer_capabilities).await?;
            route.automation_channel = Some(automation.channel);
        }
        Ok(route)
    }
}

#[async_trait]
impl Harness for Subject {
    type Handle = Arc<Planes>;
    type Route = Route;

    fn declared_points(&self) -> Vec<PointDeclaration> {
        Vec::new()
    }
    async fn spawn(&self, root: &Path) -> Result<Arc<Planes>, HarnessError> {
        let mut planes = Planes::with_browser_config_journaling(
            Arc::new(HealthState::new()),
            Some(config()),
            JournalPersistence::Isolated,
        );
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(computer) = &self.computer {
            planes.computer_admitted = Arc::new(
                computer.schema["properties"]["action"]["enum"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|action| {
                        cerebellum::flat_tools::computer_capability(action.as_str().unwrap())
                            .unwrap()
                    })
                    .collect(),
            );
            // Keep the advertised action set but prevent access to a native desktop.
            planes.computer =
                Err(cerebellum::computer_capability::ComputerPlaneUnavailable::CaptureCustody);
        }
        planes.calls = Arc::new(CallRecords::open(
            Box::new(FilesystemCallRecordStorage::new(
                root.join("call_records.jsonl"),
            )),
            0,
        ));
        let planes = Arc::new(planes);
        // The suite opens codemode routes as reserved:basal in a run owned by
        // the supervising module. Production requires a live, delegating head route.
        // Because the route's principal (basal) differs from the scope owner
        // (the supervising module), the late-result cases can tell whether results
        // are held and served per carrying principal, as the contract
        // requires, or wrongly per scope owner.
        let head = ScopeStamp::new(principal(OWNER), HEAD_REF, 1, ScopeKind::Head)
            .with_attributes(
                ScopeAttributes::new()
                    .with_agent_id(Some("conformance".into()))
                    .with_delegates(true),
            )
            .with_owner_authorized(true);
        bind_route(&planes, principal(OWNER), Some(head), None, None).await?;
        Ok(planes)
    }
    async fn route(&self, planes: &Arc<Planes>, stamp: &RouteStamp) -> Result<Route, HarnessError> {
        self.bind_reader(planes, stamp, None).await
    }
    async fn kill_at(
        &self,
        _: Arc<Planes>,
        _: &KillPoint,
        _: Trigger<'_>,
    ) -> Result<KillReport, HarnessError> {
        Err(HarnessError::new(
            "no approval crash points declared by this harness",
        ))
    }
    async fn restart(&self, _: &Path) -> Result<Arc<Planes>, HarnessError> {
        Err(HarnessError::new(
            "no crash fixture declared by this harness",
        ))
    }
}

#[async_trait]
impl ToolRoute for Route {
    async fn request(&self, body: Value) -> Result<Exchange, RouteFailure> {
        let new_mail = body["name"].as_str().is_some_and(is_new_mail_tool);
        let tool = body["name"]
            .as_str()
            .filter(|name| {
                new_mail || matches!(*name, "browser_use" | "computer_use" | "ability_use")
            })
            .map(str::to_owned);
        let channel = self
            .automation_channel
            .filter(|_| new_mail)
            .unwrap_or(self.channel);
        let (tx, mut rx) = mpsc::channel(64);
        cerebellum::handle_frame_for_test(frame(channel, body), &tx, &self.planes)
            .await
            .map_err(|error| RouteFailure::new(error.to_string()))?;
        drop(tx);
        let mut frames = Vec::new();
        while let Some(frame) = rx.recv().await {
            frames.push(match frame.header.ty {
                FrameType::Response => {
                    let value = serde_json::from_slice(&frame.body).unwrap();
                    if let Some(tool) = tool.as_deref() {
                        check_model_visible_size(tool, &value)?;
                    }
                    ObservedFrame::Response(value)
                }
                FrameType::Error => {
                    ObservedFrame::Error(serde_json::from_slice(&frame.body).unwrap())
                }
                FrameType::StreamEnd => ObservedFrame::StreamEnd,
                _ => {
                    ObservedFrame::Data(serde_json::from_slice(&frame.body).unwrap_or(Value::Null))
                }
            });
        }
        Ok(Exchange { frames })
    }
    async fn request_then_cancel(&self, _: Value) -> Result<Exchange, RouteFailure> {
        Err(RouteFailure::new(
            "no deterministic slow action in the browser-free harness",
        ))
    }
}

fn is_new_mail_tool(name: &str) -> bool {
    new_mail_tool() == Some(name)
}

fn check_model_visible_size(tool: &str, body: &Value) -> Result<(), RouteFailure> {
    let (bytes, lines) = match serde_json::from_value::<result::ToolResult>(body.clone()) {
        Ok(result) => (
            result::model_visible_bytes(&result),
            result::model_visible_lines(&result),
        ),
        Err(_) => (
            result::legacy_model_visible_bytes(body),
            result::legacy_model_visible_lines(body),
        ),
    };
    if bytes > result::MAX_MODEL_VISIBLE_BYTES || lines > result::MAX_MODEL_VISIBLE_LINES {
        return Err(RouteFailure::new(format!(
            "{tool} reply has {bytes} model-visible bytes and {lines} model-visible lines"
        )));
    }
    Ok(())
}

#[async_trait]
impl ToolProviderSubject for Subject {
    async fn route_with_consumer_capabilities(
        &self,
        handle: &Self::Handle,
        stamp: &RouteStamp,
        consumer_capabilities: &[String],
    ) -> Result<Self::Route, HarnessError> {
        self.bind_reader(handle, stamp, Some(consumer_capabilities.to_vec()))
            .await
    }

    fn capabilities(&self) -> BTreeSet<Capability> {
        let mut capabilities = BTreeSet::from([
            Capability::CallKey,
            Capability::CatalogTools,
            Capability::CatalogDirect,
            Capability::SchemaPin,
            Capability::ScopeStamp,
            Capability::LateResults,
        ]);
        if self.computer.is_none() {
            capabilities.insert(Capability::DisableTool);
            // Without the tool for new mail every tool serves every known mode,
            // so there is no refusal to probe.
            if new_mail_tool().is_some() {
                capabilities.insert(Capability::CallModes);
            }
        }
        capabilities
    }
    fn plain_stamp(&self) -> RouteStamp {
        RouteStamp {
            principal: if self.computer.is_some() {
                "reserved:basal"
            } else {
                OWNER
            }
            .into(),
            scope: None,
        }
    }
    fn scoped_principals(&self) -> Option<ScopedPrincipals> {
        Some(ScopedPrincipals {
            scope: ScopeIdentity {
                owner: OWNER.into(),
                scope_ref: "scope".into(),
                scope_epoch: 1,
            },
            other_scope: ScopeIdentity {
                owner: OWNER.into(),
                scope_ref: "other-scope".into(),
                scope_epoch: 1,
            },
            carrier: "reserved:basal".into(),
            other_carrier: OWNER.into(),
        })
    }
    fn catalog_arguments(&self) -> Value {
        json!({"params":{}})
    }
    fn quick_call(&self) -> CallSpec {
        ("browser_use".into(), json!({"action":"status"}))
    }
    fn tool_version_fixture(&self) -> Option<ToolVersionFixture> {
        if self.computer.is_some() {
            return None;
        }
        const SHIPPED: &str =
            "tp1:browser_use:e1b534c70f50f0f50b03ab190ee62389011feac9a04dba6d54f965ac4228b786:1";
        const REGIONS: &str =
            "tp1:browser_use:5b46497176a6e025850b51f527aa4d833d1b38cff32f9df6743b6ca7bb6a9a65:1";
        let kept: Value =
            serde_json::from_str(include_str!("../../resources/tool-views/published-v5.json"))
                .unwrap();
        let current: Value =
            serde_json::from_str(include_str!("../../resources/tool-views/published-v6.json"))
                .unwrap();
        let mut newer_schema = current[REGIONS]["tool"]["input_schema"].clone();
        newer_schema["properties"]["future_status_option"] = json!({"type":"boolean"});
        Some(ToolVersionFixture {
            tool: "browser_use".into(),
            older: MinorVersionProbe {
                version: ToolVersion::new(1, 2, 0),
                input_schema: kept[SHIPPED]["tool"]["input_schema"].clone(),
                arguments: json!({"action":"status"}),
            },
            newer: MinorVersionProbe {
                version: ToolVersion::new(1, 7, 0),
                input_schema: newer_schema,
                arguments: json!({"action":"status","future_status_option":true}),
            },
            shipped_tp1: SHIPPED.into(),
            argument_refusal_code: "invalid_request".into(),
        })
    }
    fn initial_tool_version_fixture(&self) -> Option<InitialToolVersionFixture> {
        let computer = self.computer.as_ref()?;
        let arguments = computer_probe_arguments();
        let mut newer_schema = computer.schema.clone();
        newer_schema["properties"]["future_move_option"] = json!({"type":"boolean"});
        let mut newer_arguments = arguments.clone();
        newer_arguments["future_move_option"] = json!(true);
        Some(InitialToolVersionFixture::new(
            "computer_use",
            arguments,
            MinorVersionProbe {
                version: ToolVersion::new(1, 1, 0),
                input_schema: newer_schema,
                arguments: newer_arguments,
            },
            computer.shipped_tp1.map(str::to_owned),
            "invalid_request",
        ))
    }
    fn tool_result_v1_calls(&self) -> Vec<CallSpec> {
        let mut calls = vec![
            self.quick_call(),
            (
                "ability_use".into(),
                json!({
                    "ability":"@cortexkit/ability-calendar", "action":"calendars.list", "input":{}
                }),
            ),
        ];
        if self.computer.is_some() {
            calls.push(("computer_use".into(), computer_probe_arguments()));
        }
        calls.extend(new_mail_tool().map(new_mail_call));
        calls
    }
    fn call_mode_probe(&self) -> Option<CallModeProbe> {
        Some(CallModeProbe {
            call: new_mail_call(new_mail_tool()?),
            unlisted_mode: CallMode::Classic,
        })
    }
    async fn route_with_mode(
        &self,
        planes: &Arc<Planes>,
        stamp: &RouteStamp,
        mode: &CallMode,
    ) -> Result<Route, HarnessError> {
        match mode {
            CallMode::Classic => {
                bind_route(planes, principal(&stamp.principal), None, None, None).await
            }
            CallMode::Flow => bind_automation_route(planes, None).await,
            _ => Err(HarnessError::new("no probe opens a route with this mode")),
        }
    }
    fn slow_call(&self) -> Option<CallSpec> {
        None
    }
    fn disabled_tool(&self) -> Option<String> {
        self.computer.is_none().then(|| "computer_use".into())
    }
    fn held_call(&self, _: &Path) -> Option<CallSpec> {
        None
    }
    async fn await_held(&self, _: &str) -> Result<(), HarnessError> {
        Err(HarnessError::new("no held action fixture"))
    }
    async fn approve(&self, _: &str) -> Result<(), HarnessError> {
        Err(HarnessError::new("no approval fixture"))
    }
    async fn settle(&self) {}
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn tool_provider_role_conforms_on_production_handler() {
    // Opening the provider writes the journal header, so keep the catalog
    // preflight out of the empty work directory required by the suite.
    let catalog_root = live_daemon_directory(0);
    let planes = BROWSER.spawn(&catalog_root).await.unwrap();
    let route = BROWSER
        .route(&planes, &BROWSER.plain_stamp())
        .await
        .unwrap();
    let catalog = served_catalog(&route).await;
    let browser = catalog
        .tools
        .iter()
        .find(|tool| tool.name == "browser_use")
        .expect("the portability case must check the shipped browser tool");
    assert!(browser.input_schema["properties"]["action"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("fill_login")));
    // The suite accepts any well-formed reply, even one about a failure inside
    // the provider. The example call must get as far as the missing permission.
    if let Some((name, arguments)) = new_mail_tool().map(new_mail_call) {
        let exchange = route
            .request(json!({"name": name, "arguments": arguments}))
            .await
            .unwrap();
        let [ObservedFrame::Response(reply)] = exchange.frames.as_slice() else {
            panic!(
                "the example call got no single reply: {:?}",
                exchange.frames
            );
        };
        assert_eq!(reply, &json!({"outcome": "mail_address_off"}));
    }
    drop((route, planes));
    let _ = fs::remove_dir_all(catalog_root);
    let root = live_daemon_directory(0);
    let report = run_suite(&BROWSER, &root).await.unwrap();
    let report_text = report.render();
    println!("{report_text}");
    // Only the tool for new mail leaves out a known mode, so a build without it
    // has no restricted-mode probe. Unknown bind modes have separate handler
    // tests.
    if new_mail_tool().is_some() {
        assert!(report_text.contains("PASS call_mode_matches_catalog"));
    } else {
        assert!(report_text.contains("SKIP call_mode_matches_catalog"));
    }
    assert!(report_text.contains("PASS tool_result_v1_valid"));
    assert!(report_text.contains("PASS catalog_schemas_portable"));
    assert!(report_text.contains("PASS late_results_incarnation_change_refused"));
    for case in [
        "catalog_tools_narrowed",
        "catalog_tools_refused",
        "catalog_direct_narrowed",
        "catalog_direct_refused",
    ] {
        assert_eq!(report.outcome(case), Some(&CaseOutcome::Passed), "{case}");
    }
    assert_version_cases_pass(&report);
    // The catalog serves no system-prompt text. This fixture has no installed
    // browser for an approval-gated or slow cancellable action and
    // no durable Prepared/Authorized approval states with real process kills.
    // Report those cases as skips, not simulated passes. Scoped withdrawal and
    // login-specific cursor/ack lifecycles have separate handler tests.
    assert!(matches!(
        report.verdict,
        SuiteVerdict::ConformingForDeclaredCapabilities { .. }
    ));
    let _ = fs::remove_dir_all(root);
}

fn assert_version_cases_pass(report: &SuiteReport) {
    for case in [
        "tool_versions_newer_minor_argument_refused",
        "tool_versions_different_major_refused",
        "tool_versions_malformed_pin_refused",
        "tool_versions_older_minor_accepted",
        "tool_versions_shipped_tp1_admitted",
    ] {
        assert_eq!(report.outcome(case), Some(&CaseOutcome::Passed), "{case}");
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn computer_initial_version_conforms_on_production_handler() {
    #[cfg(target_os = "macos")]
    let (published, pin, shipped_tp1) = (
        include_str!("../../resources/tool-views/published-v1.json"),
        "tp1:computer_use:9ee42a746247a28d0b25686acd76b0687e8b6c7f439d0776fd5d6fd9cc67b9a2:1",
        true,
    );
    // Linux's saved view predates its callable catalog entry, so the legacy
    // schema pin identifies the saved view but was never shipped for calls.
    #[cfg(target_os = "linux")]
    let (published, pin, shipped_tp1) = (
        include_str!("../../resources/tool-views/published-v7.json"),
        "tp1:computer_use:cc555e755e3d90bb6374d365b15cdf8709814c0d294a1b6dd523bb85cc266ab4:1",
        false,
    );
    let published: Value = serde_json::from_str(published).unwrap();
    let subject = Subject {
        computer: Some(ComputerVersion {
            schema: published[pin]["tool"]["input_schema"].clone(),
            shipped_tp1: shipped_tp1.then_some(pin),
        }),
    };
    let root = live_daemon_directory(0);
    let report = run_suite(&subject, &root).await.unwrap();
    println!("{}", report.render());
    assert_version_cases_pass(&report);
    assert!(matches!(
        report.verdict,
        SuiteVerdict::ConformingForDeclaredCapabilities { .. }
    ));
    let _ = fs::remove_dir_all(root);
}

async fn served_catalog(route: &Route) -> cortexkit_role_tool_provider::catalog::CatalogAnswer {
    let exchange = route
        .request(json!({"name":"tool.catalog","arguments":BROWSER.catalog_arguments()}))
        .await
        .unwrap();
    let [ObservedFrame::Response(answer)] = exchange.frames.as_slice() else {
        panic!("catalog did not return one response: {:?}", exchange.frames);
    };
    serde_json::from_value(answer.clone()).unwrap()
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "generator: explicit served-catalog export; requires the release build attestations"]
async fn export_served_flat_tools() {
    let root = live_daemon_directory(0);
    let planes = BROWSER.spawn(&root).await.unwrap();
    let route = BROWSER
        .route(&planes, &BROWSER.plain_stamp())
        .await
        .unwrap();
    let catalog = served_catalog(&route).await;
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/scratch");
    fs::create_dir_all(&scratch).unwrap();
    for name in ["browser_use", "computer_use"] {
        let tool = catalog.tools.iter().find(|tool| tool.name == name).unwrap();
        let bytes = serde_json::to_vec(tool).unwrap();
        fs::write(scratch.join(format!("served-{name}.json")), &bytes).unwrap();
        let definition = serde_json::to_vec(&json!({
            "name":tool.name,"description":tool.description,"input_schema":tool.input_schema
        }))
        .unwrap();
        println!(
            "{name}: served entry {} bytes sha256={}; definition {} bytes sha256={}; schema={}",
            bytes.len(),
            cerebellum::manifest::sha256_hex(&bytes),
            definition.len(),
            cerebellum::manifest::sha256_hex(&definition),
            tool.schema_digest
        );
    }
    let _ = fs::remove_dir_all(root);
}

// This compares a live browser_use registration, which only macOS and Linux serve.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn live_daemon_catalog_preserves_registered_flat_definition() {
    let Some(home) = managed_settings::fenced_home(
        "tool_provider::live_daemon_catalog_preserves_registered_flat_definition",
        HANG_GUARD,
    )
    .await
    else {
        return;
    };
    let (mut daemon, connection) = start_live_daemon_with_browser(true, home).await;
    managed_settings::record_phase("connecting and authenticating the client");
    let mut client = connect_client(&connection).await;
    managed_settings::record_phase("waiting for module registration in the catalog");
    let registered = wait_for_cerebellum_catalog(&mut client).await;
    managed_settings::record_phase("finding tools in the registered catalog");
    let ClientControlResponse::CatalogList { modules, .. } = registered else {
        panic!("expected catalog");
    };
    let tools = modules
        .iter()
        .find(|module| module.module_id == MODULE_ID)
        .unwrap()
        .roles
        .iter()
        .find_map(|role| {
            if let ProviderRole::ToolProvider { tools, .. } = role {
                Some(tools)
            } else {
                None
            }
        })
        .unwrap();
    managed_settings::record_phase("opening a route that requires managed settings");
    let address = open_live_route(&mut client).await;
    managed_settings::record_phase("requesting the tool catalog through the live route");
    let mut request = frame(
        address.0,
        json!({"name":"tool.catalog","arguments":{"params":{}}}),
    );
    request.header.epoch = address.1;
    let corr = request.header.corr;
    write_frame(&mut client, &request).await.unwrap();
    let response = timeout(managed_settings::remaining_wait(HANG_GUARD), async {
        loop {
            let response = read_frame(&mut client).await.unwrap().unwrap();
            if response.header.corr == corr {
                break response;
            }
        }
    })
    .await
    .unwrap();
    managed_settings::record_phase("comparing the tool catalog to the registered definitions");
    assert_eq!(response.header.ty, FrameType::Response);
    let answer: cortexkit_role_tool_provider::catalog::CatalogAnswer =
        serde_json::from_slice(&response.body).unwrap();
    let expected: Vec<_> = ["browser_use", "ability_use"]
        .into_iter()
        .chain(new_mail_tool())
        .collect();
    assert_eq!(answer.tools.len(), expected.len());
    for name in expected {
        let flat = tools.iter().find(|tool| tool.name == name).unwrap();
        let definition = answer.tools.iter().find(|tool| tool.name == name).unwrap();
        assert_eq!(definition.description, flat.description);
        assert_eq!(
            serde_json::to_vec(&definition.input_schema).unwrap(),
            serde_json::to_vec(&flat.schema).unwrap()
        );
    }
    managed_settings::record_phase("closing the client and stopping the daemon");
    drop(client);
    daemon.stop().await;
    drop(daemon);
    managed_settings::record_phase("child finished its test body; parent still waiting for output");
}

#[cfg(windows)]
#[tokio::test]
async fn live_daemon_catalog_admits_the_agent_browser_only_with_the_windows_key() {
    let Some(home) = managed_settings::fenced_home(
        "tool_provider::live_daemon_catalog_admits_the_agent_browser_only_with_the_windows_key",
        HANG_GUARD,
    )
    .await
    else {
        return;
    };
    let (mut daemon, connection) = start_live_daemon_with_browser(true, home).await;
    let mut client = connect_client(&connection).await;
    let ClientControlResponse::CatalogList { modules, .. } =
        wait_for_cerebellum_catalog(&mut client).await
    else {
        panic!("expected catalog");
    };
    let module = modules
        .iter()
        .find(|module| module.module_id == MODULE_ID)
        .unwrap();
    let tools = module
        .roles
        .iter()
        .find_map(|role| match role {
            ProviderRole::ToolProvider { tools, .. } => Some(tools),
            _ => None,
        })
        .expect("the daemon must report the tool provider");
    assert_eq!(
        tools.iter().any(|tool| tool.name == "browser_use"),
        cfg!(windows_agent_browser_reviewed)
    );
    assert_eq!(
        tools.iter().any(|tool| tool.name.starts_with("browser.")),
        cfg!(windows_agent_browser_reviewed)
    );
    drop(client);
    daemon.stop().await;
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn tool_result_v1_requires_route_reader_declaration() {
    let root = live_daemon_directory(0);
    let planes = BROWSER.spawn(&root).await.unwrap();
    let stamp = BROWSER.plain_stamp();
    let legacy = bind_reader_route(&planes, &stamp, None).await.unwrap();
    let reader = BROWSER
        .route_with_consumer_capabilities(
            &planes,
            &stamp,
            &[cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into()],
        )
        .await
        .unwrap();
    let call = json!({"name":"browser_use", "arguments":{"action":"status"}});
    let legacy_reply = legacy.request(call.clone()).await.unwrap();
    let [ObservedFrame::Response(legacy_body)] = legacy_reply.frames.as_slice() else {
        panic!("legacy route did not produce exactly one response: {legacy_reply:?}");
    };
    assert_eq!(legacy_body, &json!({"outcome":"no_session"}));
    let reader_reply = reader.request(call).await.unwrap();
    let [ObservedFrame::Response(content)] = reader_reply.frames.as_slice() else {
        panic!("reader route did not produce exactly one response: {reader_reply:?}");
    };
    let result: cortexkit_role_tool_provider::result::ToolResult =
        serde_json::from_value(content.clone()).unwrap();
    cortexkit_role_tool_provider::result::validate(&result).unwrap();
    assert_eq!(
        result.structured_content.unwrap(),
        legacy_body.as_object().unwrap().clone()
    );
    let catalog_call = json!({"name":"tool.catalog", "arguments":{"params":{}}});
    assert_eq!(
        legacy.request(catalog_call.clone()).await.unwrap().frames,
        reader.request(catalog_call).await.unwrap().frames,
        "reader declarations must not change catalog metadata"
    );
    let _ = fs::remove_dir_all(root);
}
