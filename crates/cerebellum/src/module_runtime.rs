//! Register first, then wait for the settings that configure the execution
//! planes. Control traffic continues while settings or startup recovery run.

use std::collections::VecDeque;
use std::future::Future;

use subc_client_rs::config::ConfigDeclareRequest;
use subc_protocol::config::CONFIG_GATE_CAPABILITY;
use tokio::task::JoinHandle;

use super::*;
use crate::ability_catalog::route::MailOpener;
use crate::agent_grants::AppApproval;
use crate::health_sentences::{Report, Sentence};
use crate::settings::{LiveSettings, Session, StartupSettings};

pub(crate) mod ability_catalog_route;
#[cfg(any(test, mail_source_reviewed))]
mod mail_source;
pub(crate) mod revokes;
pub(crate) mod shared_bus;

pub(super) struct RegistryInputs<B = cortexkit_bus_client::BusClient> {
    bus: Arc<shared_bus::SharedBus<B>>,
    opener: Arc<dyn MailOpener>,
    #[cfg(not(test))]
    shared_bus: Option<Arc<shared_bus::SharedBus>>,
}

#[cfg(any(test, module_fixtures))]
impl<B> RegistryInputs<B> {
    pub(crate) fn for_test(bus: shared_bus::SharedBus<B>, opener: Arc<dyn MailOpener>) -> Self {
        Self {
            bus: Arc::new(bus),
            opener,
            #[cfg(not(test))]
            shared_bus: None,
        }
    }
}

#[cfg(not(test))]
impl RegistryInputs {
    pub(super) fn production(config: &ModuleConfig) -> Self {
        let bus = Arc::new(shared_bus::new(config));
        Self {
            bus: bus.clone(),
            opener: Arc::new(ability_catalog_route::from_config(config)),
            shared_bus: Some(bus),
        }
    }
}

const STARTUP_WAIT: Duration = Duration::from_secs(5);

pub(super) struct Prepared {
    pub(super) planes: Planes,
    pub(super) teardown: ShutdownTeardown,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub(super) _user_browser_listener: Option<user_browser_bridge::ListenerTask>,
}

type Preparation<T = Prepared> = (ModuleConfig, T, Option<settings::ApplyReport>);

const REQUIRED_DAEMON_OPS: &[&str] = &[
    "claim.mint",
    "claim.present",
    subc_control::ops::CATALOG_LIST,
    subc_control::ops::ROUTE_OPEN,
    subc_control::ops::ROUTE_POLL,
    subc_protocol::scope::SCOPE_DESCRIBE_OP,
    "supervisor.live_roots",
    "operator.confirm",
];

const REQUIRED_DAEMON_CAPABILITIES: &[&str] = &[
    "manifest_registration_v1",
    "channel_lifecycle_v1",
    "admission_facts_relay_v1",
    subc_protocol::scope::CAP_SCOPES_V1,
    subc_protocol::scope::FLOW_IDENTITY_SCOPES_CAPABILITY,
    subc_protocol::scope::WORKER_RUNS_CAPABILITY,
    subc_protocol::ROUTE_CLOSE_REASONS_CAPABILITY,
];

fn missing_daemon_features(ack: &ModuleHelloAckBody, expect_settings: bool) -> String {
    // The daemon advertises config.declare, config.get, and config.applied
    // through the config.gate capability, not as individual entries in subc_ops.
    let settings = expect_settings.then_some(CONFIG_GATE_CAPABILITY);
    let caps = REQUIRED_DAEMON_CAPABILITIES.iter().copied().chain(settings);
    REQUIRED_DAEMON_OPS
        .iter()
        .filter(|op| !ack.subc_ops.iter().any(|present| present == **op))
        .map(|op| format!("missing daemon op: {op}"))
        .chain(
            caps.filter(|cap| !ack.subc_capabilities.iter().any(|present| present == *cap))
                .map(|cap| format!("missing daemon capability: {cap}")),
        )
        .collect::<Vec<_>>()
        .join("; ")
}

#[derive(Clone, Copy, Default)]
pub(super) struct ConnectionControl<'a> {
    pub(super) settings: Option<&'a Session>,
    pub(super) origin: registration::Origin,
    missing_features: &'a str,
    #[cfg(not(test))]
    shared_bus: Option<&'a shared_bus::SharedBus>,
}

