use cerebellum_computer::platform::{
    capability_declarations, CapabilityAdvertisementContext, ImmutableReleaseInputs,
    PermissionLiveness, PermissionLivenessReport, PermissionProbeResult, PermissionService,
    StartupCapabilityProbe, VocabularyDigestInputs, COMPUTER_ACTION_VOCABULARY_SHA256,
};

fn readings(state: PermissionLiveness) -> PermissionLivenessReport {
    PermissionLivenessReport::from_results(
        [
            PermissionService::Accessibility,
            PermissionService::ScreenRecording,
            PermissionService::InputMonitoring,
            PermissionService::PostEvent,
        ]
        .into_iter()
        .map(|service| PermissionProbeResult {
            service,
            liveness: state,
            responsible_process: "ck-cerebellum".into(),
            off_main: true,
        }),
    )
}

#[test]
fn a_refusal_names_the_program_as_macos_lists_it() {
    let home = "/Users/ada/.local/share/cortexkit";
    for (program, name) in [
        (
            "apps/cerebellum/Browser and Computer Use.app/Contents/MacOS/ck-cerebellum",
            "Browser and Computer Use",
        ),
        ("bin/ck-cerebellum", "ck-cerebellum"),
        ("Contents/MacOS/ck-cerebellum", "ck-cerebellum"),
        ("Tools.app/ck-cerebellum", "ck-cerebellum"),
        ("Other.app/Contents/MacOS/ck-cerebellum", "ck-cerebellum"),
    ] {
        let program = std::path::PathBuf::from(format!("{home}/{program}"));
        assert_eq!(super::permissions::listed_name(&program), name);
    }
}

#[cfg(unix)]
#[test]
fn a_refusal_names_the_app_behind_the_installed_launch_link() {
    use std::{fs, os::unix::fs::symlink};

    let home = cortexkit_test_support::ScratchDir::new("permission-app-name");
    let bin = home.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let link = bin.join("ck-cerebellum");
    let app = "apps/cerebellum/Browser and Computer Use.app/Contents/MacOS/ck-cerebellum";
    let program = home.path().join(app);
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::write(&program, b"").unwrap();
    symlink(format!("../{app}"), &link).unwrap();

    assert_eq!(
        super::permissions::listed_name(&link),
        "Browser and Computer Use"
    );
    fs::remove_file(program).unwrap();
    assert_eq!(super::permissions::listed_name(&link), "ck-cerebellum");
}

fn context(state: PermissionLiveness) -> CapabilityAdvertisementContext {
    let pin = Some("fixture-review-v1".to_string());
    let digest = Some(COMPUTER_ACTION_VOCABULARY_SHA256.to_string());
    CapabilityAdvertisementContext {
        inputs: ImmutableReleaseInputs {
            takeover_pointer_fronting_review_revision: None,
            attendance_contract_owner: pin.clone(),
            attendance_contract_revision: pin.clone(),
            input_review_revision: pin.clone(),
            global_dispatch_review_revision: pin.clone(),
            capture_review_revision: pin.clone(),
            semantic_actuation_review_revision: pin.clone(),
            app_state_review_revision: pin.clone(),
            element_addressed_review_revision: pin.clone(),
            takeover_dispatch_review_revision: pin.clone(),
            app_use_fronting_review_revision: pin.clone(),
            windows_actuation_review_revision: pin.clone(),
            #[cfg(windows)]
            windows_app_identity_review_revision: pin.clone(),
            #[cfg(windows)]
            windows_app_state_review_revision: pin.clone(),
            #[cfg(windows)]
            windows_element_addressed_review_revision: pin.clone(),
            #[cfg(windows)]
            windows_fronting_review_revision: pin.clone(),
            #[cfg(windows)]
            windows_input_bracket_review_revision: pin.clone(),
            #[cfg(windows)]
            windows_takeover_review_revision: pin.clone(),
            release_signing_topology_revision: pin,
            vocabulary_digests: VocabularyDigestInputs {
                manifest_digest: digest.clone(),
                source_lock_digest: digest.clone(),
                computed_artifact_digest: digest,
            },
            ..Default::default()
        },
        permissions: readings(state),
        startup: StartupCapabilityProbe {
            permissions: readings(state),
            #[cfg(windows)]
            windows_elevation: cerebellum_computer::platform::WindowsElevation::Medium,
            ..Default::default()
        },
    }
}

