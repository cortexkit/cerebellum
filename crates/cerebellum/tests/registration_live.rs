//! Both registration paths of the supervised binary, against the real daemon.
//!
//! The daemon starts cerebellum either with a launch nonce (the module dials
//! the daemon and presents the nonce in HELLO) or with a private registration
//! channel it hands over at spawn (`registration_channel: true`). On the channel
//! path every outbound connection cerebellum opens must first present a self
//! claim, which it mints on its own module connection. The claim's answer
//! arrives on the same connection the daemon uses to send `route.bind` and
//! `health.check`, so these tests drive exactly that traffic: head routes opened
//! together under an attested scope, a health probe while their binds are in
//! flight, and a tool call whose display record announcement opens a bus route
//! of cerebellum's own. Each answer must arrive well inside the daemon's own budget; a module
//! that only answers near the budget is one burst of reconnecting agents away
//! from timing every bind out.
//!
//! Each test boots its own daemon with data, runtime and config homes fenced
//! into a scratch directory, so nothing touches the operator's daemon or homes.
#![cfg(unix)]

#[path = "it/support/hang_guard.rs"]
mod hang_guard;
#[path = "support/managed_settings.rs"]
mod managed_settings;
#[path = "registration_live/status_timing.rs"]
mod status_timing;
mod support;
use hang_guard::HANG_GUARD;

use cortexkit_test_support::{fenced_subc_env_dir, ScratchDir};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use std::{
    fs,
    path::{Path, PathBuf},
};
use subc_control::{
    CatalogState, ClientControlRequest, ClientControlResponse, ConsumerIdentity,
    RegistrationMethod, SupervisorModuleProvenance, SupervisorModuleProvenanceExt,
};
use subc_os::registration_channel::{
    registration_refusal, RegistrationChannelError, RegistrationRefusal, DAEMON_PID_ENV,
    REGISTRATION_FD_ENV,
};
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeRecord, ScopeSelector};
use subc_protocol::session::HealthStatus;
use subc_protocol::{BindIdentity, Frame, FrameType, Principal, RouteTarget, PROTOCOL_VERSION};
use subc_transport::{authenticate_client, connection_file, read_frame, write_frame};
use tokio::{
    net::TcpStream,
    sync::mpsc,
    time::{sleep, timeout},
};

const OWNER: &str = "prefrontal";
const DISPLAY: &str = "display-fake";
const SCOPE_REF: &str = "registration-live";
/// The agent the head scope attests, which is also its agent project id.
const AGENT: &str = "registration-live-agent";
/// How many head routes open at once, as agents reconnecting after a restart do.
const HEADS: usize = 4;
/// The daemon allows a module 12 s to acknowledge `route.bind` and 5 s to
/// answer `health.check`. A module serving binds from a free frame loop answers
/// in milliseconds; this bound leaves ample room for a loaded build machine
/// while staying far below the point where queued binds start timing out.
const ANSWER_BUDGET: Duration = Duration::from_secs(2);
/// How long the display module must stay untouched after the tool call's bus
/// route opens. Cerebellum once pushed each record to the display module within
/// three seconds of the reply; it now only announces the record on the bus.
const DISPLAY_QUIET: Duration = Duration::from_secs(3);

// Keep diagnostics independent of peer-supplied error text and reply bodies.
#[derive(Debug, PartialEq, Eq)]
enum ProbeError {
    MissingEndpoint,
    Connect,
    Authenticate,
    Write,
    Read,
    ReplyTimeout,
    Disconnected,
    UnexpectedReply,
    NotReady,
    ModuleTimeout,
    TargetUnavailable,
    OtherRefusal,
}

async fn connect(connection: &subc_transport::ConnectionInfo) -> TcpStream {
    try_connect(connection)
        .await
        .expect("connect to the daemon")
}

async fn try_connect(connection: &subc_transport::ConnectionInfo) -> Result<TcpStream, ProbeError> {
    let endpoint = connection
        .endpoints
        .first()
        .ok_or(ProbeError::MissingEndpoint)?;
    let mut stream = TcpStream::connect(format!("{}:{}", endpoint.host, endpoint.port))
        .await
        .map_err(|_| ProbeError::Connect)?;
    authenticate_client(&mut stream, connection, HANG_GUARD)
        .await
        .map_err(|_| ProbeError::Authenticate)?;
    Ok(stream)
}

async fn next_frame(stream: &mut TcpStream) -> Frame {
    timeout(HANG_GUARD, read_frame(stream))
        .await
        .expect("the daemon answers")
        .expect("readable frame")
        .expect("connection open")
}

async fn client_request(stream: &mut TcpStream, corr: u64, request: ClientControlRequest) -> Frame {
    try_client_request(stream, corr, request)
        .await
        .expect("daemon control reply")
}

async fn try_client_request(
    stream: &mut TcpStream,
    corr: u64,
    request: ClientControlRequest,
) -> Result<Frame, ProbeError> {
    let frame = Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        0,
        0,
        corr,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    timeout(HANG_GUARD, async {
        write_frame(stream, &frame)
            .await
            .map_err(|_| ProbeError::Write)?;
        loop {
            let reply = read_frame(stream)
                .await
                .map_err(|_| ProbeError::Read)?
                .ok_or(ProbeError::Disconnected)?;
            if reply.header.channel == 0 && reply.header.corr == corr {
                return Ok(reply);
            }
        }
    })
    .await
    .map_err(|_| ProbeError::ReplyTimeout)?
}