impl ConnectionControl<'_> {
    fn annotate_health(self, report: &mut Report) {
        if !self.missing_features.is_empty() {
            let sentence = Some(Sentence::CortexKitTooOld);
            control::degrade_health(report, self.missing_features, sentence);
        }
        if let Some(session) = self.settings {
            session.annotate_health(report);
        }
        #[cfg(not(test))]
        if let Some(bus) = self.shared_bus {
            shared_bus::annotate_health(bus, report);
        }
    }
}

pub(super) async fn run<B: crate::mail_restrictions::watch::Bus + Send + Sync + 'static>(
    config: ModuleConfig,
    prepare: impl FnOnce(&mut Planes) + Send + 'static,
    calls: Option<journal::call_records::CallRecords>,
    handoff: Option<registration::Handoff>,
    registry: Option<RegistryInputs<B>>,
) -> ModuleEnding {
    let real_module = calls.is_some();
    // A SIGTERM arriving during connection or startup is held until the
    // module can act on it and join any recovery work it already started.
    #[cfg(unix)]
    let mut sigterm = listen_for_sigterm();
    let connection =
        match registration::Authenticated::connect(&config.connection_file_path, handoff).await {
            Ok(connection) => connection,
            Err(error) => return ModuleEnding::Disconnected(Err(error)),
        };
    let (origin, reader, write_half) = connection.split();
    #[cfg(windows)]
    let launch_replies = real_module.then(|| reader.launch_replies()).flatten();
    let mut incoming = Incoming::new(reader, registration::Reader::read_one);
    let deadlines = Arc::new(ConnectionDeadlines::default());
    let mut preparing: Option<JoinHandle<Preparation>> = None;
    let mut ready: Option<Prepared> = None;
    let preparing_slot = &mut preparing;
    let ready_slot = &mut ready;
    let serving = drive_connection(write_half, deadlines.clone(), |writer| async move {
        let declaration = real_module
            .then(cerebellum_core::config::config_path)
            .flatten()
            .as_deref()
            .and_then(settings::config_declaration);
        let can_declare = declaration.is_some();
        send_hello(&writer, &config, real_module, can_declare).await?;
        let ack = decode_hello_ack(incoming.read().await)?;
        #[cfg(windows)]
        let launch_route = registration::negotiate_launch(
            real_module && origin == registration::Origin::Inherited,
            &ack.subc_capabilities,
            &ack.subc_ops,
            launch_replies,
            writer.clone(),
        );
        let managed = can_declare
            && ack
                .subc_capabilities
                .iter()
                .any(|cap| cap == CONFIG_GATE_CAPABILITY);
        let session = real_module.then(|| Session::new(ack.negotiated_ver));
        let missing_features = missing_daemon_features(&ack, real_module);
        let connection_control = ConnectionControl {
            settings: session.as_ref(),
            origin,
            missing_features: &missing_features,
            #[cfg(not(test))]
            shared_bus: None,
        };
        let mut waiting = VecDeque::new();
        let module_id = config.module_id.clone();
        let startup = prepare_startup(
            &writer,
            session.as_ref(),
            declaration.filter(|_| managed),
            config,
            preparing_slot,
            move |config, live| {
                let mut prepared = prepare_module(config, prepare, calls);
                #[cfg(windows)]
                if let Ok(plane) = &prepared.planes.computer {
                    plane.install_launch_route(launch_route);
                }
                deadlines.install_display(Arc::clone(&prepared.planes.routes.display));
                prepared.planes.egress_deadlines = deadlines;
                if real_module {
                    apply_live(&prepared.planes, live);
                }
                prepared
            },
        );
        let result = wait_for_startup(
            &mut incoming,
            &writer,
            connection_control,
            &module_id,
            &mut waiting,
            startup,
        )
        .await;
        let Some((config, prepared, report)) = result? else {
            return Ok(());
        };
        let planes = prepared.planes.clone();
        planes.permission_setup.connect(&writer, &ack);
        #[cfg(all(target_os = "macos", not(test)))]
        {
            #[cfg(module_fixtures)]
            let check_desktop = !planes.desktop_fixture;
            #[cfg(not(module_fixtures))]
            let check_desktop = true;
            if check_desktop {
                crate::permission_setup::restart::look_at_start(&planes);
            }
        }
        *ready_slot = Some(prepared);
        #[cfg(all(target_os = "macos", mail_reviewed, not(test)))]
        if real_module {
            let rules = &planes.management.abilities.email_rules;
            crate::ability_use::host_command::mail::remove_leftovers_at_start(&rules.leftovers);
            crate::ability_use::host_command::mail::connect_restarts(
                &rules.restarts,
                &planes.activity,
            );
        }
        #[cfg(all(target_os = "macos", permission_notice_reviewed, not(test)))]
        let _permission_notices = real_module
            .then(|| crate::permission_notice::start(&config, &planes.permission_notices));
        #[cfg(not(test))]
        let bus = registry
            .as_ref()
            .and_then(|registry| registry.shared_bus.as_ref());
        let mail_reader = registry.as_ref().and_then(|registry| {
            let mark = real_module
                .then(cerebellum_core::platform_dirs::data_home)
                .flatten()
                .map(|home| cerebellum_core::format_floor::module_directory(&home))
                .filter(|root| !crate::restored::waits(root))
                .map(|root| {
                    crate::ability_grants::mail_limit::MailListMark::new(
                        root,
                        &planes.management.agent_grants().fleet,
                    )
                });
            crate::mail_restrictions::start(
                planes.management.abilities.ability_grants.clone()?,
                registry.bus.clone(),
                planes.catalog.clone(),
                registry.opener.clone(),
                ack.machine_id.as_deref(),
                mark,
            )
        });
        #[cfg(all(mail_source_reviewed, not(test)))]
        let mail_reader = mail_reader.map(Arc::new);
        #[cfg(all(mail_source_reviewed, not(test)))]
        let mut planes = planes;
        #[cfg(all(mail_source_reviewed, not(test)))]
        let mail_source = mail_reader.as_ref().and_then(|reader| {
            if !real_module {
                return None;
            }
            mail_source::start(&mut planes, reader, bus?, ack.machine_id.as_deref()?)
        });
        // EOF can be observed while earlier frames are still being handled.
        // End Mail authority on that read, not when the dispatch loop returns.
        if let Some(mail_reader) = mail_reader {
            incoming.on_end = Some(Box::new(move || {
                #[cfg(all(mail_source_reviewed, not(test)))]
                drop(mail_source);
                drop(mail_reader);
            }));
        }
        #[cfg(not(test))]
        let _install_watch = bus.zip(planes.catalog.as_ref()).map(|(bus, consumer)| {
            ability_catalog::marker_watch::start(consumer.clone(), bus.clone())
        });
        #[cfg(not(test))]
        let _deleted_fonsos = real_module
            .then(|| crate::deleted_fonso::start(planes.clone()))
            .flatten();
        #[cfg(not(test))]
        let _shared_permissions = real_module
            .then(|| crate::fleet_permissions::start(Arc::clone(planes.management.agent_grants())));
        #[cfg(not(test))]
        let _grant_revokes = bus.map(|bus| revokes::start(bus.clone(), &planes));
        #[cfg(not(test))]
        let _answers = real_module.then(|| {
            use crate::consent_drain::{arrivals, own_cards};
            let catalog = config.connection_file_path.clone();
            [
                arrivals::Task::spawn(own_cards::keep_reading(planes.clone())),
                arrivals::Task::spawn(arrivals::catalog_changes(catalog, planes.clone())),
            ]
        });
        #[cfg(not(test))]
        let _settled_cards = bus.map(|bus| {
            use crate::consent_drain::arrivals::{card_settled::settled_cards, Task};
            Task::spawn(settled_cards(
                bus.clone(),
                config.module_id.clone(),
                planes.clone(),
            ))
        });
        #[cfg(not(test))]
        let connection_control = ConnectionControl {
            shared_bus: bus.map(Arc::as_ref),
            ..connection_control
        };
        let _consent_shutdown = ConsentShutdown(Arc::clone(&planes.drain_signal));
        if real_module {
            let mut draining = planes.drain_signal.subscribe();
            tokio::spawn(async move {
                if draining.wait_for(|draining| *draining).await.is_ok() {
                    crate::open_app_history::stop_accepting_jobs();
                }
            });
        }
        let _reply_packer = planes.calls.start_reply_packer();
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let _returner = crate::freed_memory::start(
            Arc::clone(&planes.health),
            cerebellum_linux::return_freed_memory,
        );
        let serve = Box::pin(serve_registered(
            incoming,
            waiting,
            writer.clone(),
            &config,
            planes.clone(),
            connection_control,
        ));
        if let Some(session) = &session {
            // The daemon binds apply attempts to this connection. Ending the
            // serve loop drops any unconfirmed report with the settings session.
            tokio::select! {
                result = serve => result,
                () = session.live(
                    &writer,
                    report,
                    |settings| apply_live(&planes, settings),
                    || settings_unreadable(&planes),
                ) => unreachable!("settings live loop ends with the connection"),
            }
        } else {
            serve.await
        }
    });
    #[cfg(unix)]
    let ending = end_on_disconnect_or_sigterm(serving, sigterm.as_mut()).await;
    #[cfg(not(unix))]
    let ending = ModuleEnding::Disconnected(serving.await);

    if real_module {
        crate::open_app_history::stop_accepting_jobs();
    }

    // A blocking startup worker cannot be cancelled mid-recovery. Join it if
    // the connection ended or SIGTERM arrived before it could publish planes.
    let cleanup = async {
        if let Some(worker) = preparing.take() {
            if let Ok((_, prepared, _)) = worker.await {
                ready = Some(prepared);
            }
        }
        if let Some(prepared) = ready {
            prepared.teardown.run_or_join().await;
        }
    };
    #[cfg(unix)]
    let mut cleanup = std::pin::pin!(cleanup);
    #[cfg(unix)]
    if let (ModuleEnding::Disconnected(_), Some(sigterm)) = (&ending, sigterm.as_mut()) {
        // EOF may have started teardown before SIGTERM arrived. Join the same
        // cleanup in either case, but let the signal decide how the process exits.
        return tokio::select! {
            biased;
            Some(()) = sigterm.recv() => {
                cleanup.await;
                ModuleEnding::Terminated
            }
            () = &mut cleanup => ending,
        };
    }
    cleanup.await;
    ending
}