/// Compare the tool definitions in the HELLO message the module sends the daemon,
/// including the configured browser surface. Compare serialized definitions, not
/// just action membership: descriptions and every schema property are prompt-cache
/// inputs too.
#[test]
fn permission_states_never_change_serialized_tool_definitions() {
    let browser = crate::BrowserSurface::Available(crate::BrowserConfig {
        executable_path: None,
        expected_identity: None,
        launch_handshake_deadline_ms: 100,
        termination_grace_period_ms: 100,
        browser_idle_timeout_ms: 30_000,
        browser_exit_observation_deadline_ms: 100,
        navigation_settle_deadline_ms: 100,
    });
    let definitions = |state| {
        let manifest = crate::serialize_manifest_with_computer_plane_configured(
            "cerebellum",
            &context(state),
            &browser,
        );
        let tools = manifest["provides"][0]["tools"].as_array().unwrap();
        // A missing tool is compared as absent rather than unwrapped: where no app
        // identity reader exists, `computer_use` is absent in every state, and
        // that absence must also not vary with permissions.
        ["computer_use", "browser_use"].map(|name| {
            tools
                .iter()
                .find(|tool| tool["name"] == name)
                .map(|tool| serde_json::to_vec(tool).unwrap())
        })
    };
    let live = definitions(PermissionLiveness::Live);
    assert_eq!(
        live[1].is_some(),
        crate::browser_build_admits(),
        "configured browser_use is offered exactly when the build admits it"
    );
    assert_eq!(
        live[0].is_some(),
        !crate::computer_release_evidence(&context(PermissionLiveness::Live))
            .advertised_capabilities
            .is_empty(),
        "computer_use is offered exactly when the admitted set is nonempty"
    );
    // Check platform declarations as well as the final HELLO, including rows
    // that the module does not advertise.
    let live_declarations = capability_declarations(&context(PermissionLiveness::Live), true);
    #[cfg(not(target_os = "linux"))]
    assert_eq!(
        live_declarations
            .iter()
            .filter(|row| row.advertised)
            .count(),
        12
    );
    for state in [
        PermissionLiveness::Unavailable,
        PermissionLiveness::GrantedPendingRelaunch,
        PermissionLiveness::Unresolved,
        PermissionLiveness::ProbeFailed,
    ] {
        assert_eq!(
            live,
            definitions(state),
            "flat tool definitions changed for {state:?}"
        );
        assert_eq!(
            live_declarations,
            capability_declarations(&context(state), true),
            "granular declarations changed for {state:?}"
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[tokio::test]
async fn missing_startup_input_permissions_recover_on_a_later_call() {
    use super::{permissions::CallPermissions, servable, ComputerPlane, ServeContext};
    use cerebellum_computer::{capture::InMemoryCaptureBackend, platform::TargetResolution};
    use cerebellum_core::{clock::FakeClock, journal::JournalIdentity};
    use serde_json::json;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    struct MissingTarget;
    impl crate::computer_capability::apps::TargetResolver for MissingTarget {
        fn resolve(&self, _identity: &str) -> TargetResolution {
            TargetResolution::NotRunning
        }
    }

    let result = |service, liveness| PermissionProbeResult {
        service,
        liveness,
        responsible_process: "ck-cerebellum".into(),
        off_main: true,
    };
    let startup = PermissionLivenessReport::from_results([
        result(
            PermissionService::Accessibility,
            PermissionLiveness::Unavailable,
        ),
        result(
            PermissionService::InputMonitoring,
            PermissionLiveness::Unavailable,
        ),
        result(PermissionService::PostEvent, PermissionLiveness::Live),
    ]);
    let reads = Arc::new(AtomicUsize::new(0));
    let mut plane = ComputerPlane::<InMemoryCaptureBackend>::new();
    plane.permissions = CallPermissions::fixed(startup).with_refresh("ck-cerebellum".into(), {
        let reads = reads.clone();
        move |services| {
            assert_eq!(services.len(), 2);
            assert!(services.contains(&PermissionService::Accessibility));
            assert!(services.contains(&PermissionService::InputMonitoring));
            let liveness = match reads.fetch_add(1, Ordering::SeqCst) {
                0 => PermissionLiveness::Unavailable,
                _ => PermissionLiveness::Live,
            };
            services
                .iter()
                .map(|&service| result(service, liveness))
                .collect()
        }
    });
    #[cfg(any(target_os = "macos", windows))]
    let plane = plane.with_session_lock_for_test(Some(false));
    assert_eq!(reads.load(Ordering::SeqCst), 0, "no probe at construction");

    let management = Arc::new(crate::management::ManagementPlane::new(Arc::new(
        MissingTarget,
    )));
    let clock = FakeClock::new();
    for expected in ["permission_missing", "not_running", "not_running"] {
        let reply = Box::pin(plane.serve(
            servable("computer.type").unwrap(),
            &json!({"target":"com.example.PermissionProbeNotInstalled", "text":"hello"}),
            ServeContext {
                cancel: crate::CancelHandle::for_uninterruptible_probe(),
                grantee: "project-1",
                identity: JournalIdentity {
                    witness: cerebellum_core::dispatch_witness::DispatchWitness::detached(),
                    principal: "prefrontal".into(),
                    conversation_key: "conversation-1".into(),
                    agent_project_id: "project-1".into(),
                    session_kind: cerebellum_core::identity::SessionKind::Primary,
                    origin: Default::default(),
                    computer_order: None,
                },
                management: &management,
                consent: crate::computer_grants::ConsentContext::without_carrier(
                    crate::computer_grants::GrantCaller::new(
                        "conversation-1".into(),
                        "project-1".into(),
                        false,
                    ),
                ),
                clock: &clock,
                now_ms: 10,
            },
            |_| panic!("a type request must not capture an image"),
        ))
        .await
        .unwrap();
        assert_eq!(reply["outcome"], expected, "{reply}");
    }
    assert_eq!(reads.load(Ordering::SeqCst), 2, "stop probing once live");
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod wire {
    use super::*;
    use crate::computer_capability::permissions::live_for_test;
    use crate::computer_capability::{ComputerPlane, ResultSchemaEnforcement};
    use crate::test_support::HANG_GUARD;
    use cerebellum_computer::platform::TargetResolution;
    use serde_json::{json, Value};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use subc_protocol::{Frame, FrameType};

    struct NothingRuns(Arc<AtomicUsize>);
    impl crate::computer_capability::apps::TargetResolver for NothingRuns {
        fn resolve(&self, _bundle_identity: &str) -> TargetResolution {
            self.0.fetch_add(1, Ordering::SeqCst);
            TargetResolution::NotRunning
        }
    }

    async fn call(name: &str, action: &str, report: PermissionLivenessReport) -> (Value, usize) {
        let (reply, lookups, _) = call_on(name, action, report, |_, _| {}).await;
        (reply, lookups)
    }

    type Connection = (
        tokio::sync::mpsc::Sender<Frame>,
        tokio::sync::mpsc::Receiver<Frame>,
    );

    /// Also returns the connection, for what the module sends after its reply.
    async fn call_on(
        name: &str,
        action: &str,
        report: PermissionLivenessReport,
        prepare: impl FnOnce(&mut crate::Planes, &tokio::sync::mpsc::Sender<Frame>),
    ) -> (Value, usize, Connection) {
        let mut planes = crate::Planes::with_browser_config_journaling(
            Arc::new(cerebellum_core::health::HealthState::default()),
            None,
            crate::JournalPersistence::Isolated,
        );
        let lookups = Arc::new(AtomicUsize::new(0));
        planes.management = Arc::new(crate::management::ManagementPlane::new(Arc::new(
            NothingRuns(lookups.clone()),
        )));
        planes.computer = {
            let plane = ComputerPlane::with_synthetic_driver_and_result_schema_enforcement(
                ResultSchemaEnforcement::Withhold,
                || panic!("permission refusal must not construct a dispatch driver"),
            )
            .with_permission_liveness(report)
            .with_session_lock_for_test(Some(false));
            #[cfg(target_os = "windows")]
            let plane = plane.with_wire_dispatch_for_test();
            Ok(Arc::new(plane))
        };
        // Missing-permission calls must be advertised before they can return a
        // permission refusal. Build the admitted set with the production
        // advertisement function rather than installing a test-only list.
        planes.computer_admitted = Arc::new(
            crate::computer_release_evidence(&context(PermissionLiveness::Unavailable))
                .gate_admitted_capabilities
                .into_iter()
                .collect(),
        );
        assert!(
            planes
                .computer_admitted
                .contains(&format!("computer.{action}")),
            "the fixture's reviews must admit computer.{action}"
        );
        planes.routes.insert(
            7,
            1,
            crate::AcceptedBindFacts::from_bind(
                &subc_protocol::BindIdentity::new("test", "session".to_string()),
                crate::session_caller_principal_for_test(),
                Some(
                    &json!({"agentProjectId":"test-project", "sessionKind":"primary",
                "effectiveCapabilityScope":["*"]}),
                ),
                Some(&["elicitation".to_string()]),
                &subc_protocol::RouteTarget::ToolProvider {
                    module_id: "cerebellum".into(),
                },
            ),
        );
        let mut arguments = json!({"target":"com.example.PermissionProbeNotInstalled"});
        match action {
            "type" => arguments["text"] = json!("hello"),
            "keys" => arguments["keys"] = json!(["s"]),
            "press_element" => arguments = json!({"element_id":"e1"}),
            "press_point" => arguments = json!({"image_id":"i1", "x":1, "y":1}),
            "write_text" => {
                arguments = json!({"element_id":"e1", "text":"hello", "write_mode":"replace_value"})
            }
            "takeover_move" => arguments = json!({"image_id":"i1", "to":{"x":1,"y":1}}),
            "takeover_drag" => {
                arguments = json!({"image_id":"i1", "from":{"x":1,"y":1}, "to":{"x":2,"y":2}})
            }
            "takeover_scroll" => {
                arguments["axis"] = json!("vertical");
                arguments["amount_lines"] = json!(1);
            }
            _ => {}
        }
        if name == "computer_use" {
            arguments["action"] = json!(action);
        }
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        prepare(&mut planes, &tx);
        crate::handle_frame(
            Frame::build(
                FrameType::Request,
                subc_protocol::Flags::new(false, subc_protocol::Priority::Interactive, true),
                7,
                1,
                42,
                serde_json::to_vec(&json!({"name":name, "arguments":arguments})).unwrap(),
            )
            .unwrap(),
            &tx,
            &planes,
        )
        .await
        .unwrap();
        let frame = tokio::time::timeout(HANG_GUARD, rx.recv())
            .await
            .expect("permission admission must answer without waiting for consent")
            .unwrap();
        assert_eq!(
            frame.header.ty,
            FrameType::Response,
            "a refusal must not ask consent: {}",
            String::from_utf8_lossy(&frame.body)
        );
        let reply = serde_json::from_slice(&frame.body).unwrap();
        (reply, lookups.load(Ordering::SeqCst), (tx, rx))
    }

    async fn assert_refuses(
        action: &str,
        report: PermissionLivenessReport,
        permission: &str,
        state: PermissionLiveness,
    ) {
        for name in ["computer_use".to_string(), format!("computer.{action}")] {
            let (reply, lookups) = call(&name, action, report.clone()).await;
            assert_eq!(reply["outcome"], "permission_missing", "{name}: {reply}");
            assert_eq!(
                reply["detail"],
                json!({"permission":permission,"state":state}),
                "{reply}"
            );
            assert_eq!(
                lookups, 0,
                "permission must be checked before target lookup"
            );
            let remedy = reply["remedy"].as_str().unwrap();
            if state == PermissionLiveness::GrantedPendingRelaunch {
                assert!(
                    crate::computer_capability::setup_observation(
                        cerebellum_computer::capability::ComputerCapability::Type,
                        &reply,
                    )
                    .is_none(),
                    "a pending restart must not ask the person to grant access again"
                );
                #[cfg(target_os = "macos")]
                assert_eq!(remedy, "You have already allowed this. Browser and Computer Use has to restart before it can use it. Tell the person and don't repeat the action until it restarts.");
                #[cfg(not(target_os = "macos"))]
                assert_eq!(
                    remedy,
                    "Restart Browser and Computer Use with `ck module restart cerebellum` to use the permission that it already has."
                );
            } else {
                #[cfg(target_os = "windows")]
                assert_eq!(remedy, "On Windows, run Browser and Computer Use and the app without administrator rights in the same desktop session, then restart Browser and Computer Use with `ck module restart cerebellum`. If the app still can't be used, tell the person");
                #[cfg(target_os = "macos")]
                {
                    let label = match permission {
                        "accessibility" => {
                            crate::computer_capability::permissions::running_accessibility_pane_name(
                            )
                        }
                        "input_monitoring" => "Input Monitoring",
                        "screen_recording" => "Screen Recording",
                        _ => panic!("unknown permission {permission}"),
                    };
                    let how = if permission == "accessibility"
                        && cerebellum_macos::macos_version().unwrap() >= (27, 3)
                    {
                        format!("In System Settings > Privacy & Security > {label}, press +, choose ck-cerebellum, and then \"Override System Protections\" (\"Choose Apps\" isn't enough). Then try again.")
                    } else {
                        format!("Turn on ck-cerebellum in System Settings > Privacy & Security > {label}, then try again.")
                    };
                    assert_eq!(remedy, format!("{how} If the permission is still unavailable, restart Browser and Computer Use with `ck module restart cerebellum`."));
                }
            }
            if action == "type" || action == "keys" {
                assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
            }
        }
    }

    #[tokio::test]
    async fn permission_missing_type_is_refused_before_lookup_or_consent() {
        assert_refuses(
            "type",
            readings(PermissionLiveness::Unavailable),
            "accessibility",
            PermissionLiveness::Unavailable,
        )
        .await;
        let (reply, lookups) = call("computer_use", "type", live_for_test()).await;
        assert_eq!(
            reply["outcome"], "not_running",
            "the live control must reach lookup: {reply}"
        );
        // The check for an application no agent may use resolves the
        // target once before the action's own lookup does.
        assert_eq!(lookups, 2);
    }

    /// On a Mac where nothing is allowed yet, the first page named is the one that
    /// brings Input Monitoring with it.
    #[tokio::test]
    async fn without_any_permission_every_input_names_the_control_permission() {
        for action in [
            "type",
            "keys",
            "press_element",
            "press_point",
            "write_text",
            "takeover_move",
            #[cfg(target_os = "macos")]
            "takeover_drag",
            "takeover_scroll",
        ] {
            assert_refuses(
                action,
                readings(PermissionLiveness::Unavailable),
                "accessibility",
                PermissionLiveness::Unavailable,
            )
            .await;
        }
        // Windows withholds button-down gestures before the permission check,
        // even in a build that offers pointer movement and scrolling.
        #[cfg(windows)]
        for action in ["computer.takeover_click", "computer.takeover_drag"] {
            let context = context(PermissionLiveness::Unavailable);
            assert_eq!(
                crate::windows_desktop::blocked(&context, action),
                Some(crate::windows_desktop::BUTTON_RECOVERY_UNMEASURED)
            );
            assert!(!crate::computer_release_evidence(&context)
                .gate_admitted_capabilities
                .iter()
                .any(|id| id == action));
        }
    }

    #[tokio::test]
    async fn permission_pending_relaunch_is_not_live() {
        assert_refuses(
            "type",
            readings(PermissionLiveness::GrantedPendingRelaunch),
            "accessibility",
            PermissionLiveness::GrantedPendingRelaunch,
        )
        .await;
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_permission_that_only_needs_a_restart_gets_it_after_the_refusal() {
        let (reply, _, (_writer, mut wire)) = call_on(
            "computer_use",
            "type",
            readings(PermissionLiveness::GrantedPendingRelaunch),
            crate::permission_setup::planned_restart::tests::connect_to_a_service,
        )
        .await;
        assert_eq!(reply["outcome"], "permission_missing", "{reply}");
        assert_eq!(
            reply["remedy"],
            "You have already allowed this. Browser and Computer Use restarts now. Try again in ten seconds."
        );
        let asked = tokio::time::timeout(HANG_GUARD, wire.recv())
            .await
            .expect("a request for a restart")
            .unwrap();
        assert_eq!(asked.header.channel, 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&asked.body).unwrap(),
            json!({"op":"module.restart_self", "reason":"os_permission_granted"})
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn permission_requirements_refuse_each_advertised_row_over_the_wire() {
        for action in [
            "read_state",
            "press_element",
            "press_point",
            "write_text",
            "keys",
            "takeover_move",
            "takeover_drag",
            "takeover_scroll",
        ] {
            let capability = format!("computer.{action}");
            let mut services =
                cerebellum_computer::platform::vocabulary::required_permission_services(
                    &capability,
                )
                .unwrap();
            if matches!(action, "takeover_move" | "takeover_drag") {
                services.push(PermissionService::Accessibility);
            }
            for missing in services {
                for state in [
                    PermissionLiveness::Unavailable,
                    PermissionLiveness::Unresolved,
                    PermissionLiveness::ProbeFailed,
                    PermissionLiveness::GrantedPendingRelaunch,
                ] {
                    let report = PermissionLivenessReport::from_results(
                        [
                            PermissionService::Accessibility,
                            PermissionService::ScreenRecording,
                            PermissionService::InputMonitoring,
                            PermissionService::PostEvent,
                        ]
                        .into_iter()
                        .map(|service| PermissionProbeResult {
                            service,
                            liveness: if service == missing {
                                state
                            } else {
                                PermissionLiveness::Live
                            },
                            responsible_process: "ck-cerebellum".into(),
                            off_main: true,
                        }),
                    );
                    let permission = if missing == PermissionService::InputMonitoring {
                        "input_monitoring"
                    } else {
                        "accessibility"
                    };
                    assert_refuses(action, report, permission, state).await;
                }
            }
        }
        // For computer.type, deny PostEvent and InputMonitoring independently
        // while Accessibility stays live. Neither permission can be assumed
        // from the Accessibility grant.
        for missing in [
            PermissionService::PostEvent,
            PermissionService::InputMonitoring,
        ] {
            let report = PermissionLivenessReport::from_results(
                [
                    PermissionService::Accessibility,
                    PermissionService::PostEvent,
                    PermissionService::InputMonitoring,
                ]
                .into_iter()
                .map(|service| PermissionProbeResult {
                    service,
                    liveness: if service == missing {
                        PermissionLiveness::Unavailable
                    } else {
                        PermissionLiveness::Live
                    },
                    responsible_process: "ck-cerebellum".into(),
                    off_main: true,
                }),
            );
            assert_refuses(
                "type",
                report,
                if missing == PermissionService::PostEvent {
                    "accessibility"
                } else {
                    "input_monitoring"
                },
                PermissionLiveness::Unavailable,
            )
            .await;
        }
    }
}

/// A new platform row must not disappear in the module's second, explicit
/// release gate table. Test on every host without borrowing its TCC readings.
#[cfg(not(target_os = "linux"))]
#[test]
fn every_advertised_platform_row_is_admitted_by_the_module_release_gate() {
    let context = context(PermissionLiveness::Live);
    let outcomes = crate::computer_gate_outcomes(&context);
    let advertised: Vec<_> = capability_declarations(&context, true)
        .into_iter()
        .filter(|row| row.advertised)
        .collect();
    assert_eq!(
        advertised.len(),
        12,
        "the all-bound fixture must exercise every vocabulary row"
    );
    let missing: Vec<_> = advertised
        .iter()
        .filter(|row| !crate::declaration_gate_passes(row, &outcomes))
        .map(|row| row.capability_id.as_str())
        .collect();
    assert!(
        missing.is_empty(),
        "platform-advertised capabilities missing a module release-gate arm: {missing:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_reviews_admit_only_their_rows_independent_of_startup_readings() {
    use cerebellum_computer::platform::LinuxReleaseInputs;
    let fixture = context(PermissionLiveness::Live);
    let reviewed = |mask: u32| {
        let bound = |key: u32| ((mask & (1_u32 << key)) != 0_u32).then(|| "fixture".to_owned());
        LinuxReleaseInputs {
            app_identity: bound(0),
            semantic: bound(1),
            launch: bound(2),
            x11_capture: bound(3),
            x11_fronting: bound(4),
            x11_takeover: bound(5),
        }
    };
    for mask in 0..64 {
        let mut fixture = fixture.clone();
        fixture.inputs.linux = reviewed(mask);
        let mut expected = Vec::new();
        if mask & 3 == 3 {
            expected.extend([
                "read_state",
                "wait",
                "list_apps",
                "press_element",
                "write_text",
            ]);
            if mask & 16 != 0 {
                expected.extend(["type", "keys"]);
            }
            if mask & 40 == 40 {
                expected.extend(["takeover_move", "takeover_drag", "takeover_scroll"]);
                if mask & 16 != 0 {
                    expected.push("takeover_click");
                }
            }
        }
        if mask & 5 == 5 {
            expected.push("open_app");
        }
        if mask == 63 {
            for field in [
                "attendance_contract_owner",
                "attendance_contract_revision",
                "release_signing_topology_revision",
                "source_lock_digest",
            ] {
                let mut missing = fixture.clone();
                let mut expected = expected.clone();
                match field {
                    "attendance_contract_owner" => missing.inputs.attendance_contract_owner = None,
                    "attendance_contract_revision" => {
                        missing.inputs.attendance_contract_revision = None
                    }
                    "release_signing_topology_revision" => {
                        missing.inputs.release_signing_topology_revision = None
                    }
                    _ => {
                        missing.inputs.vocabulary_digests.source_lock_digest =
                            Some("mismatched".into())
                    }
                }
                if field.starts_with("attendance") {
                    expected.retain(|row| !["type", "keys"].contains(row));
                } else {
                    expected.clear();
                }
                assert_linux_advertisement(&missing, &expected);
            }
        }
        assert_linux_advertisement(&fixture, &expected);
        let before = crate::build_manifest_with_computer_plane("fixture", &fixture);
        fixture.permissions = PermissionLivenessReport::default();
        fixture.startup.permissions = PermissionLivenessReport::default();
        assert_eq!(
            serde_json::to_vec(&before).unwrap(),
            serde_json::to_vec(&crate::build_manifest_with_computer_plane(
                "fixture", &fixture
            ))
            .unwrap()
        );
    }
}

#[cfg(target_os = "linux")]
fn assert_linux_advertisement(context: &CapabilityAdvertisementContext, expected: &[&str]) {
    use std::collections::BTreeSet;
    let expected = expected
        .iter()
        .map(|name| format!("computer.{name}"))
        .collect::<BTreeSet<_>>();
    let evidence = crate::computer_release_evidence(context);
    assert_eq!(
        evidence
            .advertised_capabilities
            .into_iter()
            .collect::<BTreeSet<_>>(),
        expected
    );
    assert_eq!(
        evidence
            .gate_admitted_capabilities
            .into_iter()
            .collect::<BTreeSet<_>>(),
        expected
    );
    let manifest = crate::build_manifest_with_computer_plane("fixture", context);
    let subc_protocol::manifest::ProviderRole::ToolProvider { tools, .. } = &manifest.provides[0]
    else {
        panic!("no tools in manifest");
    };
    assert_eq!(
        tools.iter().any(|tool| tool.name == "computer_use"),
        !expected.is_empty()
    );
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool.name.starts_with("computer."))
            .map(|tool| tool.name.clone())
            .collect::<BTreeSet<_>>(),
        expected
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_down_gesture_measurement_does_not_require_fronting_for_drag() {
    use cerebellum_computer::{
        capability::ComputerCapability::*, platform::LinuxReleaseInputs as Keys,
    };
    let bound = |gate: &str| gate != Keys::FRONTING;
    for row in [TakeoverMove, TakeoverScroll] {
        assert!(Keys::row_reviewed(row, bound, false));
    }
    assert!(!Keys::row_reviewed(TakeoverDrag, bound, false));
    assert!(Keys::row_reviewed(TakeoverDrag, bound, true));
    assert!(!Keys::row_reviewed(TakeoverClick, bound, true));
    assert!(Keys::row_reviewed(TakeoverClick, |_| true, true));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_unmeasured_down_gestures_are_withheld_even_with_all_reviews_bound() {
    use cerebellum_computer::{
        capability::ComputerCapability::*, platform::LinuxReleaseInputs as Keys,
    };
    let all_reviews_bound = |_: &str| true;
    for row in [TakeoverClick, TakeoverDrag] {
        assert!(!Keys::row_reviewed(row, all_reviews_bound, false));
        assert!(Keys::row_reviewed(row, all_reviews_bound, true));
    }
}

mod accessibility_pane {
    use crate::computer_capability::permissions::{
        accessibility_pane_name, accessibility_regrant_remedy,
    };

    #[test]
    fn a_missing_permission_names_the_program_and_its_pane() {
        assert_eq!(
            crate::computer_capability::permissions::turn_on_in_settings(
                "Browser and Computer Use",
                accessibility_pane_name(Some((27, 0)))
            ),
            "Turn on Browser and Computer Use in System Settings > Privacy & Security > Device Control and Data Access, then try again."
        );
    }

    #[test]
    fn from_macos_27_3_on_the_person_is_told_which_of_the_two_buttons_is_right() {
        use crate::computer_capability::permissions::{allow_every_app, has_single_app_choice};
        assert_eq!(
            allow_every_app(
                "Browser and Computer Use",
                accessibility_pane_name(Some((27, 3)))
            ),
            "In System Settings > Privacy & Security > System & App Protection Override, press +, \
             choose Browser and Computer Use, and then \"Override System Protections\" (\"Choose \
             Apps\" isn't enough). Then try again."
        );
        assert!(!has_single_app_choice(Some((26, 4))));
        assert!(!has_single_app_choice(Some((27, 2))));
        assert!(has_single_app_choice(Some((27, 3))));
        assert!(has_single_app_choice(Some((28, 0))));
        assert!(!has_single_app_choice(None));
    }

    #[test]
    fn the_accessibility_pane_has_the_name_of_the_running_macos() {
        for (macos, name) in [
            ((15, 7), "Accessibility"),
            ((26, 4), "Accessibility"),
            ((27, 0), "Device Control and Data Access"),
            ((27, 2), "Device Control and Data Access"),
            ((27, 3), "System & App Protection Override"),
            ((27, 10), "System & App Protection Override"),
            ((28, 0), "System & App Protection Override"),
        ] {
            assert_eq!(accessibility_pane_name(Some(macos)), name, "{macos:?}");
        }
    }

    #[test]
    fn an_unread_version_names_every_pane() {
        assert_eq!(
            accessibility_pane_name(None),
            "System & App Protection Override (Device Control and Data Access before macOS 27.3, \
             Accessibility before macOS 27)"
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_platforms_keep_the_accessibility_wording() {
        assert_eq!(
            crate::computer_capability::permissions::running_accessibility_pane_name(),
            "Accessibility"
        );
    }

    #[test]
    fn the_macos_regrant_remedy_names_the_running_pane() {
        assert_eq!(
            accessibility_regrant_remedy("macos", Some((26, 0))),
            "On macOS, this module may not read other applications' accessibility trees; the \
             Accessibility permission must be granted to it again"
        );
        assert_eq!(
            accessibility_regrant_remedy("macos", Some((27, 1))),
            "On macOS, this module may not read other applications' accessibility trees; the \
             Device Control and Data Access permission must be granted to it again"
        );
    }

    #[test]
    fn the_macos_regrant_remedy_without_a_version_names_every_pane() {
        assert_eq!(
            accessibility_regrant_remedy("macos", None),
            "On macOS, this module may not read other applications' accessibility trees; grant \
             it access again in System & App Protection Override (Device Control and Data \
             Access before macOS 27.3, Accessibility before macOS 27)"
        );
    }

    #[test]
    fn the_windows_regrant_remedy_is_the_windows_permission_remedy() {
        assert_eq!(
            accessibility_regrant_remedy("windows", None),
            "On Windows, run Browser and Computer Use and the app without administrator rights in \
             the same desktop session, then restart Browser and Computer Use with \
             `ck module restart cerebellum`. If the app still can't be used, tell the person"
        );
    }

    #[test]
    fn the_linux_regrant_remedy_names_no_other_platform() {
        let remedy = accessibility_regrant_remedy("linux", None);
        assert_eq!(
            remedy,
            "this module may not read other applications' accessibility trees; restore that \
             access in the desktop session, then read again"
        );
        assert!(!remedy.contains("macOS") && !remedy.contains("Windows"));
    }
}
