//! Flow admission and consent over real daemon routes to the supervised binary.
#![cfg(unix)]

#[path = "support/basal_flow_scope.rs"]
mod basal_flow_scope;
#[path = "support/flow_revoke_bus.rs"]
mod flow_revoke_bus;
#[path = "it/support/hang_guard.rs"]
mod hang_guard;
#[path = "support/machine_health.rs"]
mod machine_health;
#[path = "support/machine_identity.rs"]
mod machine_identity;
#[path = "support/managed_settings.rs"]
mod managed_settings;
mod support;
use hang_guard::HANG_GUARD;

use cerebellum_core::config::DEFAULT_QUEUE_AGE_STALE_MS;
use cortexkit_test_support::fenced_subc_env_dir;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use subc_control::{CatalogState, ClientControlRequest, ClientControlResponse, ConsumerIdentity};
use subc_protocol::scope::{ScopeAttributes, ScopeCarrier, ScopeKind, ScopeRecord, ScopeSelector};
use subc_protocol::session::{
    HealthStatus, ModuleControlRequestFromModule, ModuleControlResponseToModule,
};
use subc_protocol::{
    BindIdentity, Frame, FrameType, ModuleHelloBody, Principal, RouteTarget, PROTOCOL_VERSION,
};
use subc_transport::{authenticate_client, connection_file, read_frame, write_frame};
use tokio::{
    net::TcpStream,
    sync::mpsc,
    time::{sleep, timeout},
};

const OWNER: &str = "prefrontal";
const AGENT: &str = "flow-live-agent";
const STARTUP: Duration = HANG_GUARD;
const STARTUP_POLL_INTERVAL: Duration = Duration::from_millis(20);
// The queue-age threshold is fixed, so applied settings report the default;
// health readiness is told apart by its status, not by the threshold.
const APPLIED_QUEUE_AGE_THRESHOLD_SECS: u64 = DEFAULT_QUEUE_AGE_STALE_MS / 1_000;
const SETTINGS_PENDING: &str = "settings_view_missing; check `ck config status`.";

async fn connect(connection: &subc_transport::ConnectionInfo) -> TcpStream {
    let endpoint = connection.endpoints.first().unwrap();
    let mut stream = TcpStream::connect(format!("{}:{}", endpoint.host, endpoint.port))
        .await
        .unwrap();
    authenticate_client(&mut stream, connection, HANG_GUARD)
        .await
        .unwrap();
    stream
}

async fn next_frame(stream: &mut TcpStream) -> Frame {
    timeout(HANG_GUARD, read_frame(stream))
        .await
        .expect("daemon answers")
        .unwrap()
        .expect("connection open")
}

async fn client_request(stream: &mut TcpStream, corr: u64, request: ClientControlRequest) -> Frame {
    let frame = Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        0,
        0,
        corr,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    write_frame(stream, &frame).await.unwrap();
    loop {
        let reply = next_frame(stream).await;
        assert_ne!(
            reply.header.ty,
            FrameType::Request,
            "unexpected reverse request: {}",
            String::from_utf8_lossy(&reply.body)
        );
        if reply.header.channel == 0 && reply.header.corr == corr {
            return reply;
        }
    }
}

fn control_response(frame: Frame) -> Result<ClientControlResponse, String> {
    if frame.header.ty != FrameType::Response {
        return Err(format!(
            "expected a control response, got {:?}: {}",
            frame.header.ty,
            String::from_utf8_lossy(&frame.body)
        ));
    }
    serde_json::from_slice(&frame.body)
        .map_err(|error| format!("invalid control response: {error}"))
}