async fn prepare_startup<T: Send + 'static>(
    writer: &mpsc::Sender<Frame>,
    session: Option<&Session>,
    declaration: Option<ConfigDeclareRequest>,
    mut config: ModuleConfig,
    preparing: &mut Option<JoinHandle<Preparation<T>>>,
    prepare: impl FnOnce(&ModuleConfig, LiveSettings) -> T + Send + 'static,
) -> Result<Preparation<T>, ModuleError> {
    let (startup, report) = match (session, declaration) {
        (Some(session), Some(declaration)) => {
            let (settings, report) = session.initial(writer, declaration).await;
            (Some(settings), report)
        }
        (Some(_), None) => std::future::pending().await,
        (None, _) => (None, None),
    };
    let output = preparing
        .insert(tokio::task::spawn_blocking(move || {
            let mut live = LiveSettings::default();
            if let Some(StartupSettings {
                health,
                agent_cursor,
                browser,
                live: effective,
                ..
            }) = startup
            {
                config.health = health;
                config.agent_cursor = agent_cursor;
                config.browser = browser;
                live = effective;
            }
            let prepared = prepare(&config, live);
            (config, prepared, report)
        }))
        .await;
    preparing.take();
    let output = output.map_err(|error| ModuleError::Message(error.to_string()))?;
    if let Some(session) = session {
        session.mark_applied();
    }
    Ok(output)
}