fn control_response(reply: Frame) -> Result<ClientControlResponse, ProbeError> {
    match reply.header.ty {
        FrameType::Response => {
            serde_json::from_slice(&reply.body).map_err(|_| ProbeError::UnexpectedReply)
        }
        FrameType::Error => {
            let error: subc_protocol::ErrorBody =
                serde_json::from_slice(&reply.body).map_err(|_| ProbeError::UnexpectedReply)?;
            Err(match error.code.as_str() {
                "not_ready" => ProbeError::NotReady,
                "module_timeout" => ProbeError::ModuleTimeout,
                "target_unavailable" => ProbeError::TargetUnavailable,
                _ => ProbeError::OtherRefusal,
            })
        }
        _ => Err(ProbeError::UnexpectedReply),
    }
}

/// Send one request on a route and wait for its answer.
async fn route_call(
    client: &mut TcpStream,
    channel: u16,
    epoch: u32,
    corr: u64,
    body: Value,
) -> (Frame, Instant) {
    let frame = Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap();
    write_frame(client, &frame)
        .await
        .expect("write route request");
    let written = Instant::now();
    loop {
        let reply = next_frame(client).await;
        if (reply.header.channel, reply.header.corr) == (channel, corr) {
            return (reply, written);
        }
    }
}

fn reserved(module_id: &str) -> Principal {
    Principal::Reserved {
        module_id: module_id.into(),
    }
}

/// A module registered by this test with a nonce the daemon handed a helper.
/// It acknowledges every bind and records each one it receives, and records
/// the body of every request that arrives on a route.
struct Registered {
    writer: mpsc::Sender<Frame>,
    answers: mpsc::Receiver<Frame>,
    binds: tokio::sync::Mutex<mpsc::UnboundedReceiver<Value>>,
    requests: tokio::sync::Mutex<mpsc::UnboundedReceiver<Value>>,
}

impl Registered {
    async fn register(
        connection: &subc_transport::ConnectionInfo,
        nonce: &str,
        module_id: &str,
        extra_capability: Option<&str>,
    ) -> Self {
        let mut stream = connect(connection).await;
        let mut manifest = serde_json::to_value(cerebellum::manifest::build(module_id)).unwrap();
        if let Some(capability) = extra_capability {
            manifest["capabilities"]["provides"]
                .as_array_mut()
                .expect("the manifest lists provided capabilities")
                .push(json!(capability));
        }
        if module_id == "ckbus" {
            // Only roles that list operations as objects take the fake credential
            // op; an internal service lists its operations as plain names.
            for role in manifest["provides"].as_array_mut().unwrap() {
                if let Some(operations) = role
                    .get_mut("operations")
                    .and_then(Value::as_array_mut)
                    .filter(|operations| operations.iter().all(Value::is_object))
                {
                    operations.push(json!({"name":"ckbus.credential","kind":"query"}));
                }
            }
        }
        let hello = json!({
            "manifest": manifest,
            "protocol_ver": PROTOCOL_VERSION,
            "control_ops": ["route.bind", "health.check"],
            "launch_nonce": nonce,
        });
        let frame = Frame::build(
            FrameType::Hello,
            cerebellum::control_flags(),
            0,
            0,
            1,
            serde_json::to_vec(&hello).unwrap(),
        )
        .unwrap();
        write_frame(&mut stream, &frame).await.expect("HELLO");
        let ack = next_frame(&mut stream).await;
        assert_eq!(
            ack.header.ty,
            FrameType::HelloAck,
            "{module_id}'s HELLO was refused: {}",
            String::from_utf8_lossy(&ack.body)
        );
        let (mut reader, mut writer_half) = tokio::io::split(stream);
        let (writer, mut outgoing) = mpsc::channel::<Frame>(16);
        let (answered, answers) = mpsc::channel::<Frame>(16);
        let (bound, binds) = mpsc::unbounded_channel();
        let (requested, requests) = mpsc::unbounded_channel();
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
                        let body: Value = serde_json::from_slice(&frame.body).unwrap_or_default();
                        let reply = if body["op"] == "health.check" {
                            json!({"op":"health.check", "status":"ok"})
                        } else {
                            let _ = bound.send(body);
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
                    (FrameType::Request, _) => {
                        let _ = requested
                            .send(serde_json::from_slice::<Value>(&frame.body).unwrap_or_default());
                        let reply = Frame::build(FrameType::Error, cerebellum::control_flags(),
                            frame.header.channel, frame.header.epoch, frame.header.corr,
                            serde_json::to_vec(&json!({"code":"test_bus_unavailable","message":"no NATS server in the registration fixture"})).unwrap()).unwrap();
                        let _ = replies.send(reply).await;
                    }
                    _ => {}
                }
            }
        });
        Self {
            writer,
            answers,
            binds: tokio::sync::Mutex::new(binds),
            requests: tokio::sync::Mutex::new(requests),
        }
    }

    /// Sync the one head scope the routes below open under.
    async fn sync_head_scope(&mut self) {
        let record = ScopeRecord::new(SCOPE_REF, 1, ScopeKind::Head)
            .with_attributes(ScopeAttributes::new().with_agent_id(Some(AGENT.into())));
        let frame = Frame::build(
            FrameType::Request,
            cerebellum::control_flags(),
            0,
            0,
            100,
            serde_json::to_vec(
                &subc_protocol::session::ModuleControlRequestFromModule::ScopeSync {
                    generation: 1,
                    scopes: vec![record],
                },
            )
            .unwrap(),
        )
        .unwrap();
        self.writer.send(frame).await.unwrap();
        let answer = timeout(HANG_GUARD, self.answers.recv())
            .await
            .expect("the sync is answered")
            .expect("owner connection open");
        assert_eq!(
            answer.header.ty,
            FrameType::Response,
            "scope.sync refused: {}",
            String::from_utf8_lossy(&answer.body)
        );
        let body: Value = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(body["results"][0]["outcome"], "created", "{body}");
    }
}