async fn wait_for_route_readiness(
    mut request: impl AsyncFnMut(ClientControlRequest) -> Frame,
) -> Result<Vec<String>, String> {
    let tools = loop {
        let frame = request(ClientControlRequest::CatalogList {
            module_id: Some("cerebellum".into()),
        })
        .await;
        let response = control_response(frame)?;
        let ClientControlResponse::CatalogList { modules, .. } = response else {
            return Err(format!("expected a catalog list, got {response:?}"));
        };
        if let Some(entry) = modules.iter().find(|entry| {
            entry.module_id == "cerebellum"
                && entry.state == Some(CatalogState::Running)
                && entry.ready
        }) {
            break entry
                .roles
                .iter()
                .flat_map(|role| match role {
                    subc_protocol::manifest::ProviderRole::ToolProvider { tools, .. } => tools
                        .iter()
                        .map(|tool| tool.name.clone())
                        .collect::<Vec<_>>(),
                    _ => vec![],
                })
                .filter(|name| name.starts_with("computer."))
                .collect();
        }
        sleep(STARTUP_POLL_INTERVAL).await;
    };

    // A registered module can still be applying managed settings. Its health
    // reports the fixture's queue-age threshold only after applying it.
    loop {
        let frame = request(ClientControlRequest::SupervisorHealthProbe {
            module_id: "cerebellum".into(),
        })
        .await;
        let response = control_response(frame)?;
        let ClientControlResponse::SupervisorHealthProbe {
            module_id,
            status,
            detail,
            metrics,
            ..
        } = response
        else {
            return Err(format!(
                "expected a health probe response, got {response:?}"
            ));
        };
        let threshold = metrics.and_then(|m| m["queueAgeThresholdSecs"].as_u64());
        let (status, detail) = machine_health::without_identity_notice(status, detail);
        match (module_id.as_str(), status, detail.as_deref(), threshold) {
            ("cerebellum", HealthStatus::Ok, None, Some(APPLIED_QUEUE_AGE_THRESHOLD_SECS)) => {
                return Ok(tools);
            }
            ("cerebellum", HealthStatus::Degraded, Some(SETTINGS_PENDING), Some(secs))
                if secs == DEFAULT_QUEUE_AGE_STALE_MS / 1_000 =>
            {
                sleep(STARTUP_POLL_INTERVAL).await;
            }
            _ => {
                return Err(format!(
                    "unexpected health from {module_id}: {status:?}, detail={detail:?}, queueAgeThresholdSecs={threshold:?}"
                ));
            }
        }
    }
}

/// A connection authenticated with the launch nonce supplied by a helper
/// process spawned by the daemon.
struct Owner {
    writer: mpsc::Sender<Frame>,
    answers: mpsc::Receiver<Frame>,
}

impl Owner {
    async fn register(
        connection: &subc_transport::ConnectionInfo,
        nonce: &str,
        module_id: &str,
        bus_url: Option<String>,
    ) -> Self {
        let mut stream = connect(connection).await;
        let mut hello = serde_json::to_value(ModuleHelloBody {
            manifest: cerebellum::manifest::build(module_id),
            protocol_ver: PROTOCOL_VERSION,
            control_ops: Some(vec!["route.bind".into(), "health.check".into()]),
            launch_nonce: Some(nonce.into()),
            module_capabilities: None,
            resume_token: None,
        })
        .unwrap();
        if bus_url.is_some() {
            hello["manifest"]["capabilities"]["provides"]
                .as_array_mut()
                .unwrap()
                .push(json!("caller-attestation/v1"));
            for role in hello["manifest"]["provides"].as_array_mut().unwrap() {
                if role["role"] == "management_surface" {
                    role["operations"] =
                        json!(flow_revoke_bus::OPERATIONS
                            .map(|name| json!({"name":name,"kind":"query"})));
                }
            }
        }
        let frame = Frame::build(
            FrameType::Hello,
            cerebellum::control_flags(),
            0,
            0,
            1,
            serde_json::to_vec(&hello).unwrap(),
        )
        .unwrap();
        write_frame(&mut stream, &frame).await.unwrap();
        let ack = next_frame(&mut stream).await;
        assert_eq!(
            ack.header.ty,
            FrameType::HelloAck,
            "{}",
            String::from_utf8_lossy(&ack.body)
        );
        let (mut reader, mut writer_half) = tokio::io::split(stream);
        let (writer, mut outgoing) = mpsc::channel::<Frame>(16);
        let (answered, answers) = mpsc::channel::<Frame>(16);
        tokio::spawn(async move {
            while let Some(frame) = outgoing.recv().await {
                if write_frame(&mut writer_half, &frame).await.is_err() {
                    break;
                }
            }
        });
        let replies = writer.clone();
        tokio::spawn(async move {
            while let Ok(Some(frame)) = read_frame(&mut reader).await {
                match (frame.header.ty, frame.header.channel) {
                    (FrameType::Request, 0) => {
                        let body: Value = serde_json::from_slice(&frame.body).unwrap();
                        let reply = if body["op"] == "health.check" {
                            json!({"op":"health.check", "status":"healthy"})
                        } else {
                            if bus_url.is_some() {
                                assert_eq!(
                                    body["principal"],
                                    serde_json::to_value(reserved("cerebellum")).unwrap()
                                );
                            }
                            json!({"op":"route.bind"})
                        };
                        let reply = Frame::build(
                            FrameType::Response,
                            cerebellum::control_flags(),
                            0,
                            0,
                            frame.header.corr,
                            serde_json::to_vec(&reply).unwrap(),
                        )
                        .unwrap();
                        let _ = replies.send(reply).await;
                    }
                    (FrameType::Response | FrameType::Error, 0) => {
                        let _ = answered.send(frame).await;
                    }
                    (FrameType::Request, channel) => {
                        let url = bus_url
                            .as_ref()
                            .expect("only the bus fixture serves requests");
                        let body = serde_json::from_slice(&frame.body).unwrap();
                        let reply = Frame::build(
                            FrameType::Response,
                            cerebellum::control_flags(),
                            channel,
                            frame.header.epoch,
                            frame.header.corr,
                            serde_json::to_vec(&flow_revoke_bus::answer(url, &body)).unwrap(),
                        )
                        .unwrap();
                        let _ = replies.send(reply).await;
                    }
                    _ => {}
                }
            }
        });
        Self { writer, answers }
    }