async fn wait_for_startup<R, F, Next, T>(
    incoming: &mut Incoming<F, Next>,
    writer: &mpsc::Sender<Frame>,
    connection_control: ConnectionControl<'_>,
    module_id: &str,
    waiting: &mut VecDeque<Frame>,
    work: impl Future<Output = Result<T, ModuleError>>,
) -> Result<Option<T>, ModuleError>
where
    F: Future<Output = (Result<Option<Frame>, String>, R)>,
    Next: Fn(R) -> F,
{
    let session = connection_control.settings;
    let mut work = std::pin::pin!(work);
    let mut timeout = std::pin::pin!(tokio::time::sleep(STARTUP_WAIT));
    let health = HealthState::new();
    let mut expired = false;
    loop {
        tokio::select! {
            biased;
            result = &mut work => return result.map(Some),
            () = &mut timeout, if !expired => {
                expired = true;
                for frame in waiting.drain(..) {
                    refuse_early(frame, writer, session.is_some()).await?;
                }
            }
            incoming = incoming.read() => {
                let Some(frame) = incoming.map_err(ModuleError::Message)? else { return Ok(None) };
                if control::is_health_request(&frame) {
                    let mut report = Report::of(&health);
                    if session.is_none() {
                        // The first moments of a start. Nobody notices them.
                        control::degrade_health(&mut report, "startup_in_progress", None);
                    }
                    event_publish::gauges().annotate_health(&mut report);
                    connection_control.annotate_health(&mut report);
                    control::send_control_response(&frame, writer, report.into_answer()).await?;
                    continue;
                }
                if session.is_some_and(|session| session.take(&frame)) { continue; }
                if let Some(session) = session.filter(|session| session.is_review(&frame)) {
                    session.review(writer, &frame, module_id).await?;
                    continue;
                }
                if frame.header.channel == 0 {
                    if frame.header.ty == FrameType::Goodbye || is_draining(&frame) { return Ok(None); }
                    if frame.header.ty == FrameType::Ping {
                        let reply = Frame::build_with_version(frame.header.ver, FrameType::Pong, frame.header.flags, 0, 0, frame.header.corr, Vec::new())
                            .map_err(|error| ModuleError::Message(error.to_string()))?;
                        send(writer, reply).await?;
                        continue;
                    }
                }
                if !expired && waiting.len() == DISPATCH_LOOKAHEAD_FRAMES {
                    // Do not keep any early work if we cannot also keep its
                    // later cancels and route-close messages in arrival order.
                    expired = true;
                    for queued in waiting.drain(..) {
                        refuse_early(queued, writer, session.is_some()).await?;
                    }
                }
                if expired {
                    refuse_early(frame, writer, session.is_some()).await?;
                } else {
                    waiting.push_back(frame);
                }
            }
        }
    }
}