fn module_binary() -> PathBuf {
    let binary = cortexkit_test_support::ckdev_binary(env!("CARGO_BIN_EXE_ck-cerebellum"));
    support::daemon_binary("ckdev-cerebellum-registration", binary)
}

struct Fixture {
    _directory: ScratchDir,
    daemon: tokio::task::JoinHandle<Result<(), subc_daemon::bootstrap::BootstrapError>>,
    connection: subc_transport::ConnectionInfo,
    owner_nonce: String,
    _owner: Registered,
    display: Registered,
    ckbus: Registered,
}

struct Timed<T> {
    request_started: Option<Instant>,
    elapsed: Duration,
    result: Result<T, ProbeError>,
}

impl<T> Timed<T> {
    fn map_reply<U>(self, decode: impl FnOnce(T) -> Result<U, ProbeError>) -> Timed<U> {
        Timed {
            request_started: self.request_started,
            elapsed: self.elapsed,
            result: self.result.and_then(decode),
        }
    }
}

struct ProbeHealth {
    status: HealthStatus,
    detail: Option<String>,
    metrics: Option<Value>,
}

impl ProbeHealth {
    fn has_detail(&self, marker: &str) -> bool {
        self.detail
            .as_deref()
            .is_some_and(|detail| detail.contains(marker))
    }

    fn serving_report(&self) -> bool {
        // The normal dispatcher adds this metric; the startup loop does not.
        self.metrics
            .as_ref()
            .is_some_and(|metrics| metrics.get("privateContentStore").is_some())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.daemon.abort();
    }
}