    async fn sync(&mut self, record: ScopeRecord) {
        let frame = Frame::build(
            FrameType::Request,
            cerebellum::control_flags(),
            0,
            0,
            100,
            serde_json::to_vec(&ModuleControlRequestFromModule::ScopeSync {
                generation: 1,
                scopes: vec![record],
            })
            .unwrap(),
        )
        .unwrap();
        self.writer.send(frame).await.unwrap();
        let answer = timeout(HANG_GUARD, self.answers.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            answer.header.ty,
            FrameType::Response,
            "{}",
            String::from_utf8_lossy(&answer.body)
        );
        let reply: ModuleControlResponseToModule = serde_json::from_slice(&answer.body).unwrap();
        let body = serde_json::to_value(reply).unwrap();
        assert_eq!(body["results"][0]["outcome"], "created", "{body}");
        eprintln!("scope.sync: {body}");
    }
}

fn reserved(module_id: &str) -> Principal {
    Principal::Reserved {
        module_id: module_id.into(),
    }
}

fn module_binary() -> PathBuf {
    let binary = std::env::var_os("CEREBELLUM_FLOW_E2E_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_ck-cerebellum")));
    let binary = cortexkit_test_support::ckdev_binary(binary);
    let binary = support::daemon_binary("ckdev-cerebellum", binary);
    eprintln!("flow e2e binary: {}", binary.display());
    binary
}

struct Fixture {
    directory: PathBuf,
    computer_tools: Vec<String>,
    daemon: tokio::task::JoinHandle<Result<(), subc_daemon::bootstrap::BootstrapError>>,
    connection: subc_transport::ConnectionInfo,
    nonce: String,
    scope: ScopeSelector,
    _owner: Owner,
    _carrier: Option<Owner>,
    _bus: Option<(Owner, flow_revoke_bus::EmptyRevokes)>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.daemon.abort();
    }
}

impl Fixture {
    async fn start(directory: PathBuf, carrier: &str, standing: bool) -> Self {
        let record = ScopeRecord::new("flow-live", 1, ScopeKind::Head)
            .with_carriers(vec![
                ScopeCarrier::new(reserved(carrier)).with_targets(Some(vec!["cerebellum".into()]))
            ])
            .with_attributes(
                ScopeAttributes::new()
                    .with_agent_id(Some(AGENT.into()))
                    .with_delegates(true)
                    .with_flow_id(Some("flow-live-1".into())),
            );
        Self::start_with_scope(directory, OWNER, carrier, standing, record, false).await
    }