fn is_draining(frame: &Frame) -> bool {
    frame.header.ty == FrameType::Push
        && matches!(
            serde_json::from_slice(&frame.body),
            Ok(subc_protocol::session::ModuleControlCommand::Draining { .. })
        )
}

async fn refuse_early(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    waiting_for_settings: bool,
) -> Result<(), ModuleError> {
    if frame.header.ty != FrameType::Request {
        return Ok(());
    }
    let header = frame.header;
    send_route_error(
        writer,
        header.ver,
        header.channel,
        header.epoch,
        header.corr,
        "not_ready",
        if waiting_for_settings {
            "Cerebellum is waiting for managed settings; check `ck config status` before retrying."
        } else {
            "Cerebellum is still initializing; retry this request later."
        },
    )
    .await
}

pub(super) async fn offer_control(
    connection_control: ConnectionControl<'_>,
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    module_id: &str,
    planes: &Planes,
) -> Result<bool, ModuleError> {
    let session = connection_control.settings;
    if session.is_some_and(|session| session.take(frame)) {
        return Ok(true);
    }
    if control::is_health_request(frame) {
        let mut report = control::collected_health(&planes.health, &planes.routes, Some(planes));
        connection_control.annotate_health(&mut report);
        control::send_control_response(frame, writer, report.into_answer()).await?;
        return Ok(true);
    }
    if let Some(session) = session.filter(|session| session.is_review(frame)) {
        session.review(writer, frame, module_id).await?;
        return Ok(true);
    }
    Ok(false)
}

/// Only what lets an app be used without asking is taken back. The other settings
/// stay as they were.
fn settings_unreadable(planes: &Planes) {
    planes
        .management
        .agent_grants()
        .apply_app_approval(AppApproval::Unread);
}

fn apply_live(planes: &Planes, settings: LiveSettings) {
    planes.management.agent_grants().apply_app_approval(
        match (settings.approvals.signed_apps, settings.approved) {
            (true, true) => AppApproval::SignedApps,
            (true, false) => AppApproval::UnconfirmedSignedApps,
            (false, _) => AppApproval::EachApp,
        },
    );
    #[cfg(takeover_timed_approval_reviewed)]
    planes
        .management
        .apps
        .computer_grants()
        .set_takeover_timed(settings.approvals.takeover_timed);
    *planes
        .approvals
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = settings.approvals;
    #[cfg(all(permission_notice_reviewed, any(target_os = "macos", test)))]
    planes
        .permission_notices
        .set_enabled(settings.permission_notices);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if let Ok(computer) = &planes.computer {
        computer.apply_live_settings(settings.app_use_settings());
    }
}

#[cfg(test)]
#[path = "module_runtime_tests.rs"]
mod settings_tests;