async fn read_nonce(directory: &std::path::Path, id: &str) -> String {
    timeout(HANG_GUARD, async {
        loop {
            if let Ok(nonce) = fs::read_to_string(directory.join(format!("{id}-nonce"))) {
                if !nonce.is_empty() {
                    break nonce;
                }
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the daemon spawns {id}, which hands over its nonce"))
}

impl Fixture {
    async fn start(
        registration_channel: bool,
        homes: &Path,
        queue_age_stale_ms: Option<u64>,
    ) -> (Self, Instant) {
        let _ = tracing_subscriber::fmt().with_test_writer().try_init();
        let directory = ScratchDir::new("cerebellum-registration-live");
        let module_env = support::fenced_module_env(homes);
        let data = fenced_subc_env_dir(homes, "XDG_DATA_HOME");
        let config = fenced_subc_env_dir(homes, "XDG_CONFIG_HOME");
        let run = data.join("cortexkit/run");
        // A browser is configured so browser_use is advertised, but its
        // executable does not exist: nothing here may start a real browser.
        fs::create_dir_all(config.join("cortexkit")).unwrap();
        let mut module_settings = json!({"browser": {
                "executable_path": directory.join("no-browser"), "expected_identity":"test.browser",
                "launch_handshake_deadline_ms":1000, "termination_grace_period_ms":200,
                "browser_idle_timeout_ms":60000, "browser_exit_observation_deadline_ms":1000,
                "navigation_settle_deadline_ms":1000
        }});
        if let Some(queue_age_stale_ms) = queue_age_stale_ms {
            module_settings["health"] = json!({"queue_age_stale_ms": queue_age_stale_ms});
        }
        fs::write(
            config.join("cortexkit/cerebellum.jsonc"),
            serde_json::to_vec(&module_settings).unwrap(),
        )
        .unwrap();
        let connection_path = directory.join("subc-connection.json");
        let daemon_path = directory.join("subc.jsonc");
        let mut modules = serde_json::Map::new();
        for id in [OWNER, DISPLAY, "ckbus"] {
            let mut helper_env = module_env.clone();
            helper_env.insert("NONCE_OUT".into(), directory.join(format!("{id}-nonce")));
            modules.insert(
                id.into(),
                json!({"program":support::nonce_holder(), "env":helper_env, "reserved":true}),
            );
        }
        if registration_channel {
            let mut probe_env = module_env.clone();
            probe_env.insert("CEREBELLUM_CLAIM_PROBE".into(), connection_path.clone());
            probe_env.insert(
                "CEREBELLUM_CLAIM_PROBE_DONE".into(),
                directory.join("probe-done"),
            );
            modules.insert("claim-probe".into(), json!({
                "program": support::daemon_binary("ckdev-cerebellum-claim-probe", std::env::current_exe().unwrap()),
                "args":["--exact","claim_consumer_probe","--nocapture","--"],
                "env":probe_env,"reserved":true,"registration_channel":true
            }));
        }
        // This daemon hands every module it starts a registration channel. The
        // channel launch runs cerebellum directly, so it adopts that channel.
        // The nonce launch runs it under a launcher that withholds the channel,
        // as a daemon that offers none would, so it dials the daemon and
        // presents its launch nonce.
        let program = if registration_channel {
            module_binary()
        } else {
            support::nonce_launcher()
        };
        let cerebellum = if registration_channel {
            json!({"program":program, "env":module_env, "reserved":true,
                "registration_channel":true})
        } else {
            let mut launcher_env = module_env.clone();
            launcher_env.insert("NONCE_LAUNCH_PROGRAM".into(), module_binary());
            json!({"program":program, "env":launcher_env, "reserved":true})
        };
        modules.insert("cerebellum".into(), cerebellum);
        // Head routes carry the agent's project as admission facts, which the
        // daemon accepts only from the configured carrier.
        fs::write(
            &daemon_path,
            serde_json::to_vec(&json!({
                "version":1,
                "admission_facts_carrier_module_id":OWNER,
                "admission_facts_targets":["cerebellum"],
                "modules":modules,
            }))
            .unwrap(),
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
            .with_scope_authority_owners(vec![OWNER.into()])
            .with_config_store_root(data.join("cortexkit/config-store"))
            .unwrap();
        let daemon = tokio::spawn(subc_daemon::bootstrap::run_with_config(daemon_config));
        let connection = timeout(HANG_GUARD, async {
            loop {
                if let Ok(connection) = connection_file::read(&connection_path) {
                    break connection;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the daemon publishes its connection file");
        let owner_nonce = read_nonce(directory.path(), OWNER).await;
        let display_nonce = read_nonce(directory.path(), DISPLAY).await;
        let ckbus_nonce = read_nonce(directory.path(), "ckbus").await;
        let mut owner = Registered::register(&connection, &owner_nonce, OWNER, None).await;
        let display = Registered::register(
            &connection,
            &display_nonce,
            DISPLAY,
            Some(cortexkit_role_tool_display::TOOL_DISPLAY_CAPABILITY),
        )
        .await;
        let ckbus = Registered::register(
            &connection,
            &ckbus_nonce,
            "ckbus",
            Some("caller-attestation/v1"),
        )
        .await;
        if registration_channel {
            // Cerebellum's startup views reconcile may reach the fake ckbus
            // before the probe does. Its route must be claimed too; skip past it.
            let bind = timeout(HANG_GUARD, async {
                loop {
                    let bind = ckbus.binds.lock().await.recv().await.unwrap();
                    if bind["principal"] != serde_json::to_value(reserved("cerebellum")).unwrap() {
                        return bind;
                    }
                    assert_eq!(
                        bind["caller"]["claim"], "own",
                        "cerebellum's startup bus route must present a self claim: {bind}"
                    );
                }
            })
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "probe did not open its claimed route: {error}; {}",
                    fs::read_to_string(run.join("logs/claim-probe.stderr.log")).unwrap_or_default()
                )
            });
            assert_eq!(
                bind["principal"],
                serde_json::to_value(reserved("claim-probe")).unwrap()
            );
            assert_eq!(
                bind["caller"]["claim"], "own",
                "SDK probe must present a self claim: {bind}"
            );
            timeout(HANG_GUARD, async {
                while !directory.join("probe-done").exists() {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("probe passed its pre-install refusal and post-install connection checks");
        }
        owner.sync_head_scope().await;
        let fixture = Self {
            _directory: directory,
            daemon,
            connection,
            owner_nonce,
            _owner: owner,
            display,
            ckbus,
        };
        let running_observed = fixture
            .await_registration(registration_channel, &program)
            .await;
        (fixture, running_observed)
    }

    /// Wait for the live registration, then check the daemon's launch and registration records.
    async fn await_registration(&self, registration_channel: bool, program: &Path) -> Instant {
        let running_observed = timeout(HANG_GUARD, async {
            loop {
                let mut probe = connect(&self.connection).await;
                let catalog = client_request(
                    &mut probe,
                    3,
                    ClientControlRequest::CatalogList {
                        module_id: Some("cerebellum".into()),
                    },
                )
                .await;
                if let ClientControlResponse::CatalogList { modules, .. } =
                    serde_json::from_slice(&catalog.body).unwrap()
                {
                    if modules.iter().any(|entry| {
                        entry.module_id == "cerebellum"
                            && entry.state == Some(CatalogState::Running)
                    }) {
                        break Instant::now();
                    }
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("supervised cerebellum registers");
        let mut probe = connect(&self.connection).await;
        let provenance = client_request(
            &mut probe,
            4,
            ClientControlRequest::SupervisorProvenance {
                module_id: Some("cerebellum".into()),
            },
        )
        .await;
        let body: Value = serde_json::from_slice(&provenance.body).unwrap();
        let entry = body["modules"]
            .as_array()
            .and_then(|modules| {
                modules
                    .iter()
                    .find(|module| module["module_id"] == "cerebellum")
            })
            .unwrap_or_else(|| panic!("provenance lists cerebellum: {body}"));
        let expected = if registration_channel {
            RegistrationMethod::Channel
        } else {
            RegistrationMethod::Nonce
        };
        assert_eq!(
            SupervisorModuleProvenanceExt::read_from(entry)
                .unwrap()
                .registration,
            Some(expected),
            "the daemon registered cerebellum on the path this test configured: {entry}"
        );
        let observed: SupervisorModuleProvenance = serde_json::from_value(entry.clone()).unwrap();
        let spawned_from = observed
            .daemon_observed
            .spawned_from
            .expect("the daemon reports the executable it spawned");
        assert_eq!(
            fs::canonicalize(spawned_from).unwrap(),
            fs::canonicalize(program).unwrap(),
            "the daemon spawned the configured executable: {entry}"
        );
        running_observed
    }

    async fn measure_request(
        &self,
        corr: u64,
        request: ClientControlRequest,
    ) -> Timed<(TcpStream, ClientControlResponse)> {
        let connecting = Instant::now();
        let mut client = match try_connect(&self.connection).await {
            Ok(client) => client,
            Err(error) => {
                return Timed {
                    request_started: None,
                    elapsed: connecting.elapsed(),
                    result: Err(error),
                }
            }
        };
        let started = Instant::now();
        let reply = try_client_request(&mut client, corr, request).await;
        Timed {
            request_started: Some(started),
            elapsed: started.elapsed(),
            result: reply
                .and_then(control_response)
                .map(|response| (client, response)),
        }
    }

    /// Open a head route to cerebellum as the scope's owner, the way an agent's
    /// session does, and return how long the daemon took to answer.
    async fn open_head(&self, session: usize) -> Timed<(TcpStream, u16, u32)> {
        self.measure_request(
            7,
            ClientControlRequest::RouteOpen {
                busy_refusals: None,
                role_versions: None,
                target: RouteTarget::ToolProvider {
                    module_id: "cerebellum".into(),
                },
                identity: BindIdentity::new("registration-live", format!("session-{session}")),
                consumer_identity: Some(ConsumerIdentity {
                    module_id: OWNER.into(),
                    launch_nonce: self.owner_nonce.clone(),
                }),
                consumer_capabilities: Some(vec!["elicitation".into()]),
                admission_facts: Some(json!({
                    "agentProjectId": AGENT,
                    "sessionKind": "primary",
                })),
                scope: Some(ScopeSelector::new(reserved(OWNER), SCOPE_REF, Some(1))),
            },
        )
        .await
        .map_reply(|(client, reply)| match reply {
            ClientControlResponse::RouteOpen {
                route_channel,
                route_epoch,
                ..
            } => Ok((client, route_channel, route_epoch)),
            _ => Err(ProbeError::UnexpectedReply),
        })
    }

    /// Ask the daemon to send cerebellum `health.check` now.
    async fn health(&self) -> Timed<ProbeHealth> {
        self.measure_request(
            9,
            ClientControlRequest::SupervisorHealthProbe {
                module_id: "cerebellum".into(),
            },
        )
        .await
        .map_reply(|(_, reply)| match reply {
            ClientControlResponse::SupervisorHealthProbe {
                status,
                detail,
                metrics,
                ..
            } => Ok(ProbeHealth {
                status,
                detail,
                metrics,
            }),
            _ => Err(ProbeError::UnexpectedReply),
        })
    }
}

/// Binds, health and an outbound route, all answered promptly.
async fn serves_binds_health_and_outbound_routes(test: &str, registration_channel: bool) {
    let Some(homes) = managed_settings::fenced_home(test, HANG_GUARD).await else {
        return;
    };
    let (fixture, running_observed) = Fixture::start(registration_channel, &homes, None).await;
    let fixture = std::sync::Arc::new(fixture);
    let path = if registration_channel {
        "channel"
    } else {
        "nonce"
    };

    // Head routes open together while the daemon probes health.
    let mut opens = tokio::task::JoinSet::new();
    for session in 0..HEADS {
        let fixture = std::sync::Arc::clone(&fixture);
        opens.spawn(async move { (session, fixture.open_head(session).await) });
    }
    let probe = {
        let fixture = std::sync::Arc::clone(&fixture);
        tokio::spawn(async move {
            // Give the binds time to reach the module before probing its health.
            sleep(Duration::from_millis(100)).await;
            fixture.health().await
        })
    };
    let mut burst = Vec::new();
    while let Some(opened) = opens.join_next().await {
        burst.push(opened);
    }
    let probe = probe.await;

    // Catalog Running is registration, not readiness. Use its observation as
    // the local origin for request times, not as the daemon's registration time.
    let since_running = |started: Option<Instant>| started.map(|at| at - running_observed);
    let first_open = burst
        .iter()
        .filter_map(|opened| opened.as_ref().ok()?.1.request_started)
        .min();
    eprintln!(
        "{path} launch: running_observed_to_first_open={:?}",
        since_running(first_open)
    );
    for opened in &burst {
        match opened {
            Ok((session, opened)) => eprintln!(
                "{path} launch: route.open session={session} request_after_running={:?} elapsed={:?} result={:?}",
                since_running(opened.request_started), opened.elapsed, opened.result.as_ref().map(|_| ())
            ),
            Err(_) => eprintln!("{path} launch: route.open task_failed"),
        }
    }
    match &probe {
        Ok(probe) => {
            let started = since_running(probe.request_started);
            let elapsed = probe.elapsed;
            match &probe.result {
                Ok(health) => eprintln!(
                    "{path} launch: first health.check request_after_running={started:?} elapsed={elapsed:?} status={:?} serving_report={} settings_view_missing={} settings_declaration_refused={} startup_in_progress={}",
                    health.status, health.serving_report(), health.has_detail("settings_view_missing"),
                    health.has_detail("settings_declaration_refused"), health.has_detail("startup_in_progress")
                ),
                Err(error) => eprintln!(
                    "{path} launch: first health.check request_after_running={started:?} elapsed={elapsed:?} error={error:?}"
                ),
            }
        }
        Err(_) => eprintln!("{path} launch: first health.check task_failed"),
    }

    // Assert only after emitting evidence for the entire cold burst and probe.
    let mut routes = Vec::new();
    for opened in burst {
        let (
            _,
            Timed {
                elapsed, result, ..
            },
        ) = opened.expect("head route.open task");
        let route = result.unwrap_or_else(|error| {
            panic!("a head route.open failed after {elapsed:?}: {error:?}")
        });
        assert!(
            elapsed < ANSWER_BUDGET,
            "cerebellum acknowledged a head route.bind only after {elapsed:?}"
        );
        routes.push(route);
    }
    let Timed {
        elapsed, result, ..
    } = probe.expect("first health.check task");
    result.expect("first health.check returns a health response");
    assert!(
        elapsed < ANSWER_BUDGET,
        "health.check answered only after {elapsed:?}"
    );

    // Health once more after the binds, as the daemon's periodic probe does.
    let Timed {
        elapsed, result, ..
    } = fixture.health().await;
    result.expect("health.check after the binds returns a health response");
    assert!(
        elapsed < ANSWER_BUDGET,
        "health.check answered only after {elapsed:?}"
    );

    // A tool call on one head route. After its reply, cerebellum stores the
    // call's display record and announces it on the bus, which opens a route
    // of its own to ckbus. The daemon must stamp that outbound route as
    // cerebellum: with a self claim on the channel path, with its launch nonce
    // on the nonce path. The display module fetches records itself, so
    // cerebellum never opens a route to it or sends it display.write.
    let (client, channel, epoch) = routes.first_mut().expect("a head route");
    let (reply, timing) = browser_status(client, *channel, *epoch).await;
    let elapsed = timing.status;
    if reply.header.ty != FrameType::Response || elapsed >= ANSWER_BUDGET {
        timing.report_failure(&homes, path).await;
    }
    assert_eq!(
        reply.header.ty,
        FrameType::Response,
        "browser_use status: {}",
        String::from_utf8_lossy(&reply.body)
    );
    assert!(
        elapsed < ANSWER_BUDGET,
        "browser_use status answered only after {elapsed:?}"
    );
    let bus_bind = timeout(HANG_GUARD, fixture.ckbus.binds.lock().await.recv())
        .await
        .expect("publisher opens the SDK credential route")
        .expect("fake ckbus remains registered");
    assert_eq!(
        bus_bind["principal"],
        serde_json::to_value(reserved("cerebellum")).unwrap(),
        "the daemon stamped cerebellum's own outbound route as cerebellum: {bus_bind}"
    );
    if registration_channel {
        assert_eq!(
            bus_bind["caller"]["claim"], "own",
            "production bus consumer must present a self claim: {bus_bind}"
        );
    }
    sleep(DISPLAY_QUIET).await;
    let mut requests = fixture.display.requests.lock().await;
    while let Ok(request) = requests.try_recv() {
        assert_ne!(
            request["name"], "display.write",
            "cerebellum sent display.write to the display module: {request}"
        );
    }
    assert!(
        fixture.display.binds.lock().await.try_recv().is_err(),
        "cerebellum opened a route to the display module"
    );
    // Sample after the existing quiet period so the post-flush display write can finish.
    timing.report(&homes, path);
}

async fn browser_status(
    client: &mut TcpStream,
    channel: u16,
    epoch: u32,
) -> (Frame, status_timing::RoundTrip) {
    let catalog_start = Instant::now();
    let (catalog, _) = route_call(
        client,
        channel,
        epoch,
        100,
        json!({"name":"tool.catalog", "arguments":{}}),
    )
    .await;
    let catalog_elapsed = catalog_start.elapsed();
    let catalog: cortexkit_role_tool_provider::catalog::CatalogAnswer =
        serde_json::from_slice(&catalog.body).expect("tool.catalog answers a catalog");
    let browser = catalog
        .tools
        .iter()
        .find(|tool| tool.name == "browser_use")
        .expect("browser_use is advertised");
    let pin = cortexkit_role_tool_provider::call::SchemaPin::new(
        &browser.name,
        &browser.schema_digest,
        browser.semantics,
    )
    .encode()
    .unwrap();
    let started_ms = cerebellum::wall_clock_ms_for_test();
    let started = Instant::now();
    let (reply, written) = route_call(
        client,
        channel,
        epoch,
        101,
        json!({
            "name": "browser_use",
            "arguments": {"action": "status"},
            "call_key": status_timing::CALL_KEY,
            "schema_pin": pin,
        }),
    )
    .await;
    let status = started.elapsed();
    let replied_ms = cerebellum::wall_clock_ms_for_test();
    (
        reply,
        status_timing::RoundTrip {
            catalog: catalog_elapsed,
            status,
            through_write: written.duration_since(started),
            started_ms,
            replied_ms,
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn channel_launch_answers_binds_health_and_opens_claimed_routes() {
    serves_binds_health_and_outbound_routes(
        "channel_launch_answers_binds_health_and_opens_claimed_routes",
        true,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nonce_launch_answers_binds_health_and_opens_attested_routes() {
    serves_binds_health_and_outbound_routes(
        "nonce_launch_answers_binds_health_and_opens_attested_routes",
        false,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn managed_settings_view_applies_before_serving_tools() {
    check_managed_settings(
        "managed_settings_view_applies_before_serving_tools",
        4_321,
        None,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn managed_settings_capture_refusal_does_not_apply_legacy_settings() {
    // The parser ignores this former threshold setting, but the managed schema
    // still declares it with its old cap of a day.
    check_managed_settings(
        "managed_settings_capture_refusal_does_not_apply_legacy_settings",
        86_400_001,
        Some("settings_declaration_refused: value_invalid"),
    )
    .await;
}

async fn check_managed_settings(test: &str, queue_age_stale_ms: u64, refusal: Option<&str>) {
    let Some(homes) = managed_settings::fenced_home(test, HANG_GUARD).await else {
        return;
    };

    let (fixture, _) = Fixture::start(false, &homes, Some(queue_age_stale_ms)).await;
    let route = fixture.open_head(0).await.result;
    let health = fixture.health().await.result.expect("a health response");
    assert_eq!(
        health.status,
        if refusal.is_some() {
            HealthStatus::Degraded
        } else {
            HealthStatus::Ok
        },
    );
    if let Some(refusal) = refusal {
        assert!(
            health.has_detail(refusal) && health.has_detail("ck config status"),
            "health names the settings refusal and points to config status"
        );
    }
    // Health reports the module's effective threshold, not the file's value.
    let threshold = &health.metrics.as_ref().expect("health metrics")["queueAgeThresholdSecs"];
    if refusal.is_some() {
        assert_ne!(
            threshold,
            &(queue_age_stale_ms / 1_000),
            "a refused declaration must not apply the legacy threshold"
        );
        let refusal = route.expect_err("no route may bind without accepted settings");
        assert_eq!(refusal, ProbeError::NotReady);
        return;
    } else {
        // The former threshold setting loads but is ignored: the threshold is fixed.
        assert_eq!(
            threshold,
            &(cerebellum_core::config::DEFAULT_QUEUE_AGE_STALE_MS / 1_000)
        );
    }
    let (mut client, channel, epoch) = route.expect("startup must reach tool serving");
    let (reply, _) = browser_status(&mut client, channel, epoch).await;
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply.header.ty, FrameType::Response, "{body}");
    assert_eq!(body["outcome"], "no_session", "{body}");
}

const UNREGISTERED_PROBE: &str = "CEREBELLUM_UNREGISTERED_PROBE";
const UNREGISTERED_PROBE_DONE: &str = "CEREBELLUM_UNREGISTERED_PROBE_DONE";

async fn check_unregistered_decisions(directory: &Path) {
    // The daemon already staged this test executable under /tmp. Each child
    // starts with its own SDK decision cache, without editing our environment.
    let exe = std::env::current_exe().unwrap();
    for mode in ["missing", "refused"] {
        let witness = directory.join(format!("unregistered-{mode}-{}-done", std::process::id()));
        assert!(!witness.exists(), "{mode} probe witness must be fresh");
        let mut command = tokio::process::Command::new(&exe);
        command
            .args(["--exact", "claim_consumer_probe"])
            .env(UNREGISTERED_PROBE, mode)
            .env(UNREGISTERED_PROBE_DONE, &witness)
            .env_remove("CEREBELLUM_CLAIM_PROBE")
            .env_remove("CEREBELLUM_CLAIM_PROBE_DONE")
            .env_remove(REGISTRATION_FD_ENV)
            .env_remove(DAEMON_PID_ENV)
            .kill_on_drop(true);
        if mode == "refused" {
            command
                .env(REGISTRATION_FD_ENV, "not-a-descriptor")
                .env(DAEMON_PID_ENV, std::process::id().to_string());
        }
        let output = timeout(HANG_GUARD, command.output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode} registration probe failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let completed = fs::read_to_string(&witness)
            .unwrap_or_else(|error| panic!("{mode} probe did not report completion: {error}"));
        assert_eq!(
            completed, mode,
            "registration probe completed the wrong mode"
        );
    }
}

/// This exact test is also the daemon-launched, process-isolated SDK probe.
#[test]
fn claim_consumer_probe() {
    use subc_client_rs::registration::{self, RegistrationError};

    if let Ok(mode) = std::env::var(UNREGISTERED_PROBE) {
        assert!(!subc_os::supervised());
        assert_eq!(
            registration_refusal(),
            match mode.as_str() {
                "missing" => None,
                "refused" => Some(RegistrationRefusal::Malformed),
                _ => panic!("unknown probe mode"),
            }
        );
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                assert!(registration::adopt_channel().unwrap().is_none());
            });
        let witness =
            std::env::var_os(UNREGISTERED_PROBE_DONE).expect("parent supplies witness path");
        fs::write(witness, mode).unwrap();
        return;
    }
    let Some(connection_path) = std::env::var_os("CEREBELLUM_CLAIM_PROBE") else {
        return;
    };
    let done = PathBuf::from(
        std::env::var_os("CEREBELLUM_CLAIM_PROBE_DONE").expect("parent supplies completion path"),
    );
    let failure = done.with_extension("failed");
    std::panic::set_hook(Box::new(move |info| {
        let _ = fs::write(&failure, info.to_string());
    }));
    assert!(
        subc_os::supervised(),
        "the handoff is valid before Tokio starts"
    );
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        use std::sync::Arc;
        use subc_client_rs::registration::{ClaimError, ClaimMinter};
        use subc_protocol::claim::{ClaimMintReply, ClaimMintRequest};
        struct Minter(tokio::sync::Mutex<Box<dyn subc_client_rs::ModuleStream>>);
        #[subc_client_rs::async_trait]
        impl ClaimMinter for Minter {
            async fn mint(&self, request: ClaimMintRequest) -> Result<ClaimMintReply, ClaimError> {
                let mut stream = self.0.lock().await;
                let frame = Frame::build(FrameType::Request, cerebellum::control_flags(), 0, 0, 900,
                    serde_json::to_vec(&request).unwrap()).unwrap();
                write_frame(&mut *stream, &frame).await.map_err(|_| ClaimError::Unavailable)?;
                let reply = read_frame(&mut *stream).await.map_err(|_| ClaimError::Unavailable)?.ok_or(ClaimError::Unavailable)?;
                assert_eq!((reply.header.channel, reply.header.corr), (0, 900), "unexpected frame while minting");
                assert_eq!(reply.header.ty, FrameType::Response, "claim refused: {}", String::from_utf8_lossy(&reply.body));
                serde_json::from_slice(&reply.body).map_err(|_| ClaimError::Protocol)
            }
        }
        let mut stream = registration::adopt_channel().unwrap().expect("probe must be channel launched");
        let connection_path = PathBuf::from(connection_path);
        let connection = connection_file::read(&connection_path).unwrap();
        authenticate_client(&mut stream, &connection, HANG_GUARD).await.unwrap();
        assert!(matches!(registration::adopt_channel(), Err(RegistrationError::Channel(RegistrationChannelError::AlreadyTaken))), "second take must refuse");
        let before = subc_client_rs::SubcConsumer::connect(&connection_path, Default::default()).await;
        // A claim refused after connecting names the connection it was for.
        assert!(matches!(before, Err(subc_client_rs::consumer::ConsumerError::Connect { ref path, ref endpoint, ref source })
            if *path == connection_path && !endpoint.is_empty() && matches!(source.get_ref().and_then(|error| error.downcast_ref::<ClaimError>()), Some(ClaimError::Unavailable))),
            "a pre-minter consumer must refuse specifically for the missing claim owner");
        let hello = Frame::build(FrameType::Hello, cerebellum::control_flags(), 0, 0, 1,
            serde_json::to_vec(&json!({"manifest":cerebellum::manifest::build("claim-probe"),"protocol_ver":PROTOCOL_VERSION,"control_ops":["health.check"]})).unwrap()).unwrap();
        write_frame(&mut stream, &hello).await.unwrap();
        let ack = read_frame(&mut stream).await.unwrap().unwrap();
        assert_eq!(ack.header.ty, FrameType::HelloAck);
        registration::install_claim_minter(Arc::new(Minter(tokio::sync::Mutex::new(stream)))).unwrap();
        let consumer = subc_client_rs::SubcConsumer::connect(&connection_path, Default::default()).await.expect("post-install SDK consumer presents claim");
        let result = consumer.call(RouteTarget::ManagementSurface { module_id:"ckbus".into() }, BindIdentity::new("probe", "claim-probe"),
            serde_json::to_vec(&json!({"method":"ckbus.credential","params":{}})).unwrap(), Default::default()).await;
        assert!(matches!(result, Err(subc_client_rs::consumer::CallError::Module(ref body)) if body.code == "test_bus_unavailable"), "fixture must receive the claimed SDK call: {result:?}");
        check_unregistered_decisions(done.parent().unwrap()).await;
        fs::write(done, b"passed").unwrap();
    });
}
