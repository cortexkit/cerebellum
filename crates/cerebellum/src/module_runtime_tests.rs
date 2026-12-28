use super::*;
use subc_protocol::config::{ConfigGetReply, ConfigStatus, ConfigView};
use subc_transport::frame_io::write_frame;

#[path = "module_runtime_tests/browser_startup.rs"]
mod browser_startup;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[path = "module_runtime_tests/signed_app_approval.rs"]
mod signed_app_approval;

fn frame(ty: FrameType, channel: u16, epoch: u32, corr: u64, value: Value) -> Frame {
    Frame::build(
        ty,
        control_flags(),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&value).unwrap(),
    )
    .unwrap()
}

fn body(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.body).unwrap()
}

fn declaration() -> subc_protocol::config::ConfigDeclareRequest {
    settings::config_declaration(std::path::Path::new("/fixture/cerebellum.jsonc")).unwrap()
}

#[tokio::test]
async fn missing_hello_ack_op_degrades_health_without_blocking_startup() {
    let (mut reader, mut daemon) = tokio::io::duplex(4096);
    let ops = REQUIRED_DAEMON_OPS
        .iter()
        .copied()
        .filter(|op| *op != "claim.mint")
        .collect::<Vec<_>>();
    let mut capabilities = REQUIRED_DAEMON_CAPABILITIES.to_vec();
    capabilities.push(CONFIG_GATE_CAPABILITY);
    write_frame(
        &mut daemon,
        &frame(
            FrameType::HelloAck,
            0,
            0,
            1,
            json!({"negotiated_ver":PROTOCOL_VERSION,"subc_ops":ops,"subc_capabilities":capabilities}),
        ),
    )
    .await
    .unwrap();
    let ack = expect_hello_ack(&mut reader).await.unwrap();
    let missing = missing_daemon_features(&ack, true);
    let session = Session::new(ack.negotiated_ver);
    let connection_control = ConnectionControl {
        settings: Some(&session),
        missing_features: &missing,
        ..Default::default()
    };

    let mut incoming = Incoming::new(&mut reader, read_one);
    let (writer, mut sent) = mpsc::channel(8);
    let (ready, work) = tokio::sync::oneshot::channel();
    let mut waiting = VecDeque::new();
    let startup = wait_for_startup(
        &mut incoming,
        &writer,
        connection_control,
        "cerebellum",
        &mut waiting,
        async { Ok(work.await.unwrap()) },
    );
    let probe_startup = async {
        write_frame(
            &mut daemon,
            &frame(FrameType::Request, 0, 0, 2, json!({"op":"health.check"})),
        )
        .await
        .unwrap();
        let report = body(&sent.recv().await.unwrap());
        assert_eq!(report["status"], "degraded");
        assert_eq!(
            report["detail"],
            "missing daemon op: claim.mint; settings_view_missing; check `ck config status`."
        );
        ready.send("ready").unwrap();
    };
    let (startup, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(startup, probe_startup)
    })
    .await
    .unwrap();
    assert_eq!(startup.unwrap(), Some("ready"));

    session.mark_applied();
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    planes.health.stamp_heartbeat();
    assert!(offer_control(
        connection_control,
        &frame(FrameType::Request, 0, 0, 3, json!({"op":"health.check"})),
        &writer,
        "cerebellum",
        &planes,
    )
    .await
    .unwrap());
    let report = body(&sent.try_recv().unwrap());
    assert_eq!(report["status"], "degraded");
    assert_eq!(report["detail"], "missing daemon op: claim.mint");
}