    async fn start_with_scope(
        directory: PathBuf,
        scope_owner: &str,
        carrier: &str,
        standing: bool,
        record: ScopeRecord,
        narrow_flow_authority: bool,
    ) -> Self {
        let _ = tracing_subscriber::fmt().with_test_writer().try_init();
        let module_env = support::fenced_module_env(&directory);
        let data = fenced_subc_env_dir(&directory, "XDG_DATA_HOME");
        let config = fenced_subc_env_dir(&directory, "XDG_CONFIG_HOME");
        let run = data.join("cortexkit/run");
        // The standing grant reaches the launch check. Off keeps this fixture
        // independent of whether the machine running it has Chrome installed.
        fs::create_dir_all(config.join("cortexkit")).unwrap();
        fs::write(
            config.join("cortexkit/cerebellum.jsonc"),
            serde_json::to_vec(&json!({"browser": {
                "mode":"off",
                "launch_handshake_deadline_ms":1000, "termination_grace_period_ms":200,
                "browser_idle_timeout_ms":60000, "browser_exit_observation_deadline_ms":1000,
                "navigation_settle_deadline_ms":1000
            }}))
            .unwrap(),
        )
        .unwrap();
        let connection_path = directory.join("subc-connection.json");
        let daemon_path = directory.join("subc.jsonc");
        let mut modules = serde_json::Map::new();
        let bus = if standing {
            Some(flow_revoke_bus::EmptyRevokes::start().await)
        } else {
            None
        };
        for id in [scope_owner]
            .into_iter()
            .chain((carrier != scope_owner).then_some(carrier))
            .chain(bus.iter().map(|_| "ckbus"))
        {
            let mut helper_env = module_env.clone();
            helper_env.insert("NONCE_OUT".into(), directory.join(format!("{id}-nonce")));
            modules.insert(
                id.into(),
                json!({"program":support::nonce_holder(),
                "env":helper_env, "reserved":true}),
            );
        }
        let module_binary = module_binary();
        // Launch the module directly: a shell that immediately execs another image
        // races the daemon's verification of the configured executable.
        modules.insert(
            "cerebellum".into(),
            json!({"program":module_binary,
            "env":module_env, "reserved":true}),
        );
        fs::write(
            &daemon_path,
            serde_json::to_vec(&json!({"version":1,"modules":modules})).unwrap(),
        )
        .unwrap();
        fs::create_dir_all(data.join("cortexkit")).unwrap();
        let daemon_config = subc_daemon::bootstrap::BootstrapConfig::new(&connection_path, 0)
            .with_privacy_trampoline(support::privacy_trampoline())
            .with_daemon_config_path(&daemon_path)
            .unwrap()
            .with_capture_logs_dir(run.join("logs"))
            .with_terminal_journal_path(run.join("terminals.jsonl"))
            .with_live_children_record(run.join("live-children.json"))
            .with_machine_id_path(data.join("cortexkit/machine-id"))
            .with_scope_authority_owners(if narrow_flow_authority {
                vec![]
            } else {
                vec![scope_owner.into()]
            })
            .with_flow_scope_authority_owners(if narrow_flow_authority {
                vec![scope_owner.into()]
            } else {
                vec![]
            })
            .with_config_store_root(data.join("cortexkit/config-store"))
            .unwrap();
        // Seed consent before the supervised module can read its grant store.
        if standing {
            use cerebellum::browser_standing_grants::{
                FilesystemStandingGrantStorage, StandingBrowserGrants, StandingSubject,
                STANDING_GRANT_STORE_FILE,
            };
            let machine = cerebellum::computer_grants::this_machine_uuid()
                .expect("standing grants require the production machine identity source");
            let store = StandingBrowserGrants::open(
                Arc::new(FilesystemStandingGrantStorage::new(
                    data.join("cortexkit/cerebellum/journal")
                        .join(STANDING_GRANT_STORE_FILE),
                )),
                Some(machine),
            );
            store
                .record(
                    AGENT,
                    StandingSubject::Origin("https://page.example:8443".into()),
                    2,
                    vec![],
                    None,
                    "flow-live-consent",
                )
                .unwrap();
        }
        let daemon = tokio::spawn(subc_daemon::bootstrap::run_with_config(daemon_config));
        let connection = timeout(STARTUP, async {
            loop {
                if let Ok(c) = connection_file::read(&connection_path) {
                    break c;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let owner_nonce = read_nonce(&directory, scope_owner).await;
        let nonce = read_nonce(&directory, carrier).await;
        let bus = if let Some(bus) = bus {
            let nonce = read_nonce(&directory, "ckbus").await;
            let owner = Owner::register(&connection, &nonce, "ckbus", Some(bus.url.clone())).await;
            Some((owner, bus))
        } else {
            None
        };
        let mut owner = Owner::register(&connection, &owner_nonce, scope_owner, None).await;
        let registered_carrier = if scope_owner == carrier {
            None
        } else {
            Some(Owner::register(&connection, &nonce, carrier, None).await)
        };
        let scope = ScopeSelector::new(
            reserved(scope_owner),
            record.scope_ref.clone(),
            Some(record.scope_epoch),
        );
        owner.sync(record).await;
        let computer_tools = timeout(
            STARTUP,
            wait_for_route_readiness(async |request| {
                let mut probe = connect(&connection).await;
                client_request(&mut probe, 3, request).await
            }),
        )
        .await
        .expect("supervised cerebellum registered and applied settings within the startup bound")
        .expect("supervised cerebellum is ready for route binds");
        eprintln!("daemon catalog computer tools: {computer_tools:?}");
        if let Some((_, bus)) = &bus {
            bus.wait_for_drain(STARTUP).await;
            // A reader that skipped the initial count of pending removals could
            // still pull events and let the standing grant through. Check both.
            let mut probe = connect(&connection).await;
            let request = ClientControlRequest::SupervisorHealthProbe {
                module_id: "cerebellum".into(),
            };
            let reply = control_response(client_request(&mut probe, 4, request).await).unwrap();
            let ClientControlResponse::SupervisorHealthProbe {
                module_id,
                metrics: Some(metrics),
                ..
            } = reply
            else {
                panic!("expected module health with first-drain metrics");
            };
            assert_eq!(module_id, "cerebellum");
            assert_eq!(metrics["grantRevokesFirstDrainCompleted"], 1);
        }
        Self {
            directory,
            computer_tools,
            daemon,
            connection,
            nonce,
            scope,
            _owner: owner,
            _carrier: registered_carrier,
            _bus: bus,
        }
    }

    async fn open(&self, carrier: &str, scoped: bool) -> (TcpStream, Frame) {
        self.open_with_identity(
            carrier,
            scoped,
            BindIdentity::new("flow-live", "flow-live-conversation"),
            Some(vec!["elicitation".into()]),
        )
        .await
    }

    async fn open_with_identity(
        &self,
        carrier: &str,
        scoped: bool,
        identity: BindIdentity,
        consumer_capabilities: Option<Vec<String>>,
    ) -> (TcpStream, Frame) {
        let mut client = connect(&self.connection).await;
        let reply = client_request(
            &mut client,
            7,
            ClientControlRequest::RouteOpen {
                busy_refusals: None,
                role_versions: None,
                target: RouteTarget::ToolProvider {
                    module_id: "cerebellum".into(),
                },
                identity,
                consumer_identity: Some(ConsumerIdentity {
                    module_id: carrier.into(),
                    launch_nonce: self.nonce.clone(),
                }),
                consumer_capabilities,
                admission_facts: None,
                scope: scoped.then(|| self.scope.clone()),
            },
        )
        .await;
        eprintln!(
            "route.open ({carrier}, scoped={scoped}): {}",
            String::from_utf8_lossy(&reply.body)
        );
        (client, reply)
    }

    fn journal(&self) -> PathBuf {
        fenced_subc_env_dir(&self.directory, "XDG_DATA_HOME")
            .join("cortexkit/cerebellum/calls/call_records.jsonl")
    }

    fn launch_journal(&self) -> Option<Vec<u8>> {
        let path = fenced_subc_env_dir(&self.directory, "XDG_DATA_HOME")
            .join("cortexkit/cerebellum/journal")
            .join(cerebellum::browser_launch::LAUNCH_JOURNAL_FILE_NAME);
        match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("cannot check fixture launch journal {path:?}: {error}"),
        }
    }
}

async fn read_nonce(directory: &Path, id: &str) -> String {
    timeout(STARTUP, async {
        loop {
            if let Ok(n) = fs::read_to_string(directory.join(format!("{id}-nonce"))) {
                if !n.is_empty() {
                    break n;
                }
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

async fn route(fixture: &Fixture, carrier: &str) -> (TcpStream, u16, u32) {
    let (client, reply) = fixture.open(carrier, true).await;
    assert_eq!(
        reply.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    match serde_json::from_slice::<ClientControlResponse>(&reply.body).unwrap() {
        ClientControlResponse::RouteOpen {
            route_channel,
            route_epoch,
            ..
        } => (client, route_channel, route_epoch),
        other => panic!("unexpected {other:?}"),
    }
}

async fn call(client: &mut TcpStream, channel: u16, epoch: u32, name: &str, args: Value) -> Value {
    let frame = Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        channel,
        epoch,
        101,
        serde_json::to_vec(
            &json!({"name":name, "arguments":args, "call_key":format!("flow-live-{name}")}),
        )
        .unwrap(),
    )
    .unwrap();
    write_frame(client, &frame).await.unwrap();
    let reply = next_frame(client).await;
    assert!(
        !String::from_utf8_lossy(&reply.body).contains("screen_locked"),
        "the screen must be unlocked for the computer never-ask assertion: {}",
        String::from_utf8_lossy(&reply.body)
    );
    assert_eq!(
        reply.header.ty,
        FrameType::Response,
        "unexpected elicitation or error: {}",
        String::from_utf8_lossy(&reply.body)
    );
    assert_eq!((reply.header.channel, reply.header.corr), (channel, 101));
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    eprintln!("{name}: {body}");
    assert!(
        timeout(Duration::from_millis(200), read_frame(client))
            .await
            .is_err(),
        "no unsolicited frame after reply"
    );
    body
}

fn navigation() -> Value {
    // A non-default port keeps this origin outside the public-web baseline, so
    // reaching it needs a granted site and the flow's missing grant decides.
    json!({"action":"navigate", "url":"https://page.example:8443/page", "intent":"read the page", "severity":{"tier":2,"credential":false,"financial":false}})
}

#[tokio::test]
async fn basal_flow_admission_binds() {
    let Some(home) = managed_settings::fenced_home("basal_flow_admission_binds", HANG_GUARD).await
    else {
        return;
    };
    let fixture = Fixture::start(home, "basal", false).await;
    let _ = route(&fixture, "basal").await;
}

#[tokio::test]
async fn basal_owned_flow_binds_under_narrow_flow_authority() {
    let Some(home) = managed_settings::fenced_home(
        "basal_owned_flow_binds_under_narrow_flow_authority",
        HANG_GUARD,
    )
    .await
    else {
        return;
    };
    let fixture = Fixture::start_with_scope(
        home,
        "basal",
        "basal",
        false,
        basal_flow_scope::installed_record(false),
        true,
    )
    .await;
    let _ = route(&fixture, "basal").await;
}

#[tokio::test]
async fn browser_flow_missing_grant_never_asks_or_launches() {
    let Some(home) = managed_settings::fenced_home(
        "browser_flow_missing_grant_never_asks_or_launches",
        HANG_GUARD,
    )
    .await
    else {
        return;
    };
    let fixture = Fixture::start(home, "basal", false).await;
    let (mut client, channel, epoch) = route(&fixture, "basal").await;
    let before = fixture.launch_journal();
    let body = call(&mut client, channel, epoch, "browser_use", navigation()).await;
    assert_eq!(body["outcome"], "consent_unavailable", "{body}");
    assert_eq!(body["detail"]["reason"], "unattended_flow", "{body}");
    let records =
        fs::read_to_string(fixture.journal()).expect("call journal confined to fixture data home");
    let record: Value = serde_json::from_str(records.lines().last().unwrap()).unwrap();
    assert_eq!(record["state"], "refused", "{record}");
    assert_eq!(
        fixture.launch_journal(),
        before,
        "unexpected launch attempt"
    );
}

#[tokio::test]
async fn fenced_home_runs_an_explicitly_selected_ignored_test() {
    assert!(
        managed_settings::fenced_home("fenced_home_ignored_fixture", HANG_GUARD)
            .await
            .is_none()
    );
}

#[tokio::test]
#[ignore = "helper: child of fenced_home_runs_an_explicitly_selected_ignored_test"]
async fn fenced_home_ignored_fixture() {
    let home = managed_settings::fenced_home("fenced_home_ignored_fixture", HANG_GUARD)
        .await
        .expect("the parent supplied a fenced home");
    assert!(home.is_dir());
}

#[tokio::test]
#[ignore = "manual: requires a release-attested computer build; on macOS, app resolution can ask ScreenCaptureKit for windows and requires an approved desktop"]
async fn computer_flow_missing_grant_never_asks() {
    #[cfg(target_os = "macos")]
    // A preflight in this process cannot prove that the supervised module has
    // Screen Recording: the daemon launches it as a separate privacy identity.
    assert_eq!(
        std::env::var_os("CEREBELLUM_DESK_TESTS").as_deref(),
        Some(std::ffi::OsStr::new("1")),
        "run only on an approved desktop with CEREBELLUM_DESK_TESTS=1"
    );

    let Some(home) =
        managed_settings::fenced_home("computer_flow_missing_grant_never_asks", HANG_GUARD).await
    else {
        return;
    };
    let fixture = Fixture::start(home, "basal", false).await;
    assert!(
        fixture
            .computer_tools
            .iter()
            .any(|name| name == "computer.wait"),
        "computer.wait must be advertised; set CEREBELLUM_FLOW_E2E_BINARY to a release-attested build: {:?}",
        fixture.computer_tools
    );
    let (mut client, channel, epoch) = route(&fixture, "basal").await;
    let body = call(
        &mut client,
        channel,
        epoch,
        "computer_use",
        json!({"action":"wait", "app":"com.apple.finder", "predicate":{"kind":"element_present", "element":{"Identifier":"ready"}}, "timeout_ms":250}),
    )
    .await;
    assert_eq!(body["outcome"], "consent_unavailable", "{body}");
    assert!(
        fixture.journal().is_file(),
        "journal confined to fixture data home"
    );
}

#[tokio::test]
async fn standing_owner_grant_gets_past_consent_without_asking() {
    if !machine_identity::present() {
        return;
    }
    let Some(home) = managed_settings::fenced_home(
        "standing_owner_grant_gets_past_consent_without_asking",
        HANG_GUARD,
    )
    .await
    else {
        return;
    };
    let fixture = Fixture::start(home, "basal", true).await;
    let (mut client, channel, epoch) = route(&fixture, "basal").await;
    let before = fixture.launch_journal();
    let body = call(&mut client, channel, epoch, "browser_use", navigation()).await;
    assert_ne!(body["outcome"], "consent_unavailable", "{body}");
    // The same navigation without a grant stops at unattended_flow. Here it
    // must reach the Off check, without asking anyone or starting Chrome.
    assert_eq!(
        body,
        json!({
            "outcome": "executable_missing",
            "reason": "Fonso browser is off. To turn it on, set Fonso browser to Automatic in Settings, then restart Browser and Computer Use with `ck module restart cerebellum`."
        }),
        "standing grant must get the flow's call past consent to the launch check"
    );
    assert_eq!(
        fixture.launch_journal(),
        before,
        "unexpected launch attempt"
    );
    assert!(
        body.get("ask_id").is_none() && body.pointer("/detail/grant_request").is_none(),
        "no consent card may be raised for the standing-grant flow call: {body}"
    );
    assert!(
        fixture.journal().is_file(),
        "journal confined to fixture data home"
    );
}

#[tokio::test]
async fn wrong_carrier_broca_is_refused_by_cerebellum() {
    let Some(home) =
        managed_settings::fenced_home("wrong_carrier_broca_is_refused_by_cerebellum", HANG_GUARD)
            .await
    else {
        return;
    };
    let fixture = Fixture::start(home, "broca", false).await;
    let (_, reply) = fixture.open("broca", true).await;
    assert_eq!(reply.header.ty, FrameType::Error);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["code"], "principal_denied", "{body}");
}

#[tokio::test]
async fn installer_discovers_ability_use_but_cannot_run_it_on_the_same_route() {
    use cortexkit_role_tool_provider::{
        catalog::CatalogAnswer, describe::RoleDescribe, ops, PROVIDES,
    };
    let Some(home) = managed_settings::fenced_home(
        "installer_discovers_ability_use_but_cannot_run_it_on_the_same_route",
        HANG_GUARD,
    )
    .await
    else {
        return;
    };
    let fixture = Fixture::start(home, "basal", false).await;
    let (mut client, opened) = fixture
        .open_with_identity(
            "basal",
            false,
            BindIdentity::new("basal", "basal:flows"),
            None,
        )
        .await;
    let ClientControlResponse::RouteOpen {
        route_channel,
        route_epoch,
        ..
    } = control_response(opened).expect("the plain installer bind")
    else {
        panic!("expected a route")
    };
    let before = fixture.launch_journal();
    // The installer's real envelopes, with deterministic correlation keys.
    // Reuse the catalog key on the last request to rule out keyed replay.
    for (corr, body) in [
        (
            11,
            r#"{"arguments":{},"call_key":"basal-catalog-read-0-0","name":"role.describe"}"#,
        ),
        (
            12,
            r#"{"arguments":{"params":{}},"call_key":"basal-catalog-read-0-1","name":"tool.catalog"}"#,
        ),
        (
            13,
            r#"{"arguments":{"ability":"@cortexkit/ability-install-check","action":"page.title","input":{}},"call_key":"basal-catalog-read-0-1","name":"ability_use"}"#,
        ),
    ] {
        let frame = Frame::build(
            FrameType::Request,
            cerebellum::control_flags(),
            route_channel,
            route_epoch,
            corr,
            body.as_bytes().to_vec(),
        )
        .unwrap();
        write_frame(&mut client, &frame).await.unwrap();
        let reply = next_frame(&mut client).await;
        assert_eq!(
            (reply.header.channel, reply.header.epoch, reply.header.corr),
            (route_channel, route_epoch, corr)
        );
        match corr {
            11 => {
                assert_eq!(reply.header.ty, FrameType::Response);
                let role: RoleDescribe = serde_json::from_slice(&reply.body).unwrap();
                assert!(role.major(PROVIDES).unwrap().serves(ops::TOOL_CATALOG));
            }
            12 => {
                assert_eq!(reply.header.ty, FrameType::Response);
                let catalog: CatalogAnswer = serde_json::from_slice(&reply.body).unwrap();
                let ability = catalog
                    .tools
                    .iter()
                    .find(|t| t.name == "ability_use")
                    .unwrap();
                assert!(ability
                    .modes
                    .as_ref()
                    .unwrap()
                    .contains(&subc_protocol::call_mode::CallMode::Flow));
            }
            _ => {
                assert_eq!(reply.header.ty, FrameType::Error);
                let error: subc_protocol::ErrorBody = serde_json::from_slice(&reply.body).unwrap();
                assert_eq!(error.code, "principal_denied");
            }
        }
    }
    assert_eq!(fixture.launch_journal(), before);
}

#[tokio::test]
async fn plain_basal_route_is_principal_denied_at_bind() {
    let Some(home) =
        managed_settings::fenced_home("plain_basal_route_is_principal_denied_at_bind", HANG_GUARD)
            .await
    else {
        return;
    };
    let fixture = Fixture::start(home, "basal", false).await;
    let (_, reply) = fixture.open("basal", false).await;
    assert_eq!(reply.header.ty, FrameType::Error);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["code"], "principal_denied", "{body}");
}

mod startup_readiness {
    use super::*;

    const DEFAULT_THRESHOLD_SECS: u64 = DEFAULT_QUEUE_AGE_STALE_MS / 1_000;

    fn reply(ty: FrameType, body: Vec<u8>) -> Frame {
        Frame::build(ty, cerebellum::control_flags(), 0, 0, 3, body).unwrap()
    }

    fn ready_catalog() -> Frame {
        let mut entry =
            subc_control::CatalogEntry::new("cerebellum", vec![], vec![]).with_ready(true);
        entry.state = Some(CatalogState::Running);
        let body = ClientControlResponse::CatalogList {
            generation: 1,
            modules: vec![entry],
            subc_ops: vec![],
        };
        reply(FrameType::Response, serde_json::to_vec(&body).unwrap())
    }

    fn health(status: HealthStatus, detail: Option<&str>, threshold: u64) -> Frame {
        let body = ClientControlResponse::SupervisorHealthProbe {
            module_id: "cerebellum".into(),
            status,
            detail: detail.map(str::to_owned),
            metrics: Some(json!({"queueAgeThresholdSecs": threshold})),
            summary: None,
        };
        reply(FrameType::Response, serde_json::to_vec(&body).unwrap())
    }

    fn refusal(code: &str, message: &str) -> Frame {
        reply(
            FrameType::Error,
            serde_json::to_vec(&json!({"code": code, "message": message})).unwrap(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn catalog_ready_does_not_finish_startup_before_managed_settings_apply() {
        let mut probes = 0;
        wait_for_route_readiness(async |request| match request {
            ClientControlRequest::CatalogList { module_id } => {
                assert_eq!(module_id.as_deref(), Some("cerebellum"));
                ready_catalog()
            }
            ClientControlRequest::SupervisorHealthProbe { module_id } => {
                assert_eq!(module_id, "cerebellum");
                probes += 1;
                match probes {
                    1 => health(
                        HealthStatus::Degraded,
                        Some("settings_view_missing; check `ck config status`."),
                        DEFAULT_THRESHOLD_SECS,
                    ),
                    2 => health(HealthStatus::Ok, None, APPLIED_QUEUE_AGE_THRESHOLD_SECS),
                    _ => panic!("a probe after applied settings must not be needed"),
                }
            }
            other => panic!("startup readiness made an unexpected request: {other:?}"),
        })
        .await
        .unwrap();
        assert_eq!(probes, 2, "catalog readiness alone must not release binds");
    }

    #[tokio::test(start_paused = true)]
    async fn health_failures_do_not_get_retried_or_release_binds() {
        for (expected, frame) in [
            ("not_ready", refusal("not_ready", "module is initializing")),
            (
                "waiting for managed settings",
                refusal(
                    "not_ready",
                    "Cerebellum is waiting for managed settings; check `ck config status` before retrying.",
                ),
            ),
            (
                "principal_denied",
                refusal("principal_denied", "wrong principal"),
            ),
            (
                "settings_declaration_refused: value_invalid",
                health(
                    HealthStatus::Degraded,
                    Some("settings_declaration_refused: value_invalid; check `ck config status`."),
                    DEFAULT_THRESHOLD_SECS,
                ),
            ),
            (
                "settings_view_missing: config_gated",
                health(
                    HealthStatus::Degraded,
                    Some("settings_view_missing: config_gated; check `ck config status`."),
                    DEFAULT_THRESHOLD_SECS,
                ),
            ),
            (
                "invalid control response",
                reply(FrameType::Response, b"not JSON".to_vec()),
            ),
            ("expected a health probe response", ready_catalog()),
            (
                "unexpected health",
                health(HealthStatus::Ok, None, DEFAULT_THRESHOLD_SECS + 1),
            ),
        ] {
            let mut probe_reply = Some(frame);
            let error = wait_for_route_readiness(async |request| match request {
                ClientControlRequest::CatalogList { .. } => ready_catalog(),
                ClientControlRequest::SupervisorHealthProbe { .. } => probe_reply
                    .take()
                    .expect("a failed probe must not be retried"),
                other => panic!("startup readiness made an unexpected request: {other:?}"),
            })
            .await
            .expect_err("startup must not complete after a failed health probe");
            assert!(
                error.contains(expected),
                "expected {expected:?}, got {error:?}"
            );
        }
    }
}
