use crate::agent_grants::app_use_approval::operator_confirm::{scope, Call};
use crate::agent_grants::app_use_approval::Approval;
use cerebellum_core::config::AppUse;
use cerebellum_desktop::for_tests::app_use::resolve;
#[cfg(unix)]
use cerebellum_desktop::for_tests::app_use::LiveAppUseFixture;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use subc_protocol::{session::OperatorConfirmRequest, Frame, FrameType};
use tokio::sync::mpsc;

#[tokio::test]
async fn app_use_keeps_its_missing_channel_remedy() {
    let approval = Approval::default();
    approval.observe(Some(AppUse::Foreground));
    let cancel = crate::CancelHandle::pending();
    let note = std::cell::RefCell::new(None);
    crate::computer_capability::picture_slot::APP_USE_NOTE
        .scope(note, async {
            assert_eq!(resolve(&approval, AppUse::Foreground, &cancel).await, AppUse::Background);
            crate::computer_capability::picture_slot::APP_USE_NOTE.with(|note| {
                assert_eq!(
                    note.borrow().as_deref(),
                    Some("Using background mode: operator confirmation is unsupported on this connection.")
                );
            });
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn app_use_keeps_its_request_bytes_and_shares_the_wire_with_grant() {
    use crate::management_dispatch::operator_confirmation::{self as grant, Check};
    use subc_protocol::{BindIdentity, RouteTarget};

    let planes = crate::Planes::new(Arc::new(crate::HealthState::default()));
    let (writer, mut outgoing) = mpsc::channel(8);
    let approval = Approval::default();
    approval.observe(Some(AppUse::Foreground));
    let cancel = crate::CancelHandle::pending();
    let approval = scope(
        Call::new(planes.operator_confirm.clone(), writer.clone(), (7, 9)),
        resolve(&approval, AppUse::Foreground, &cancel),
    );
    let grant_request = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        11,
        4,
        42,
        br#"{"method":"ability_access.grant","params":{}}"#.to_vec(),
    )
    .unwrap();
    let facts = crate::AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "operator"),
        None,
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    planes.routes.insert(11, 4, facts.clone());
    let grant_summary = "Turn on Calendar for this Fonso";
    let subject = grant::Subject {
        agent_id: "granted-agent",
        abilities: &["@cortexkit/ability-calendar"],
    };
    let grant = crate::TerminalArbiter::scope_for_test(
        grant_request.clone(),
        crate::call_context::CALL_DEADLINE.scope(
            tokio::time::Instant::now() + Duration::from_secs(300),
            grant::confirm(
                &grant_request,
                &writer,
                &facts,
                &planes,
                subject,
                grant_summary,
            ),
        ),
    );
    let daemon = async {
        let requests = tokio::time::timeout(Duration::from_secs(5), async {
            [
                outgoing.recv().await.unwrap(),
                outgoing.recv().await.unwrap(),
            ]
        })
        .await
        .expect("both control requests must be pending before either reply");
        let original = OperatorConfirmRequest::new(
            "Let Fonsos bring apps to the front and type into them",
            7,
            9,
        );
        let expected = serde_json::to_vec(&original).unwrap();
        let app = requests
            .iter()
            .find(|frame| frame.body == expected)
            .expect("byte-identical app-use request");
        let grant = requests
            .iter()
            .find(|frame| frame.body != expected)
            .expect("distinct grant request");
        let grant_body: OperatorConfirmRequest = serde_json::from_slice(&grant.body).unwrap();
        assert_eq!((grant_body.route_channel, grant_body.route_epoch), (11, 4));
        assert_eq!(grant_body.summary, grant_summary);
        assert_ne!(app.header.corr, grant.header.corr);
        for (request, kind, body) in [
            (
                grant,
                FrameType::Error,
                br#"{"code":"operator_declined","message":"refused"}"#.as_slice(),
            ),
            (
                app,
                FrameType::Response,
                br#"{"op":"operator.confirm","outcome":"confirmed"}"#.as_slice(),
            ),
        ] {
            let reply = Frame::build(
                kind,
                crate::control_flags(),
                0,
                0,
                request.header.corr,
                body.to_vec(),
            )
            .unwrap();
            assert!(crate::deliver_control_reply(&reply, &planes));
        }
    };
    let (app, grant, ()) = tokio::join!(approval, grant, daemon);
    assert_eq!(app, AppUse::Foreground);
    assert_eq!(
        grant,
        Check::Refused(json!({
            "outcome": "operator_confirmation_declined",
            "causes": [{"code": "check_declined", "group": "permission"}],
        }))
    );
}

#[cfg(unix)]
mod daemon {
    use super::*;
    use crate::agent_grants::app_use_approval::operator_confirm::{confirm, Cause, Wire};
    use crate::computer_capability::AppUseSettings;
    use cerebellum_core::config::AppUse;
    use cerebellum_desktop::for_tests::app_use::{LiveAppUse, SUMMARY};
    use cortexkit_test_support::ScratchDir;
    use std::{fs, path::Path, time::Duration};
    use subc_control::ClientControlRequest;
    use subc_daemon::router::{FrameSink, OutboundFrame};
    use subc_daemon::{
        ConnectionId, ControlHandler, ForwardingTable, Registry, RouteCtx, SupervisorHandle,
    };
    use subc_protocol::manifest::{
        Concurrency, ExecutionMode, IdentityScope, ModuleManifest, ProviderRole, Tool,
    };
    use subc_protocol::session::{ModuleControlRequest, ModuleControlResponse};
    use subc_protocol::{
        BindIdentity, ModuleHelloAckBody, ModuleHelloBody, RouteTarget, PROTOCOL_VERSION,
    };
    use tokio::time::timeout;

    const TEST_NAME: &str =
        "desktop_tests::operator_confirm_tests::daemon::operator_confirm_daemon_scenarios";

    fn frame(kind: FrameType, corr: u64, body: serde_json::Value) -> Frame {
        Frame::build(
            kind,
            crate::control_flags(),
            0,
            0,
            corr,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap()
    }

    fn ctx(
        id: u64,
    ) -> (
        RouteCtx,
        mpsc::Receiver<OutboundFrame>,
        mpsc::Sender<OutboundFrame>,
    ) {
        let (tx, rx) = mpsc::channel(16);
        (
            RouteCtx {
                connection_id: ConnectionId::new(id),
                egress: FrameSink::new(tx.clone()),
            },
            rx,
            tx,
        )
    }

    async fn receive(rx: &mut mpsc::Receiver<OutboundFrame>) -> Frame {
        timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("daemon reply deadline")
            .expect("daemon egress open")
            .frame
    }

    fn script_executable(path: &Path) -> bool {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("ckdev-"))
    }

    #[test]
    fn script_guard_rejects_an_executable_that_would_use_the_os_provider() {
        assert!(!script_executable(Path::new("cerebellum-tests")));
        assert!(script_executable(Path::new("ckdev-cerebellum-tests")));
    }

    fn unstamped_foreground() -> LiveAppUse {
        let live = LiveAppUse::default();
        live.apply(AppUseSettings {
            app_use: AppUse::Foreground,
            approved: false,
        });
        live
    }

    struct Fixture {
        root: ScratchDir,
        wire: Arc<Wire>,
        writer: mpsc::Sender<Frame>,
        route: (u16, u32),
        requests: Arc<std::sync::Mutex<Vec<u64>>>,
        pumps: Vec<tokio::task::JoinHandle<()>>,
        _client_rx: mpsc::Receiver<OutboundFrame>,
        handler: Arc<ControlHandler>,
        client: RouteCtx,
        client_route: (u16, u32),
        module_egress: mpsc::Sender<OutboundFrame>,
        responses: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
        reply_received: tokio::sync::watch::Sender<u64>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for task in &self.pumps {
                task.abort();
            }
        }
    }

    impl Fixture {
        async fn start(script: &str) -> Self {
            // The daemon otherwise silently retains its OS provider. Assert its
            // exact selection condition before configuring any test prompt.
            assert!(
                script_executable(&std::env::current_exe().unwrap()),
                "operator tests must run a ckdev- copy; refusing to reach the OS provider"
            );
            let root = ScratchDir::new("cerebellum-operator-confirm");
            let script_path = root.join("operator.script");
            let events = root.join("operator.events");
            fs::write(
                &script_path,
                script.replace("$RELEASE", root.join("release").to_str().unwrap()),
            )
            .unwrap();
            assert!(script_path.is_file());
            let forwarding = Arc::new(ForwardingTable::default());
            forwarding.configure_operator_script(&script_path, Some(&events), None);
            let supervisor = SupervisorHandle::new();
            supervisor.set_spawn_nonce("cerebellum", "fixture-nonce".into());
            let handler = Arc::new(
                ControlHandler::with_forwarding(Arc::new(Registry::default()), forwarding.clone())
                    .with_supervisor(supervisor),
            );
            let (module, mut module_rx, module_egress) = ctx(1);
            let manifest = ModuleManifest::builder("cerebellum", "0.1.0")
                .protocol_ver(PROTOCOL_VERSION)
                .provides(vec![ProviderRole::ToolProvider {
                    tools: vec![Tool {
                        name: "computer.wait".into(),
                        description: None,
                        execution_mode: ExecutionMode::Pure,
                        schema: json!({}),
                    }],
                    identity_scope: vec![IdentityScope::Project, IdentityScope::Session],
                    concurrency: Concurrency::ModuleManaged,
                    emits_push: true,
                    sub_supervises: false,
                }])
                .build();
            let hello = ModuleHelloBody {
                manifest,
                protocol_ver: PROTOCOL_VERSION,
                control_ops: None,
                launch_nonce: Some("fixture-nonce".into()),
                module_capabilities: None,
                resume_token: None,
            };
            let mut hello = serde_json::to_value(hello).unwrap();
            // Optional release evidence must not prevent registration of a
            // valid tool provider whose takeover_pointer_fronting_review_revision
            // gate is reported as MissingExternalInput.
            let mut gate_outcomes = vec![json!("Pass"); 16];
            gate_outcomes[11] = json!({"MissingExternalInput":{"gate":"takeover_pointer_fronting_review_revision"}});
            hello["manifest"]["computer_plane_release"] = json!({
                "frozen_row_count":13,"canonical_row_count":13,
                "advertised_row_count":1,"advertised_capabilities":["computer.wait"],
                "gate_admitted_capabilities":["computer.wait"],
                "exercised_row_count":0,"functional_computer_plane":false,
                "scope":"partial_runtime_advertisement","gate_outcomes":gate_outcomes,
            });
            assert!(handler
                .handle_control_frame(&module, frame(FrameType::Hello, 1, hello))
                .await
                .unwrap()
                .is_empty());
            let ack: ModuleHelloAckBody =
                serde_json::from_slice(&receive(&mut module_rx).await.body).unwrap();
            assert!(ack.subc_ops.contains(&"operator.confirm".into()));
            let (client, mut client_rx, _client_egress) = ctx(2);
            let open = ClientControlRequest::RouteOpen {
                busy_refusals: None,
                target: RouteTarget::ToolProvider {
                    module_id: "cerebellum".into(),
                },
                identity: BindIdentity::new("unit", "operator-test"),
                consumer_identity: None,
                consumer_capabilities: None,
                role_versions: None,
                admission_facts: None,
                scope: None,
            };
            let open_task = {
                let handler = handler.clone();
                let client = client.clone();
                tokio::spawn(async move {
                    handler
                        .handle_control_frame(
                            &client,
                            frame(FrameType::Request, 2, serde_json::to_value(open).unwrap()),
                        )
                        .await
                        .unwrap()
                })
            };
            let bind = receive(&mut module_rx).await;
            let route = match serde_json::from_slice::<ModuleControlRequest>(&bind.body).unwrap() {
                ModuleControlRequest::RouteBind {
                    route_channel,
                    epoch,
                    ..
                } => (route_channel, epoch),
                other => panic!("expected route.bind, got {other:?}"),
            };
            handler
                .handle_control_frame(
                    &module,
                    frame(
                        FrameType::Response,
                        bind.header.corr,
                        serde_json::to_value(ModuleControlResponse::RouteBindAck {}).unwrap(),
                    ),
                )
                .await
                .unwrap();
            let immediate = open_task.await.unwrap();
            let opened = if immediate.is_empty() {
                receive(&mut client_rx).await
            } else {
                immediate.into_iter().next().unwrap()
            };
            let opened: serde_json::Value = serde_json::from_slice(&opened.body).unwrap();
            let client_route = (
                opened["route_channel"].as_u64().unwrap() as u16,
                opened["route_epoch"].as_u64().unwrap() as u32,
            );
            let wire = Arc::new(Wire::default());
            let (writer, mut outgoing) = mpsc::channel::<Frame>(16);
            let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
            let responses = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (reply_received, _) = tokio::sync::watch::channel(0);
            let request_pump = {
                let requests = requests.clone();
                let responses = responses.clone();
                let reply_received = reply_received.clone();
                let handler = handler.clone();
                let module = module.clone();
                let wire = wire.clone();
                tokio::spawn(async move {
                    while let Some(request) = outgoing.recv().await {
                        if request.header.ty == FrameType::Request {
                            requests.lock().unwrap().push(request.header.corr);
                        }
                        for response in handler
                            .handle_control_frame(&module, request)
                            .await
                            .unwrap()
                        {
                            responses.lock().unwrap().push(json!({"corr":response.header.corr,"body":serde_json::from_slice::<serde_json::Value>(&response.body).unwrap_or_default()}));
                            reply_received.send_modify(|received| *received += 1);
                            wire.deliver(&response);
                        }
                    }
                })
            };
            let response_pump = {
                let responses = responses.clone();
                let reply_received = reply_received.clone();
                let wire = wire.clone();
                tokio::spawn(async move {
                    while let Some(response) = module_rx.recv().await {
                        responses.lock().unwrap().push(json!({"corr":response.frame.header.corr,"body":serde_json::from_slice::<serde_json::Value>(&response.frame.body).unwrap_or_default()}));
                        reply_received.send_modify(|received| *received += 1);
                        wire.deliver(&response.frame);
                    }
                })
            };
            Self {
                root,
                wire,
                writer,
                route,
                requests,
                pumps: vec![request_pump, response_pump],
                _client_rx: client_rx,
                handler,
                client,
                client_route,
                module_egress,
                responses,
                reply_received,
            }
        }

        fn call_on(&self, route: (u16, u32)) -> Call {
            Call::new(self.wire.clone(), self.writer.clone(), route)
        }

        async fn mode(
            &self,
            live: &LiveAppUse,
            cancel: &crate::CancelHandle,
        ) -> (AppUse, Option<String>) {
            crate::computer_capability::picture_slot::APP_USE_NOTE
                .scope(
                    std::cell::RefCell::new(None),
                    scope(self.call_on(self.route), async {
                        let mode = live.settings_for_call();
                        let mode = live.approved_mode(mode, cancel).await;
                        (
                            mode,
                            crate::computer_capability::picture_slot::APP_USE_NOTE
                                .with(|note| note.borrow().clone()),
                        )
                    }),
                )
                .await
        }

        fn events(&self) -> Vec<serde_json::Value> {
            fs::read_to_string(self.root.join("operator.events"))
                .unwrap_or_default()
                // The provider writes concurrently; a trailing fragment is not
                // an event until its newline has been written.
                .split_inclusive('\n')
                .filter(|line| line.ends_with('\n'))
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }
        fn prompts(&self) -> usize {
            self.events()
                .iter()
                .filter(|event| event["event"] == "prompt_shown")
                .count()
        }
        async fn event(&self, name: &str) {
            timeout(Duration::from_secs(5), async {
                while !self.events().iter().any(|event| event["event"] == name) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("script provider event deadline");
        }

        async fn cancelled_reply(&self, corr: u64) {
            let mut received = self.reply_received.subscribe();
            timeout(Duration::from_secs(5), async {
                loop {
                    if self.responses.lock().unwrap().iter().any(|response| {
                        response["corr"] == corr
                            && response["body"]["code"] == "operator_declined"
                            && response["body"]["detail"]["reason"] == "caller_cancelled"
                    }) {
                        return;
                    }
                    received.changed().await.expect("reply pump remains alive");
                }
            })
            .await
            .expect("daemon cancellation reply deadline");
        }
    }

    async fn approvals_and_changes() {
        let f = Fixture::start("approve\napprove\n").await;
        let live = unstamped_foreground();
        let cancel = crate::CancelHandle::pending();
        assert_eq!(f.mode(&live, &cancel).await, (AppUse::Foreground, None));
        assert_eq!(f.mode(&live, &cancel).await, (AppUse::Foreground, None));
        assert_eq!(f.prompts(), 1, "approval is reused by the second call");
        let deliver = |app_use| {
            live.apply(AppUseSettings {
                app_use,
                approved: false,
            })
        };
        deliver(AppUse::Foreground);
        assert_eq!(f.mode(&live, &cancel).await.0, AppUse::Foreground);
        assert_eq!(f.prompts(), 1, "redelivering the same mode keeps approval");
        deliver(AppUse::Background);
        assert_eq!(f.mode(&live, &cancel).await, (AppUse::Background, None));
        assert_eq!(f.prompts(), 1, "narrowing never asks");
        deliver(AppUse::Foreground);
        assert_eq!(f.mode(&live, &cancel).await.0, AppUse::Foreground);
        assert_eq!(f.prompts(), 2, "switching back needs fresh approval");
    }

    async fn managed_settings_only_skip_confirmation_for_stamped_modes() {
        use crate::settings::config_apply;
        use subc_protocol::config::{ConfigStatus, ConfigView};

        let f = Fixture::start("approve\napprove\n").await;
        let live = LiveAppUse::default();
        let cancel = crate::CancelHandle::pending();
        let foreground = |status| {
            config_apply(&ConfigView::new(
                0,
                json!({"computer_use":{"app_use":"foreground"}}),
                Default::default(),
                vec![],
                status,
            ))
            .unwrap()
        };

        for status in [ConfigStatus::Active, ConfigStatus::Pending] {
            live.apply(foreground(status).app_use_settings());
            assert_eq!(f.mode(&live, &cancel).await, (AppUse::Foreground, None));
            assert_eq!(f.prompts(), 0);
            live.apply(AppUseSettings::default());
            assert_eq!(f.mode(&live, &cancel).await, (AppUse::Background, None));
        }

        live.apply(foreground(ConfigStatus::Unstamped).app_use_settings());
        assert_eq!(f.mode(&live, &cancel).await, (AppUse::Foreground, None));
        assert_eq!(f.prompts(), 1);

        let restarted = LiveAppUse::default();
        restarted.apply(foreground(ConfigStatus::Unstamped).app_use_settings());
        assert_eq!(
            f.mode(&restarted, &cancel).await,
            (AppUse::Foreground, None)
        );
        assert_eq!(f.prompts(), 2);

        let f = Fixture::start("decline\n").await;
        let live = LiveAppUse::default();
        live.apply(foreground(ConfigStatus::Unstamped).app_use_settings());
        let (mode, note) = f.mode(&live, &cancel).await;
        assert_eq!(mode, AppUse::Background);
        assert!(note.unwrap().contains("declined"));
        let (mode, note) = f.mode(&live, &cancel).await;
        assert_eq!(mode, AppUse::Background);
        assert!(note.unwrap().contains("retry after"));
        assert_eq!(f.prompts(), 1);
    }

    async fn failures_and_deadlines() {
        let cancel = crate::CancelHandle::pending();
        let f = Fixture::start("decline\napprove\n").await;
        let live = unstamped_foreground();
        let (mode, note) = f.mode(&live, &cancel).await;
        assert_eq!(mode, AppUse::Background);
        assert!(note.unwrap().contains("declined"));
        let (mode, note) = f.mode(&live, &cancel).await;
        assert_eq!(mode, AppUse::Background);
        let note = note.unwrap();
        assert!(
            note.contains("retry after") && note.contains("ms"),
            "{note}"
        );
        assert_eq!(f.prompts(), 1, "the decline hold does not re-prompt");

        let f = Fixture::start("unavailable\n").await;
        let (mode, note) = f.mode(&unstamped_foreground(), &cancel).await;
        assert_eq!(mode, AppUse::Background);
        assert!(note.unwrap().contains("presence is unavailable"));
        assert_eq!(f.prompts(), 1);

        let f = Fixture::start("approve\n").await;
        let live = unstamped_foreground();
        let (mode, note) = crate::call_context::CALL_DEADLINE
            .scope(
                tokio::time::Instant::now() + Duration::from_secs(20),
                f.mode(&live, &cancel),
            )
            .await;
        assert_eq!(mode, AppUse::Background);
        assert!(note.unwrap().contains("call's time limit"));
        assert_eq!(f.prompts(), 0, "a too-short call never starts a prompt");
        let wrong_route = f.call_on((f.route.0, f.route.1 + 1));
        assert_eq!(
            confirm(Some(&wrong_route), SUMMARY).await,
            Err(Cause::NotPermitted)
        );
        assert_eq!(f.prompts(), 0, "a different epoch cannot lend authority");
    }

    async fn concurrent_calls_share_one_prompt() {
        let f = Fixture::start("approve when $RELEASE\n").await;
        let live = unstamped_foreground();
        let first = crate::CancelHandle::pending();
        let second = crate::CancelHandle::pending();
        let calls = async { tokio::join!(f.mode(&live, &first), f.mode(&live, &second)) };
        let release = async {
            f.event("prompt_shown").await;
            tokio::task::yield_now().await;
            assert_eq!(f.prompts(), 1);
            fs::write(f.root.join("release"), "go").unwrap();
        };
        let ((first, second), ()) = tokio::join!(calls, release);
        assert_eq!(first, (AppUse::Foreground, None));
        assert_eq!(second, (AppUse::Foreground, None));
        assert_eq!(f.prompts(), 1);
    }

    async fn cancel_and_goodbye_withdraw() {
        let f = Fixture::start("hang\napprove\n").await;
        let live = unstamped_foreground();
        let cancel = crate::CancelHandle::pending();
        let waiting = f.mode(&live, &cancel);
        tokio::pin!(waiting);
        tokio::select! {
            _ = &mut waiting => panic!("hang must await cancellation"),
            _ = f.event("prompt_shown") => {},
        }
        let cancelled_corr = {
            let requests = f.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            requests[0]
        };
        let held_delivery = f.module_egress.reserve_many(16).await.unwrap();
        cancel.cancel();
        assert_eq!(waiting.await.0, AppUse::Background);
        f.event("withdraw").await;
        f.event("provider_returned").await;
        assert_eq!(f.prompts(), 1);
        // Provider return is not cancellation completion: the daemon retains
        // its per-module slot until the terminal reply can enter egress.
        let busy = f.mode(&live, &crate::CancelHandle::pending()).await;
        assert_eq!(busy.0, AppUse::Background, "{busy:?}");
        assert!(busy
            .1
            .as_deref()
            .unwrap()
            .contains("presence is unavailable"));
        let busy_reply = f.responses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(busy_reply["body"]["code"], "operator_presence_unavailable");
        assert_eq!(busy_reply["body"]["detail"]["reason"], "module_limit");
        assert_eq!(f.prompts(), 1, "a busy module cannot start another prompt");
        drop(held_delivery);
        f.cancelled_reply(cancelled_corr).await;
        let resumed = f.mode(&live, &crate::CancelHandle::pending()).await;
        fs::write(
            f.root.join("operator.responses.json"),
            serde_json::to_vec_pretty(&*f.responses.lock().unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            resumed.0,
            AppUse::Foreground,
            "a cancelled prompt never seeds approval: {resumed:?}; provider events: {:?}; replies: {:?}",
            f.events(), f.responses.lock().unwrap()
        );
        assert_eq!(f.prompts(), 2);

        let f = Fixture::start("hang\n").await;
        let live = unstamped_foreground();
        let cancel = crate::CancelHandle::pending();
        let waiting = f.mode(&live, &cancel);
        tokio::pin!(waiting);
        tokio::select! {
            _ = &mut waiting => panic!("hang must await route closure"),
            _ = f.event("prompt_shown") => {},
        }
        let goodbye = Frame::build(
            FrameType::Goodbye,
            crate::control_flags(),
            f.client_route.0,
            f.client_route.1,
            0,
            Vec::new(),
        )
        .unwrap();
        subc_daemon::Router::with_control_handler(f.handler.clone())
            .route_for_connection(&f.client, goodbye)
            .await
            .unwrap();
        assert_eq!(
            timeout(Duration::from_secs(5), waiting).await.unwrap().0,
            AppUse::Background
        );
        f.event("withdraw").await;
    }

    #[test]
    fn operator_confirm_daemon_scenarios() {
        if std::env::var_os("CEREBELLUM_OPERATOR_CHILD").is_none() {
            let binary = cortexkit_test_support::ckdev_binary(std::env::current_exe().unwrap());
            for scenario in ["all", "restart", "restart"] {
                let status = std::process::Command::new(&binary)
                    .args(["--exact", TEST_NAME, "--nocapture"])
                    .env("CEREBELLUM_OPERATOR_CHILD", scenario)
                    .status()
                    .unwrap();
                assert!(status.success(), "operator scenario {scenario} failed");
            }
            return;
        }
        // The daemon clears its module slot synchronously after enqueueing the
        // terminal reply. On one runtime thread, receiving that reply is a
        // post-cleanup barrier; a provider log from a blocking thread is not.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                if std::env::var("CEREBELLUM_OPERATOR_CHILD").unwrap() == "restart" {
                    let f = Fixture::start("approve\n").await;
                    assert_eq!(
                        f.mode(&unstamped_foreground(), &crate::CancelHandle::pending())
                            .await
                            .0,
                        AppUse::Foreground
                    );
                    assert_eq!(
                        f.prompts(),
                        1,
                        "each new process must ask, not trust a stored marker"
                    );
                    return;
                }
                approvals_and_changes().await;
                managed_settings_only_skip_confirmation_for_stamped_modes().await;
                failures_and_deadlines().await;
                concurrent_calls_share_one_prompt().await;
                cancel_and_goodbye_withdraw().await;
            });
    }
}