#[test]
fn hello_ack_config_gate_capability_advertises_managed_settings() {
    let mut ack = ModuleHelloAckBody {
        negotiated_ver: PROTOCOL_VERSION,
        subc_ops: REQUIRED_DAEMON_OPS.iter().map(|op| (*op).into()).collect(),
        subc_capabilities: REQUIRED_DAEMON_CAPABILITIES
            .iter()
            .map(|cap| (*cap).into())
            .collect(),
        storage: None,
        machine_id: None,
        resume_token: None,
    };
    assert_eq!(
        missing_daemon_features(&ack, true),
        "missing daemon capability: config.gate"
    );
    ack.subc_capabilities.push(CONFIG_GATE_CAPABILITY.into());
    assert!(missing_daemon_features(&ack, true).is_empty());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn browser_controls_check_the_executable_only_for_own_launch() {
    let mut planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    planes.runtime_browser = Some(BrowserSurface::NotConfigured);
    let (writer, mut replies) = mpsc::channel(8);
    for (corr, args, expected) in [
        (1, json!({"action":"status"}), "no_session"),
        (2, json!({"action":"status","browser":"user"}), "ok"),
        (
            3,
            json!({"action":"close","browser_session_id":"absent"}),
            "browser_session_not_found",
        ),
        (4, json!({"action":"launch"}), "executable_missing"),
    ] {
        let request = frame(
            FrameType::Request,
            4,
            1,
            corr,
            json!({"name":"browser_use","arguments":args}),
        );
        handle_tool_request_for_test_with_planes(request, &writer, &planes)
            .await
            .unwrap();
        let reply = replies.try_recv().unwrap();
        let value = body(&reply);
        assert_eq!(reply.header.ty, FrameType::Response, "{value}");
        assert_eq!(value["outcome"], expected, "{value}");
        if corr == 2 {
            assert_eq!(value["browser"], "user");
            assert_eq!(value["connected"], false);
            assert_eq!(value["tabs"], json!([]));
        }
        if corr == 4 {
            assert_eq!(value["reason"], "Fonso browser is off. To turn it on, set Fonso browser to Automatic in Settings, then restart Browser and Computer Use with `ck module restart cerebellum`.");
        }
    }
}

#[tokio::test]
async fn settings_startup_serves_review_and_waits_for_the_effective_view() {
    fn declared_leaf_count(schema: &Value) -> usize {
        match schema.get("properties") {
            Some(properties) => properties
                .as_object()
                .unwrap()
                .values()
                .map(declared_leaf_count)
                .sum(),
            None => 1,
        }
    }

    let (mut reader, mut daemon) = tokio::io::duplex(4096);
    let mut incoming = Incoming::new(&mut reader, read_one);
    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let mut waiting = VecDeque::new();
    let work = async { Ok(session.initial(&writer, declaration()).await) };
    let server = wait_for_startup(
        &mut incoming,
        &writer,
        ConnectionControl {
            settings: Some(&session),
            ..Default::default()
        },
        "cerebellum",
        &mut waiting,
        work,
    );
    let daemon = async {
        let declare = sent.recv().await.unwrap();
        let declared = body(&declare);
        assert_eq!(declare.header.channel, 0);
        assert_eq!(declared["op"], "config.declare");
        assert_eq!(declared["user_file"], "/fixture/cerebellum.jsonc");
        write_frame(
            &mut daemon,
            &frame(
                FrameType::Response,
                0,
                0,
                declare.header.corr,
                json!({"op":"config.declare"}),
            ),
        )
        .await
        .unwrap();
        let get = sent.recv().await.unwrap();
        assert_eq!(body(&get)["op"], "config.get");
        let early_call = frame(FrameType::Request, 4, 1, 21, json!({}));
        write_frame(&mut daemon, &early_call).await.unwrap();
        let review = frame(
            FrameType::Request,
            0,
            0,
            22,
            json!({"op":"config.review","layers":[],"base_generation":0,"base":null}),
        );
        write_frame(&mut daemon, &review).await.unwrap();
        let reply = sent.recv().await.unwrap();
        assert_eq!(reply.header.corr, review.header.corr);
        assert_eq!(reply.header.ty, FrameType::Response);
        assert_eq!(
            body(&reply)["fields"].as_array().unwrap().len(),
            declared_leaf_count(&declared["schema"])
        );
        let mut view = ConfigView::new(
            12,
            json!({"computer_use":{"agent_cursor":false,"app_use":"foreground"}}),
            Default::default(),
            vec![],
            ConfigStatus::Pending,
        );
        view.attempt = Some(34);
        let reply = serde_json::to_value(ConfigGetReply::new(None, Some(view))).unwrap();
        write_frame(
            &mut daemon,
            &frame(FrameType::Response, 0, 0, get.header.corr, reply),
        )
        .await
        .unwrap();
        // Keep the transport open until startup processing observes the view.
        daemon
    };
    let (result, _daemon) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(server, daemon)
    })
    .await
    .unwrap();
    let (startup, report) = result.unwrap().unwrap();
    assert_eq!(waiting.pop_front().unwrap().header.corr, 21);
    assert!(!startup.agent_cursor);
    assert!(startup.live.approved);
    let report = report.unwrap().request;
    assert_eq!(report.generation, 12);
    assert_eq!(report.attempt, 34);
    assert!(report.result.is_ack());
}

/// A daemon can name a settings layer newer than this build. Its view decodes,
/// and nothing else about it is invalid, but it is asked for again rather than
/// applied, and it can't be the base of a review.
#[tokio::test(start_paused = true)]
async fn settings_view_from_an_unknown_layer_is_neither_applied_nor_reviewed() {
    let view = |app_use: &str, sources: Value| {
        json!({
            "generation": 3,
            "effective": {"computer_use": {"app_use": app_use}},
            "sources": sources,
            "layers": [],
            "status": "active",
        })
    };
    let newer = view("foreground", json!({"/computer_use/app_use": "household"}));
    let decoded: ConfigView = serde_json::from_value(newer.clone()).unwrap();
    assert!(settings::config_apply(&decoded).is_ok());

    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let (installed, mut updates) = tokio::sync::watch::channel(None);
    let driver = session.live(
        &writer,
        None,
        move |settings| {
            installed.send_replace(Some(settings.app_use));
        },
        || {},
    );
    let daemon = async {
        session
            .review(
                &writer,
                &frame(
                    FrameType::Request,
                    0,
                    0,
                    22,
                    json!({"op":"config.review","layers":[],"base_generation":3,"base":newer}),
                ),
                "cerebellum",
            )
            .await
            .unwrap();
        let refused = sent.recv().await.unwrap();
        assert_eq!(refused.header.ty, FrameType::Error);
        assert_eq!(body(&refused)["code"], "invalid_request");

        assert!(session.take(&frame(
            FrameType::Push,
            0,
            0,
            0,
            json!({"op":"config.changed","generation":3,"fields":["/computer_use/app_use"]})
        )));
        let known = view("background", json!({"/computer_use/app_use": "user"}));
        for active in [newer.clone(), known] {
            let get = next_settings_request(&mut sent, "config.get").await;
            answer_settings(&session, &get, json!({"op":"config.get","active":active}));
        }
        updates.changed().await.unwrap();
        assert_eq!(
            *updates.borrow(),
            Some(cerebellum_core::config::AppUse::Background)
        );
    };
    tokio::time::timeout(Duration::from_secs(120), async {
        tokio::select! { () = daemon => {}, () = driver => panic!("live watcher exited") }
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn startup_holds_four_binds_but_answers_health_after_config_get() {
    let (mut reader, mut daemon) = tokio::io::duplex(4096);
    let mut incoming = Incoming::new(&mut reader, read_one);
    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let connection_control = ConnectionControl {
        settings: Some(&session),
        ..Default::default()
    };
    let (view_received, begin_setup) = tokio::sync::oneshot::channel();
    let (finish_setup, setup_held) = tokio::sync::oneshot::channel();
    let server = async {
        let mut waiting = VecDeque::new();
        let (settings, _) = wait_for_startup(
            &mut incoming,
            &writer,
            connection_control,
            "cerebellum",
            &mut waiting,
            async {
                let initial = session.initial(&writer, declaration()).await;
                view_received.send(()).unwrap();
                setup_held.await.unwrap();
                session.mark_applied();
                Ok(initial)
            },
        )
        .await
        .unwrap()
        .expect("startup completes after setup is released");
        let config = ModuleConfig {
            connection_file_path: PathBuf::new(),
            module_id: "cerebellum".into(),
            health: settings.health,
            agent_cursor: false,
            browser: browser_choice::BrowserSettings::default(),
        };
        let planes = Planes::with_browser_config_journaling(
            Arc::new(HealthState::with_config(config.health)),
            None,
            JournalPersistence::Isolated,
        );
        serve_registered(
            incoming,
            waiting,
            writer,
            &config,
            planes,
            connection_control,
        )
        .await
        .unwrap();
    };
    let daemon = async move {
        let declare = next_settings_request(&mut sent, "config.declare").await;
        write_frame(
            &mut daemon,
            &frame(
                FrameType::Response,
                0,
                0,
                declare.header.corr,
                json!({"op":"config.declare"}),
            ),
        )
        .await
        .unwrap();
        let get = next_settings_request(&mut sent, "config.get").await;
        write_frame(
            &mut daemon,
            &frame(
                FrameType::Response,
                0,
                0,
                get.header.corr,
                settings_view(None),
            ),
        )
        .await
        .unwrap();
        begin_setup.await.unwrap();

        // All four requests are in flight before we read any response.
        for channel in 1..=4 {
            let bind = ModuleControlRequest::RouteBind {
                role_versions: None,
                call_mode: None,
                route_channel: channel,
                epoch: 1,
                target: subc_protocol::RouteTarget::ToolProvider {
                    module_id: "cerebellum".into(),
                },
                identity: subc_protocol::BindIdentity::new(
                    "startup-test",
                    format!("head-{channel}"),
                ),
                principal: Some(subc_protocol::Principal::Direct),
                consumer_capabilities: None,
                admission_facts: None,
                scope: None,
            };
            write_frame(
                &mut daemon,
                &frame(
                    FrameType::Request,
                    0,
                    0,
                    u64::from(channel),
                    serde_json::to_value(bind).unwrap(),
                ),
            )
            .await
            .unwrap();
        }
        write_frame(
            &mut daemon,
            &frame(FrameType::Request, 0, 0, 5, json!({"op":"health.check"})),
        )
        .await
        .unwrap();
        let health = sent.recv().await.unwrap();
        assert_eq!(health.header.corr, 5, "health overtakes the queued binds");
        assert_eq!(health.header.ty, FrameType::Response);
        let ModuleControlResponse::HealthCheck { status, detail, .. } =
            serde_json::from_slice(&health.body).unwrap()
        else {
            panic!("expected a typed health response");
        };
        assert_eq!(status, subc_protocol::session::HealthStatus::Degraded);
        assert_eq!(
            detail.as_deref(),
            Some("settings_view_missing; check `ck config status`.")
        );

        // Beyond the live test's two-second budget, but before startup refuses
        // early work. No real delay is needed to exercise the queue.
        tokio::time::advance(Duration::from_secs(3)).await;
        assert!(matches!(
            sent.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        finish_setup.send(()).unwrap();
        for corr in 1..=4 {
            let ack = sent.recv().await.unwrap();
            assert_eq!(ack.header.corr, corr, "startup drains binds in order");
            assert_eq!(ack.header.ty, FrameType::Response);
            assert!(matches!(
                serde_json::from_slice::<ModuleControlResponse>(&ack.body).unwrap(),
                ModuleControlResponse::RouteBindAck {}
            ));
        }
    };
    tokio::time::timeout(STARTUP_WAIT, async { tokio::join!(server, daemon) })
        .await
        .unwrap();
}

/// The next frame the module sends other than a config.get, which it repeats
/// while a startup view is owed.
async fn next_skipping_gets(sent: &mut mpsc::Receiver<Frame>) -> Frame {
    loop {
        let frame = sent.recv().await.unwrap();
        if frame.header.ty != FrameType::Request || body(&frame)["op"] != "config.get" {
            return frame;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn settings_startup_times_out_early_calls_without_falling_back() {
    let (mut reader, mut daemon) = tokio::io::duplex(4096);
    let mut incoming = Incoming::new(&mut reader, read_one);
    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let mut waiting = VecDeque::new();
    let work = async { Ok(session.initial(&writer, declaration()).await) };
    let server = wait_for_startup(
        &mut incoming,
        &writer,
        ConnectionControl {
            settings: Some(&session),
            ..Default::default()
        },
        "cerebellum",
        &mut waiting,
        work,
    );
    let daemon = async {
        let declare = sent.recv().await.unwrap();
        assert_eq!(body(&declare)["op"], "config.declare");
        write_frame(
            &mut daemon,
            &frame(
                FrameType::Response,
                0,
                0,
                declare.header.corr,
                json!({"op":"config.declare"}),
            ),
        )
        .await
        .unwrap();
        let get = sent.recv().await.unwrap();
        assert_eq!(body(&get)["op"], "config.get");
        write_frame(
            &mut daemon,
            &frame(
                FrameType::Error,
                0,
                0,
                get.header.corr,
                json!({"code":"config_gated","message":"no approved view"}),
            ),
        )
        .await
        .unwrap();
        write_frame(
            &mut daemon,
            &frame(FrameType::Request, 0, 0, 21, json!({"op":"health.check"})),
        )
        .await
        .unwrap();
        let health = next_skipping_gets(&mut sent).await;
        assert_eq!(health.header.corr, 21);
        assert_eq!(health.header.ty, FrameType::Response);
        assert_eq!(body(&health)["status"], "degraded");
        assert_eq!(
            body(&health)["detail"],
            "settings_view_missing: config_gated; check `ck config status`."
        );

        write_frame(
            &mut daemon,
            &frame(
                FrameType::Push,
                0,
                0,
                0,
                json!({"op":"config.changed","generation":0,"fields":[]}),
            ),
        )
        .await
        .unwrap();
        let get = sent.recv().await.unwrap();
        assert_eq!(body(&get)["op"], "config.get");
        // Still no fallback after queued calls time out and the module has
        // waited a full minute without a view: it keeps asking for the managed
        // view, each unanswered config.get replaced by a new one.
        tokio::time::advance(Duration::from_secs(61)).await;
        write_frame(&mut daemon, &frame(FrameType::Request, 4, 1, 22, json!({})))
            .await
            .unwrap();
        let response = next_skipping_gets(&mut sent).await;
        assert_eq!(response.header.corr, 22);
        assert_eq!(response.header.ty, FrameType::Error);
        assert_eq!(body(&response)["code"], "not_ready");
        assert!(body(&response)["message"]
            .as_str()
            .unwrap()
            .contains("ck config status"));
        write_frame(
            &mut daemon,
            &frame(FrameType::Request, 0, 0, 23, json!({"op":"health.check"})),
        )
        .await
        .unwrap();
        let health = next_skipping_gets(&mut sent).await;
        assert_eq!(health.header.corr, 23);
        assert_eq!(health.header.ty, FrameType::Response);
        assert_eq!(body(&health)["status"], "degraded");

        let view = ConfigView::new(
            0,
            json!({"computer_use":{"agent_cursor":false}}),
            Default::default(),
            vec![],
            ConfigStatus::Unstamped,
        );
        let reply = serde_json::to_value(ConfigGetReply::new(Some(view), None)).unwrap();
        // Answer the config.get outstanding now; earlier ones have timed out.
        let get = loop {
            let frame = sent.recv().await.unwrap();
            if body(&frame)["op"] == "config.get" {
                break frame;
            }
        };
        write_frame(
            &mut daemon,
            &frame(FrameType::Response, 0, 0, get.header.corr, reply),
        )
        .await
        .unwrap();
        daemon
    };
    let (result, _daemon) = tokio::time::timeout(Duration::from_secs(90), async {
        tokio::join!(server, daemon)
    })
    .await
    .unwrap();
    let (startup, _) = result.unwrap().expect("wait for the managed view");
    // The cursor defaults to shown, so this proves the delivered view applied.
    assert!(!startup.agent_cursor);
    assert!(waiting.is_empty());
}

/// A connected daemon that drops the reply to the first startup config.get
/// does not leave startup waiting for good: the read is retried, without a
/// hint or a disconnect, and the managed view it returns is installed.
#[tokio::test(start_paused = true)]
async fn settings_startup_retries_a_config_get_whose_reply_never_came() {
    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let driver = session.initial(&writer, declaration());
    let daemon = async {
        let declare = sent.recv().await.unwrap();
        assert_eq!(body(&declare)["op"], "config.declare");
        assert!(session.take(&frame(
            FrameType::Response,
            0,
            0,
            declare.header.corr,
            json!({"op":"config.declare"})
        )));
        let lost = sent.recv().await.unwrap();
        assert_eq!(body(&lost)["op"], "config.get");
        let get = sent.recv().await.unwrap();
        assert_eq!(body(&get)["op"], "config.get");
        assert_ne!(get.header.corr, lost.header.corr);
        let view = ConfigView::new(
            0,
            json!({"computer_use":{"agent_cursor":false}}),
            Default::default(),
            vec![],
            ConfigStatus::Unstamped,
        );
        let reply = serde_json::to_value(ConfigGetReply::new(Some(view), None)).unwrap();
        assert!(session.take(&frame(FrameType::Response, 0, 0, get.header.corr, reply)));
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(300), async {
        tokio::join!(driver, daemon)
    })
    .await
    .unwrap();
    let (startup, _) = result;
    // The cursor defaults to shown, so this proves the delivered view applied.
    assert!(!startup.agent_cursor);
}

#[tokio::test]
async fn settings_declare_refusal_waits_for_a_complete_view() {
    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let driver = async {
        let delivery = session.initial(&writer, declaration()).await;
        session.mark_applied();
        delivery
    };
    let daemon = async {
        let declare = sent.recv().await.unwrap();
        assert_eq!(body(&declare)["op"], "config.declare");
        assert!(session.take(&frame(
            FrameType::Error,
            0,
            0,
            declare.header.corr,
            json!({"code":"schema_invalid","message":"invalid schema"})
        )));
        assert!(session.take(&frame(
            FrameType::Push,
            0,
            0,
            0,
            json!({"op":"config.changed","generation":1,"fields":["/computer_use/app_use"]})
        )));
        let get = sent.recv().await.unwrap();
        assert_eq!(body(&get)["op"], "config.get");
        let mut health = Report::of(&HealthState::new());
        session.annotate_health(&mut health);
        let health = serde_json::to_value(health.response).unwrap();
        assert_eq!(health["status"], "degraded");
        assert_eq!(
            health["detail"],
            "settings_declaration_refused: schema_invalid; check `ck config status`."
        );
        let mut view = ConfigView::new(
            1,
            json!({"computer_use":{"app_use":"foreground","agent_cursor":false}}),
            Default::default(),
            vec![],
            ConfigStatus::Pending,
        );
        view.attempt = Some(2);
        let reply = serde_json::to_value(ConfigGetReply::new(None, Some(view))).unwrap();
        assert!(session.take(&frame(FrameType::Response, 0, 0, get.header.corr, reply)));
    };
    let ((startup, report), ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(driver, daemon)
    })
    .await
    .unwrap();
    assert!(
        !startup.agent_cursor,
        "restart-only settings must also be applied"
    );
    assert_eq!(
        startup.live,
        LiveSettings {
            app_use: cerebellum_core::config::AppUse::Foreground,
            approved: true,
            approvals: crate::settings::ApprovalSettings {
                #[cfg(takeover_timed_approval_reviewed)]
                takeover_timed: true,
                website_access: crate::website_access::WebsiteAccessMode::FullSite,
                ..Default::default()
            },
            #[cfg(permission_notice_reviewed)]
            permission_notices: true,
        }
    );
    assert!(report.unwrap().request.result.is_ack());
    let mut health = Report::of(&HealthState::new());
    session.annotate_health(&mut health);
    assert_eq!(
        serde_json::to_value(health.response).unwrap()["status"],
        "ok"
    );
}

#[tokio::test]
async fn settings_live_hint_fetches_and_applies_a_new_view_without_restart() {
    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let (installed, mut updates) = tokio::sync::watch::channel(LiveSettings::default());
    let driver = session.live(
        &writer,
        None,
        move |settings| {
            installed.send_replace(settings);
        },
        || {},
    );
    let daemon = async {
        assert!(session.take(&frame(
            FrameType::Push,
            0,
            0,
            0,
            json!({"op":"config.changed","generation":0,"fields":["/computer_use/app_use"]})
        )));
        let get = sent.recv().await.unwrap();
        assert_eq!(body(&get)["op"], "config.get");
        let view = ConfigView::new(
            0,
            json!({"computer_use":{"app_use":"foreground"}}),
            Default::default(),
            vec![],
            ConfigStatus::Unstamped,
        );
        let reply = serde_json::to_value(ConfigGetReply::new(Some(view), None)).unwrap();
        assert!(session.take(&frame(FrameType::Response, 0, 0, get.header.corr, reply)));
        updates.changed().await.unwrap();
        assert_eq!(
            *updates.borrow(),
            LiveSettings {
                app_use: cerebellum_core::config::AppUse::Foreground,
                approved: false,
                approvals: crate::settings::ApprovalSettings {
                    #[cfg(takeover_timed_approval_reviewed)]
                    takeover_timed: true,
                    website_access: crate::website_access::WebsiteAccessMode::FullSite,
                    ..Default::default()
                },
                #[cfg(permission_notice_reviewed)]
                permission_notices: true,
            }
        );
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! { () = daemon => {}, () = driver => panic!("live watcher exited") }
    })
    .await
    .unwrap();
}

/// One hint is enough: when the refresh it asked for gets no reply in time,
/// the refresh is retried without waiting for another hint, so the older
/// approved mode does not stay in effect.
#[tokio::test(start_paused = true)]
async fn settings_live_retries_a_refresh_whose_reply_never_came() {
    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    session.mark_applied();
    let (installed, mut updates) = tokio::sync::watch::channel(LiveSettings::default());
    let driver = session.live(
        &writer,
        None,
        move |settings| {
            installed.send_replace(settings);
        },
        || {},
    );
    let daemon = async {
        assert!(session.take(&frame(
            FrameType::Push,
            0,
            0,
            0,
            json!({"op":"config.changed","generation":1,"fields":["/computer_use/app_use"]})
        )));
        let lost = sent.recv().await.unwrap();
        assert_eq!(body(&lost)["op"], "config.get");
        // Never answered. No second hint is sent either.
        let get = sent.recv().await.unwrap();
        assert_eq!(body(&get)["op"], "config.get");
        assert_ne!(get.header.corr, lost.header.corr);
        let view = ConfigView::new(
            1,
            json!({"computer_use":{"app_use":"foreground"}}),
            Default::default(),
            vec![],
            ConfigStatus::Unstamped,
        );
        let reply = serde_json::to_value(ConfigGetReply::new(Some(view), None)).unwrap();
        assert!(session.take(&frame(FrameType::Response, 0, 0, get.header.corr, reply)));
        updates.changed().await.unwrap();
        assert_eq!(
            updates.borrow().app_use,
            cerebellum_core::config::AppUse::Foreground
        );
    };
    tokio::time::timeout(Duration::from_secs(120), async {
        tokio::select! { () = daemon => {}, () = driver => panic!("live watcher exited") }
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn settings_live_refreshes_before_resending_an_unanswered_apply_report() {
    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let (installed, mut updates) = tokio::sync::watch::channel(LiveSettings::default());
    let driver = session.live(
        &writer,
        None,
        move |settings| {
            installed.send_replace(settings);
        },
        || {},
    );
    let daemon = async {
        offer_settings_attempt(&session, &mut sent, 34).await;
        updates.changed().await.unwrap();
        assert_eq!(
            updates.borrow().app_use,
            cerebellum_core::config::AppUse::Foreground
        );
        let lost = next_settings_request(&mut sent, "config.applied").await;
        let original = body(&lost);
        assert_eq!(original["generation"], 12);
        assert_eq!(original["attempt"], 34);
        assert_eq!(original["result"], "ack");

        let refresh = next_settings_request(&mut sent, "config.get").await;
        answer_settings(&session, &refresh, settings_view(Some(34)));
        let resent = next_settings_request(&mut sent, "config.applied").await;
        assert_ne!(resent.header.corr, lost.header.corr);
        assert_eq!(body(&resent), original);
        assert!(
            !updates.has_changed().unwrap(),
            "do not apply the same attempt twice"
        );
        answer_settings(&session, &resent, json!({"op":"config.applied"}));
        let refresh = next_settings_request(&mut sent, "config.get").await;
        answer_settings(&session, &refresh, settings_view(None));
        updates.changed().await.unwrap();
        assert!(sent.try_recv().is_err(), "an active view needs no report");
    };
    tokio::time::timeout(Duration::from_secs(40), async {
        tokio::select! { () = daemon => {}, () = driver => panic!("live watcher exited") }
    })
    .await
    .expect("an unanswered report must prompt a fresh view without a hint");
}

fn settings_view(attempt: Option<u64>) -> Value {
    let status = if attempt.is_some() {
        ConfigStatus::Pending
    } else {
        ConfigStatus::Active
    };
    let mut view = ConfigView::new(
        12,
        json!({"computer_use":{"app_use":"foreground"}}),
        Default::default(),
        vec![],
        status,
    );
    view.attempt = attempt;
    let reply = if attempt.is_some() {
        ConfigGetReply::new(None, Some(view))
    } else {
        ConfigGetReply::new(Some(view), None)
    };
    serde_json::to_value(reply).unwrap()
}

fn answer_settings(session: &Session, request: &Frame, value: Value) {
    assert!(session.take(&frame(
        FrameType::Response,
        0,
        0,
        request.header.corr,
        value
    )));
}

async fn next_settings_request(sent: &mut mpsc::Receiver<Frame>, op: &str) -> Frame {
    let request = sent.recv().await.unwrap();
    assert_eq!(body(&request)["op"], op);
    request
}

async fn offer_settings_attempt(session: &Session, sent: &mut mpsc::Receiver<Frame>, attempt: u64) {
    assert!(session.take(&frame(
        FrameType::Push,
        0,
        0,
        0,
        json!({"op":"config.changed","generation":12,"fields":["/computer_use/app_use"]})
    )));
    let get = next_settings_request(sent, "config.get").await;
    answer_settings(session, &get, settings_view(Some(attempt)));
}

#[tokio::test(start_paused = true)]
async fn settings_live_does_not_resend_when_the_unanswered_ack_had_landed() {
    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let (installed, mut updates) = tokio::sync::watch::channel(LiveSettings::default());
    let driver = session.live(
        &writer,
        None,
        move |settings| {
            installed.send_replace(settings);
        },
        || {},
    );
    let daemon = async {
        offer_settings_attempt(&session, &mut sent, 34).await;
        updates.changed().await.unwrap();
        next_settings_request(&mut sent, "config.applied").await;
        let refresh = next_settings_request(&mut sent, "config.get").await;
        answer_settings(&session, &refresh, settings_view(None));
        updates.changed().await.unwrap();
        tokio::time::advance(Duration::from_secs(30)).await;
        assert!(
            sent.try_recv().is_err(),
            "do not resend after the view is active"
        );
    };
    tokio::time::timeout(Duration::from_secs(40), async {
        tokio::select! { () = daemon => {}, () = driver => panic!("live watcher exited") }
    })
    .await
    .expect("the refresh must discover that the ACK landed");
}

#[tokio::test(start_paused = true)]
async fn settings_live_stops_resending_after_the_delivery_window() {
    let (writer, mut sent) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let driver = session.live(&writer, None, |_| {}, || {});
    let daemon = async {
        offer_settings_attempt(&session, &mut sent, 34).await;
        let first = next_settings_request(&mut sent, "config.applied").await;
        let start = tokio::time::Instant::now();
        for earliest in [6, 8, 12, 20] {
            let refresh = next_settings_request(&mut sent, "config.get").await;
            assert!(start.elapsed() >= Duration::from_secs(earliest));
            assert!(start.elapsed() < Duration::from_secs(30));
            answer_settings(&session, &refresh, settings_view(Some(34)));
            let resent = next_settings_request(&mut sent, "config.applied").await;
            assert_eq!(body(&resent), body(&first));
            answer_settings(&session, &resent, json!({"op":"config.applied"}));
        }
        let refresh = next_settings_request(&mut sent, "config.get").await;
        assert!(start.elapsed() >= Duration::from_secs(30));
        answer_settings(&session, &refresh, settings_view(Some(35)));
        let report = next_settings_request(&mut sent, "config.applied").await;
        assert_eq!(body(&report)["attempt"], 35);
        answer_settings(&session, &report, json!({"op":"config.applied"}));
    };
    tokio::time::timeout(Duration::from_secs(40), async {
        tokio::select! { () = daemon => {}, () = driver => panic!("live watcher exited") }
    })
    .await
    .expect("the expired delivery must give way to the new attempt");
}

#[tokio::test(start_paused = true)]
async fn settings_live_drops_an_unanswered_report_on_reconnect() {
    for (attempt, disconnect) in [(34, true), (35, false)] {
        let (writer, mut sent) = mpsc::channel(8);
        let session = Session::new(PROTOCOL_VERSION);
        let driver = session.live(&writer, None, |_| {}, || {});
        let daemon = async {
            offer_settings_attempt(&session, &mut sent, attempt).await;
            let report = next_settings_request(&mut sent, "config.applied").await;
            assert_eq!(body(&report)["attempt"], attempt);
            if disconnect {
                next_settings_request(&mut sent, "config.get").await;
            } else {
                answer_settings(&session, &report, json!({"op":"config.applied"}));
            }
        };
        tokio::time::timeout(Duration::from_secs(20), async {
            tokio::select! { () = daemon => {}, () = driver => panic!("live watcher exited") }
        })
        .await
        .expect("each session owns only its own pending report");
    }
}

#[tokio::test]
#[cfg(unix)]
async fn settings_hello_manifest_matches_old_configured_hello_except_for_review_opt_in() {
    use browser_choice::{BrowserChoice, BrowserSettings, BrowserTiming};

    let contents = include_str!("../tests/fixtures/legacy-macos-settings.jsonc");
    let browser = browser_config::parse_browser_config(contents)
        .unwrap()
        .unwrap();
    let mut config = ModuleConfig {
        connection_file_path: PathBuf::from("fixture"),
        module_id: "cerebellum".into(),
        health: parse_config(contents).unwrap().health,
        agent_cursor: true,
        browser: BrowserSettings {
            timing: BrowserTiming::from_config(&browser),
            choice: BrowserChoice::Explicit(BrowserSurface::Available(browser)),
        },
    };
    let (writer, mut sent) = mpsc::channel(2);
    send_hello(&writer, &config, false, false).await.unwrap();
    let previous = sent.recv().await.unwrap();
    for browser in [config.browser.clone(), BrowserSettings::default()] {
        config.browser = browser;
        send_hello(&writer, &config, true, true).await.unwrap();
        let new = sent.recv().await.unwrap();
        let mut new = body(&new);
        assert_eq!(
            new["control_ops"].as_array_mut().unwrap().pop(),
            Some(json!("config.review"))
        );
        assert_eq!(
            serde_json::to_vec(&new).unwrap(),
            previous.body,
            "HELLO (including flat tool definitions) changed apart from config.review"
        );
    }
}
