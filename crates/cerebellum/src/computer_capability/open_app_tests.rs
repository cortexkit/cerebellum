//! Real tool frames over a scripted desk: no OS launch or permission request.

#![cfg(any(target_os = "macos", target_os = "windows"))]

use super::*;
use cerebellum_computer::app_state::source::{InstalledApp, OpenAppError};
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::activity::{ActivityLog, Code, Place, Who};
use std::time::Duration;
use subc_protocol::{Flags, Frame, FrameType, Priority, PROTOCOL_VERSION};

#[allow(dead_code)]
mod support {
    use crate as cerebellum;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/it/support/computer.rs"
    ));
}

#[cfg(target_os = "macos")]
mod reopen;

fn installed(name: &str, bundle: &str) -> InstalledApp {
    InstalledApp {
        name: name.into(),
        bundle_identity: bundle.into(),
        path: std::path::PathBuf::from(format!("/Applications/{name}.app")),
        version: None,
        build_version: None,
        #[cfg(windows)]
        windows_entry: None,
    }
}

fn rig() -> (crate::Planes, support::Desk, ActivityLog) {
    rig_with_lock(false)
}

fn rig_with_lock(locked: bool) -> (crate::Planes, support::Desk, ActivityLog) {
    rig_with_history(locked, crate::open_app_history::LaunchHistory::in_memory())
}

fn rig_with_history(
    locked: bool,
    history: crate::open_app_history::LaunchHistory,
) -> (crate::Planes, support::Desk, ActivityLog) {
    let activity = ActivityLog::in_memory();
    let (planes, desk) = rig_configured(locked, history, activity.clone());
    (planes, desk, activity)
}

fn rig_configured(
    locked: bool,
    history: crate::open_app_history::LaunchHistory,
    activity: ActivityLog,
) -> (crate::Planes, support::Desk) {
    let mut planes = crate::Planes::with_browser_config_journaling(
        Arc::new(cerebellum_core::health::HealthState::default()),
        None,
        crate::JournalPersistence::Isolated,
    );
    let desk = support::Desk::new(Vec::new());
    desk.state().installed.apps = vec![installed("Safari", "com.apple.Safari")];
    planes.management = Arc::new(crate::management::ManagementPlane::new(Arc::new(
        support::Fixed(cerebellum_computer::platform::TargetResolution::NotRunning),
    )));
    let plane = ComputerPlane::with_synthetic_driver_and_result_schema_enforcement(
        ResultSchemaEnforcement::Withhold,
        NativeComputerPlatformDriver::default,
    )
    .with_launch_history(history)
    .with_activity(activity)
    .with_session_lock_for_test(Some(locked))
    .with_app_state_source(desk.source());
    #[cfg(target_os = "windows")]
    let plane = plane.with_wire_dispatch_for_test();
    planes.computer = Ok(Arc::new(plane));
    // Permissions deliberately absent: inventory, LaunchServices and public
    // window metadata require none and must not ask the OS to grant anything.
    planes.computer_admitted = Arc::new(
        [
            "computer.open_app".to_string(),
            "computer.list_apps".to_string(),
        ]
        .into(),
    );
    planes.routes.insert(9,3,crate::AcceptedBindFacts::from_bind(&subc_protocol::BindIdentity::new("test", "test-session"),crate::session_caller_principal_for_test(),Some(&json!({"agentProjectId":"test-project","sessionKind":"primary","effectiveCapabilityScope":["*"]})),Some(&["elicitation".into()]),&subc_protocol::RouteTarget::ToolProvider { module_id:"cerebellum".into() }));
    let planes = crate::computer_grants_wire_tests::install_cards(planes, 9, 3);
    (planes, desk)
}

async fn wire(planes: &crate::Planes, action: &str, arguments: Value) -> (Value, usize) {
    wire_with_decision(planes, action, arguments, "allow_30m").await
}

async fn flush_history(planes: &crate::Planes) {
    planes
        .computer
        .as_ref()
        .unwrap()
        .launch_history
        .flush_for_test()
        .await;
}

async fn wire_with_decision(
    planes: &crate::Planes,
    action: &str,
    arguments: Value,
    decision: &str,
) -> (Value, usize) {
    let mut arguments = arguments;
    arguments["action"] = json!(action);
    let request = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        9,
        3,
        71,
        serde_json::to_vec(&json!({"name":"computer_use","arguments":arguments})).unwrap(),
    )
    .unwrap();
    // list_apps accepts no target, including null.
    let request = if action == "list_apps" {
        Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            9,
            3,
            71,
            serde_json::to_vec(&json!({"name":"computer_use","arguments":{"action":action}}))
                .unwrap(),
        )
        .unwrap()
    } else {
        request
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame_for_test(request, &tx, planes)
        .await
        .unwrap();
    let mut questions = 0;
    loop {
        let service = planes.consent_test.as_ref().unwrap();
        tokio::select! {
            question = service.card(9, 3) => {
                questions += 1;
                let value: Value = serde_json::from_slice(&question.body).unwrap();
                assert!(value.to_string().contains("app"), "{value}");
                assert!(service.answer(question.header.corr, crate::cingulate_client::ScriptedAnswer::Answered(json!({"decision":decision}))));
            }
            frame = rx.recv() => {
                let frame = frame.unwrap();
                let value: Value = serde_json::from_slice(&frame.body).unwrap();
                assert_eq!(frame.header.ty, FrameType::Response, "{value}");
                return (value, questions);
            }
        }
    }
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn scripted_inventory_serves_without_a_native_app_identity_reader() {
    let (planes, _, _) = rig();
    let (reply, questions) = wire(&planes, "list_apps", json!({})).await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(questions, 0);
}

#[cfg(windows)]
#[tokio::test]
async fn windows_launch_elevation_required_survives_wire_validation() {
    let (planes, desk, _) = rig();
    desk.state().open_error = Some(OpenAppError::ElevationRequired);
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(questions, 1);
    assert_eq!(reply["outcome"], "launch_failed", "{reply}");
    assert_eq!(reply["detail"]["reason"], "target_elevated", "{reply}");
    assert_eq!(
        reply["remedy"],
        "This app needs administrator rights, so it wasn't started. Repeating the call won't help. Ask the person to open it."
    );
    assert!(reply.get("pid").is_none(), "{reply}");
}

#[cfg(windows)]
#[tokio::test]
async fn windows_launch_identity_mismatch_survives_wire_validation() {
    let (planes, desk, _) = rig();
    desk.state().open_error = Some(OpenAppError::IdentityMismatch);
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(questions, 1);
    assert_eq!(reply["outcome"], "launch_failed", "{reply}");
    assert_eq!(
        reply["detail"]["reason"], "identity_indeterminate",
        "{reply}"
    );
    assert_eq!(reply["remedy"], "It couldn't be confirmed that the app that started is the approved one. Call list_apps to see what runs before you open it again.");
    assert!(reply.get("pid").is_none(), "{reply}");
}

#[cfg(windows)]
#[tokio::test]
async fn windows_launch_worker_cancel_and_unknown_resume_survive_wire_validation() {
    for (error, outcome, dispatched) in [
        (OpenAppError::StoppedBeforeResume, "cancelled", false),
        (
            OpenAppError::ResumeOutcomeUnknown,
            "dispatch_outcome_unknown",
            true,
        ),
    ] {
        let (planes, desk, _) = rig();
        desk.state().open_error = Some(error);
        let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
        assert_eq!(questions, 1);
        assert_eq!(reply["outcome"], outcome, "{reply}");
        assert_eq!(reply["detail"]["dispatched"], dispatched, "{reply}");
        assert!(reply.get("pid").is_none(), "{reply}");
    }
}

#[tokio::test]
async fn open_app_refuses_unregistered_and_forbidden_schemes_by_name() {
    let (planes, desk, _) = rig();
    desk.state().url_schemes = vec![
        "x-apple.systempreferences".into(),
        "file".into(),
        "https".into(),
        "http".into(),
    ];
    for scheme in ["unregistered", "file", "http", "https"] {
        let (reply, questions) = wire(
            &planes,
            "open_app",
            json!({"target":"Safari", "url":format!("{scheme}:synthetic-page")}),
        )
        .await;
        assert_eq!(reply["outcome"], "url_scheme_refused", "{reply}");
        assert_eq!(reply["scheme"], scheme);
        assert!(reply["remedy"].as_str().unwrap().contains(scheme));
        assert!(reply["remedy"].as_str().unwrap().starts_with("On macOS, "));
        assert_eq!(questions, 0);
    }
    assert!(desk.state().opens.is_empty());
}

#[tokio::test]
async fn open_app_registered_page_keeps_consent_signer_and_no_activation() {
    let (planes, desk, _) = rig();
    desk.state().url_schemes = vec!["x-apple.systempreferences".into()];
    let url = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari", "url":url})).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(questions, 1);
    assert_eq!(desk.state().opened_urls, [url]);
    assert!(!desk.state().opens[0].activates);
    desk.state().signature.as_mut().unwrap().ad_hoc = true;
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari", "url":url})).await;
    assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
    assert_eq!(questions, 0);
    assert_eq!(desk.state().opened_urls.len(), 1);
}

#[tokio::test]
async fn open_app_first_use_asks_and_granted_launch_does_not_activate() {
    let (planes, desk, _) = rig();
    let (first, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(questions, 1);
    assert_eq!(first["outcome"], "launched", "{first}");
    assert_eq!(first["installed_list"], "complete");
    let (second, questions) = wire(&planes, "open_app", json!({"target":"com.apple.Safari"})).await;
    assert_eq!(questions, 0);
    assert_eq!(second["outcome"], "launched", "{second}");
    let state = desk.state();
    assert_eq!(state.opens.len(), 2);
    assert!(state.opens.iter().all(|bounds| !bounds.activates));
    assert_eq!(state.opens[0].process_timeout, Duration::from_secs(30));
    assert_eq!(state.opens[0].window_timeout, Duration::from_secs(10));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn open_app_asks_for_a_terminal_despite_a_lasting_yes() {
    use crate::agent_grants::{AgentGrant, GrantHolder, GrantSubject};

    const TERMINAL: &str = "com.mitchellh.ghostty";
    let (planes, desk, _) = rig();
    desk.state()
        .installed
        .apps
        .push(installed("Ghostty", TERMINAL));
    let store = planes.management.agent_grants();
    let now = store.now_ms();
    let requirement = desk
        .state()
        .signature
        .as_ref()
        .unwrap()
        .designated_requirement
        .clone();
    for subject in [
        GrantSubject::WholeComputer,
        GrantSubject::App(TERMINAL.into()),
    ] {
        store
            .upsert(
                AgentGrant {
                    id: String::new(),
                    holder: GrantHolder::Head {
                        agent_id: "test-project".into(),
                    },
                    subject,
                    browser_target: None,
                    machine_uuid: store.machine_uuid().unwrap().into(),
                    granted_at_ms: now,
                    expires_at_ms: None,
                    card_ref: Some("card".into()),
                    max_level: 4,
                    hazards: vec![],
                    team_id: None,
                    designated_requirement: requirement.clone(),
                },
                now,
            )
            .unwrap();
    }
    for (target, asked) in [("Safari", 0), ("Ghostty", 1), ("Ghostty", 0)] {
        let (reply, questions) = wire(&planes, "open_app", json!({"target":target})).await;
        assert_eq!(questions, asked, "{target}: {reply}");
        assert_eq!(reply["outcome"], "launched", "{target}: {reply}");
    }
}

#[tokio::test]
async fn open_app_unsigned_and_ad_hoc_bundles_refuse_before_consent() {
    let (planes, desk, _) = rig();
    for ad_hoc in [false, true] {
        {
            let mut state = desk.state();
            let signature = state.signature.as_mut().unwrap();
            signature.signed = ad_hoc;
            signature.ad_hoc = ad_hoc;
        }
        let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
        assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
        assert_eq!(reply["detail"]["reason"], "app_identity_unreadable");
        #[cfg(target_os = "windows")]
        assert_eq!(reply["remedy"], "On Windows, open_app requires an installed app with a verified publisher and program identity");
        #[cfg(target_os = "macos")]
        assert_eq!(reply["remedy"], "On macOS, the installed application must carry a valid, non-ad-hoc signature before it can be launched");
        assert_eq!(questions, 0);
        assert!(desk.state().opens.is_empty());
    }
}

#[tokio::test]
async fn open_app_ambiguous_name_lists_candidates_without_launching() {
    let (planes, desk, _) = rig();
    desk.state().installed.apps = vec![
        installed("Editor", "com.one.Editor"),
        installed("Editor", "com.two.Editor"),
    ];
    desk.state().installed.apps[0].version = Some("2.0".into());
    desk.state().installed.apps[1].version = Some("1.0".into());
    desk.state().running_instances =
        vec![cerebellum_computer::app_state::source::RunningAppInstance {
            process: ProcessGrant {
                bundle_identity: "com.one.Editor".into(),
                ..support::grant()
            },
            executable_path: "/Applications/Editor.app/Contents/MacOS/Editor".into(),
        }];
    for complete in [true, false] {
        desk.state().installed.complete = complete;
        let (reply, questions) = wire(&planes, "open_app", json!({"target":"Editor"})).await;
        assert_eq!(
            reply["installed_list"],
            if complete { "complete" } else { "partial" }
        );
        assert_eq!(questions, 0);
        assert!(desk.state().opens.is_empty());
        #[cfg(windows)]
        if !complete {
            // Windows cannot report candidate ambiguity from an incomplete scan.
            assert_eq!(reply["outcome"], "no_installed_app_named", "{reply}");
            assert!(reply.get("candidates").is_none(), "{reply}");
            continue;
        }
        assert_eq!(reply["outcome"], "ambiguous_app", "{reply}");
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(remedy.contains("Use a unique app identity"));
        assert!(remedy.contains("/Applications/Editor.app"));
        assert_eq!(
            reply["candidates"],
            json!([{"name":"Editor","bundle_identity":"com.one.Editor"},{"name":"Editor","bundle_identity":"com.two.Editor"}])
        );
    }
}

#[tokio::test]
async fn open_app_already_running_and_window_timeout_are_disclosed() {
    let (planes, desk, _) = rig();
    desk.state().opened.already_running = true;
    let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reply["outcome"], "already_running", "{reply}");
    assert_eq!(reply["has_window"], true);
    assert_eq!(reply["pid"], support::grant().pid);
    {
        let mut state = desk.state();
        state.opened.already_running = false;
        state.opened.has_window = false;
    }
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(questions, 0);
    assert_eq!(reply["outcome"], "launched_no_window", "{reply}");
    assert_eq!(reply["has_window"], false);
}

fn duplicate_copies() -> Vec<InstalledApp> {
    let mut current = installed("Safari", "com.apple.Safari");
    current.version = Some("0.20.23".into());
    let mut stale = current.clone();
    stale.path = "/Users/fixture/Applications/Safari.app".into();
    stale.version = Some("0.17.0".into());
    vec![current, stale]
}

#[tokio::test]
async fn open_app_one_running_copy_wins_without_launching() {
    let (planes, desk, _) = rig();
    let copies = duplicate_copies();
    // The older copy is running: process identity, not version, wins.
    let executable_path = copies[1].path.join("Contents/MacOS/Safari");
    desk.state().installed.apps = copies;
    desk.state().running_instances =
        vec![cerebellum_computer::app_state::source::RunningAppInstance {
            process: support::grant(),
            executable_path,
        }];
    for target in ["Safari", "com.apple.Safari"] {
        let (reply, _) = wire(&planes, "open_app", json!({"target":target})).await;
        assert_eq!(reply["outcome"], "already_running", "{reply}");
        assert_eq!(reply["pid"], support::grant().pid);
    }
    assert!(desk.state().opens.is_empty());
    assert_eq!(
        desk.state().observed_processes,
        [support::grant(), support::grant()]
    );
}

#[tokio::test]
async fn open_app_running_copy_url_is_delivered_by_its_path_without_activation() {
    let (planes, desk, _) = rig();
    let copies = duplicate_copies();
    let running_path = copies[1].path.clone();
    desk.state().installed.apps = copies;
    desk.state().url_schemes = vec!["fixture-page".into()];
    desk.state().running_instances =
        vec![cerebellum_computer::app_state::source::RunningAppInstance {
            process: support::grant(),
            executable_path: running_path.join("Contents/MacOS/Safari"),
        }];
    let url = "fixture-page:settings";
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari", "url":url})).await;
    assert_eq!(reply["outcome"], "already_running", "{reply}");
    assert_eq!(reply["pid"], support::grant().pid);
    assert_eq!(questions, 1);
    assert_eq!(desk.state().opened_urls, [url]);
    assert_eq!(desk.state().opened_url_paths, [running_path]);
    assert!(desk.state().opens.is_empty());
}

#[tokio::test]
async fn open_app_running_copy_url_reports_new_or_replaced_process() {
    for replacement in [false, true] {
        let (planes, desk, _) = rig();
        let copies = duplicate_copies();
        let original = cerebellum_computer::app_state::source::RunningAppInstance {
            process: support::grant(),
            executable_path: copies[1].path.join("Contents/MacOS/Safari"),
        };
        let mut changed = original.clone();
        if replacement {
            changed
                .process
                .process_generation_evidence
                .push_str("-replacement");
            desk.state().running_instances_after_url = Some(vec![changed]);
        } else {
            changed.process.pid += 1;
            changed.executable_path = copies[0].path.join("Contents/MacOS/Safari");
            desk.state().running_instances_after_url = Some(vec![original.clone(), changed]);
        }
        desk.state().installed.apps = copies;
        desk.state().running_instances = vec![original];
        desk.state().url_schemes = vec!["fixture-page".into()];
        let (reply, _) = wire(
            &planes,
            "open_app",
            json!({"target":"Safari", "url":"fixture-page:settings"}),
        )
        .await;
        assert_eq!(reply["outcome"], "launch_failed", "{reply}");
        assert!(
            reply["remedy"]
                .as_str()
                .unwrap()
                .contains("additional process appeared"),
            "{reply}"
        );
        assert!(
            reply["remedy"]
                .as_str()
                .unwrap()
                .contains("URL may have been delivered"),
            "{reply}"
        );
        assert_eq!(desk.state().opened_urls.len(), 1);
    }
}

#[tokio::test]
async fn open_app_no_running_copy_opens_highest_numeric_version_by_path() {
    let (planes, desk, _) = rig();
    let mut copies = duplicate_copies();
    copies[0].version = Some("1.9.99".into());
    copies[1].version = Some("1.10.0".into());
    let selected = copies[1].path.clone();
    desk.state().installed.apps = copies;
    let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(desk.state().opened_paths, [selected]);
}

#[tokio::test]
async fn open_app_duplicate_versions_fall_back_to_build_numbers() {
    let (planes, desk, _) = rig();
    let mut copies = duplicate_copies();
    copies[0].version = None;
    copies[0].build_version = Some("99.2".into());
    copies[1].version = Some("unparseable".into());
    copies[1].build_version = Some("100.1".into());
    let selected = copies[1].path.clone();
    desk.state().installed.apps = copies;
    let (reply, _) = wire(&planes, "open_app", json!({"target":"com.apple.Safari"})).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(desk.state().opened_paths, [selected]);
}

#[tokio::test]
async fn open_app_equal_or_unparseable_versions_refuse_with_actionable_remedy() {
    for versions in [
        ("1", "1.0.0"),
        ("1.0", "1.0"),
        ("1.0", "bad"),
        ("1.0", "1..0"),
    ] {
        let (planes, desk, _) = rig();
        let mut copies = duplicate_copies();
        copies[0].version = Some(versions.0.into());
        copies[1].version = Some(versions.1.into());
        if versions.0 == versions.1 {
            // Build numbers do not break a tie between valid release versions.
            copies[0].build_version = Some("100".into());
            copies[1].build_version = Some("200".into());
        }
        desk.state().installed.apps = copies.clone();
        let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
        assert_eq!(reply["outcome"], "ambiguous_app", "{reply}");
        let remedy = reply["remedy"].as_str().unwrap();
        for app in copies {
            assert!(remedy.contains(app.path.to_str().unwrap()), "{reply}");
            assert!(remedy.contains(app.version.as_deref().unwrap()), "{reply}");
        }
        assert!(remedy.contains("Ask the person"));
        assert_eq!(reply["candidates"][0].as_object().unwrap().len(), 2);
        assert_eq!(questions, 0);
        assert!(desk.state().opens.is_empty());
    }
}

#[tokio::test]
async fn open_app_two_running_copies_refuse_even_with_unique_highest_version() {
    let (planes, desk, _) = rig();
    let copies = duplicate_copies();
    desk.state().installed.apps = copies.clone();
    desk.state().running_instances = copies
        .iter()
        .enumerate()
        .map(|(index, app)| {
            let mut process = support::grant();
            process.pid += index as u32;
            cerebellum_computer::app_state::source::RunningAppInstance {
                process,
                executable_path: app.path.join("Contents/MacOS/Safari"),
            }
        })
        .collect();
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reply["outcome"], "ambiguous_app", "{reply}");
    assert_eq!(questions, 0);
    assert!(desk.state().opens.is_empty());
    assert!(desk.state().observed_processes.is_empty());
}

#[tokio::test]
async fn open_app_running_process_outside_candidate_bundles_cannot_win() {
    let (planes, desk, _) = rig();
    desk.state().installed.apps = duplicate_copies();
    desk.state().running_instances =
        vec![cerebellum_computer::app_state::source::RunningAppInstance {
            process: support::grant(),
            executable_path: "/Applications/Safari.app-other/Contents/MacOS/Safari".into(),
        }];
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reply["outcome"], "ambiguous_app", "{reply}");
    assert_eq!(questions, 0);
    assert!(desk.state().opens.is_empty());
}

#[tokio::test]
async fn open_app_first_action_refuses_a_differently_signed_older_process() {
    let (mut planes, desk, _) = rig();
    let copies = duplicate_copies();
    let older_path = copies[1].path.clone();
    desk.state().installed.apps = copies;
    let (opened, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(opened["outcome"], "launched", "{opened}");
    assert_eq!(questions, 1);
    let grants = planes.management.apps.computer_grants().clone();
    planes.management = Arc::new(crate::management::ManagementPlane::with_computer_grants(
        Arc::new(support::FixedWithCode(
            cerebellum_computer::platform::TargetResolution::Resolved(support::grant()),
            support::InjectedCode::new(Ok(support::team_identity("OLDERTEAM1"))),
        )),
        grants,
    ));
    // Model a stale launch result reporting the older copy's process. Its
    // signer must be admitted independently on the first action, not inherited
    // from the approved on-disk bundle with the same app identity.
    desk.state().running_instances =
        vec![cerebellum_computer::app_state::source::RunningAppInstance {
            process: support::grant(),
            executable_path: older_path.join("Contents/MacOS/Safari"),
        }];
    let plane = ComputerPlane::with_synthetic_driver_and_result_schema_enforcement(
        ResultSchemaEnforcement::Withhold,
        NativeComputerPlatformDriver::default,
    )
    .with_permission_liveness(super::permissions::live_for_test())
    .with_session_lock_for_test(Some(false))
    .with_app_state_source(desk.source());
    #[cfg(target_os = "windows")]
    let plane = plane.with_wire_dispatch_for_test();
    planes.computer = Ok(Arc::new(plane));
    planes.computer_admitted = Arc::new(["computer.read_state".to_string()].into());
    let (reply, questions) = wire_with_decision(
        &planes,
        "read_state",
        json!({"target":"com.apple.Safari"}),
        "deny",
    )
    .await;
    assert_eq!(reply["outcome"], "consent_denied", "{reply}");
    assert_eq!(
        questions, 1,
        "the launch grant must not authorize a different signer"
    );
    assert_eq!(desk.state().app_reads, 0);
    assert_eq!(desk.state().opens.len(), 1);
}

#[tokio::test]
async fn open_app_discloses_an_app_that_fronts_itself() {
    let (planes, desk, _) = rig();
    for frontmost in [true, false] {
        desk.state().opened.frontmost = frontmost;
        let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
        assert_eq!(reply["outcome"], "launched", "{reply}");
        assert_eq!(reply["frontmost"], frontmost, "{reply}");
    }
}

#[tokio::test]
async fn list_apps_orders_caps_and_discloses_partial_inventory() {
    let (planes, desk, _) = rig();
    {
        let mut state = desk.state();
        state.installed.apps = vec![
            installed("Zulu", "com.zulu"),
            installed("Alpha", "com.alpha"),
            installed("Safari", "com.apple.Safari"),
        ];
    }
    let (reply, questions) = wire(&planes, "list_apps", json!({})).await;
    assert_eq!(questions, 0);
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(reply["installed_list"], "complete");
    assert_eq!(reply["running_list"], "complete");
    assert_eq!(reply["truncated"], false);
    assert_eq!(reply["apps"][0]["running"], true);
    assert_eq!(reply["apps"][1]["name"], "Alpha");
    assert_eq!(reply["apps"][2]["name"], "Zulu");
    assert!(reply["apps"][1].get("pid").is_none());
    assert_eq!(reply["apps"][1]["frontmost"], false);
    assert!(reply["state_text"]
        .as_str()
        .unwrap()
        .contains("installed (not running):\nAlpha"));
    {
        let mut state = desk.state();
        state.installed.complete = false;
        state.running_complete = false;
        state.installed.apps = (0..600)
            .rev()
            .map(|n| installed(&format!("App{n:03}"), &format!("com.app{n}")))
            .collect();
    }
    let (reply, _) = wire(&planes, "list_apps", json!({})).await;
    assert_eq!(reply["apps"].as_array().unwrap().len(), 500);
    assert_eq!(reply["truncated"], true);
    assert_eq!(reply["installed_list"], "partial");
    assert_eq!(reply["running_list"], "partial");
    assert_eq!(reply["apps"][1]["name"], "App000");
    assert_eq!(reply["apps"][499]["name"], "App498");
}

#[tokio::test]
async fn open_app_activity_contains_the_app_identifier_but_no_private_text() {
    const TITLE: &str = "fixture-private-title-9d2c";
    const PATH: &str = "fixture-private-directory-9d2c";
    const FILE: &str = "fixture-private-file-9d2c";
    const TEXT: &str = "fixture-private-url-text-9d2c";
    let (planes, desk, activity) = rig();
    let url = format!("fixture://example/{FILE}?text={TEXT}");
    {
        let mut state = desk.state();
        state.installed.apps[0].name = TITLE.into();
        state.installed.apps[0].path = format!("/{PATH}/{FILE}.app").into();
        state.url_schemes = vec!["fixture".into()];
    }
    let (reply, _) = wire(&planes, "open_app", json!({"target":TITLE, "url":url})).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(desk.state().opened_urls, [url]);

    assert!(activity.flush(Duration::from_secs(1)));
    let actual = activity.lines();
    let lines: Vec<Value> = actual
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{actual}");
    assert_eq!(lines[0]["do"], "begin", "{actual}");
    assert_eq!(lines[0]["what"], "computer.open_app", "{actual}");
    assert_eq!(lines[0]["where"], "com.apple.Safari", "{actual}");
    assert_eq!(lines[1]["do"], "end", "{actual}");
    assert_eq!(lines[0]["id"], lines[1]["id"], "{actual}");
    assert_eq!(lines[1]["how"], "launched", "{actual}");

    let control = ActivityLog::in_memory();
    for marker in [TITLE, PATH, FILE, TEXT] {
        control.note(
            Who::new(&support::identity(), None),
            Code::new("computer.open_app"),
            Place::app(marker),
            Code::new("launched"),
        );
        assert!(control.flush(Duration::from_secs(1)));
        assert!(control.lines().contains(marker));
        assert!(!actual.contains(marker), "{marker} leaked: {actual}");
    }
}

#[tokio::test]
async fn open_app_replies_while_its_activity_writer_is_stalled() {
    struct Sink(
        Option<tokio::sync::oneshot::Sender<()>>,
        std::sync::mpsc::Receiver<()>,
    );
    impl std::io::Write for Sink {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            if let Some(entered) = self.0.take() {
                let _ = entered.send(());
            }
            let _ = self.1.recv();
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let (enter, writing) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let activity = ActivityLog::with_test_writer(Sink(Some(enter), blocked));
    activity.note(
        Who::new(&support::identity(), None),
        Code::new("computer.open_app"),
        Place::unknown(),
        Code::new("launched"),
    );
    tokio::time::timeout(crate::test_support::HANG_GUARD, writing)
        .await
        .unwrap()
        .unwrap();
    let (planes, desk) = rig_configured(
        false,
        crate::open_app_history::LaunchHistory::in_memory(),
        activity,
    );
    let response = tokio::time::timeout(
        Duration::from_secs(2),
        wire(&planes, "open_app", json!({"target":"Safari"})),
    )
    .await;
    drop(release);
    let (reply, questions) = response.expect("opening an app waited for the activity writer");
    assert_eq!(questions, 1);
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(desk.state().opened_paths.len(), 1);
}

#[tokio::test]
async fn open_app_locked_screen_refuses_before_consent_or_launch() {
    let (planes, desk, _) = rig_with_lock(true);
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reply["outcome"], "screen_locked", "{reply}");
    assert_eq!(questions, 0);
    assert!(desk.state().opens.is_empty());
}

/// Give the rig's plane one screen-lock state per reading.
#[cfg(not(windows))]
fn lock_after_readings(planes: &mut crate::Planes, states: Vec<Option<bool>>) {
    let plane = planes.computer.as_mut().ok().and_then(Arc::get_mut);
    let plane = plane.expect("the rig alone holds its plane");
    let next = std::sync::atomic::AtomicUsize::new(0);
    plane.session_lock_for_test = Some(Arc::new(move || {
        let index = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        states[index.min(states.len() - 1)]
    }));
}

/// The screen locks between the person's answer and the launch: nothing is
/// opened, and the reply says so.
#[cfg(not(windows))]
#[tokio::test]
async fn open_app_a_lock_after_consent_opens_nothing() {
    let (mut planes, desk, _) = rig();
    // Read when the call starts and again after the question.
    lock_after_readings(&mut planes, vec![Some(false), Some(false), Some(true)]);
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reply["outcome"], "screen_locked", "{reply}");
    assert_eq!(questions, 1);
    assert!(desk.state().opens.is_empty());
    assert!(
        reply["remedy"]
            .as_str()
            .unwrap()
            .contains("nothing was done"),
        "{reply}"
    );
}

/// The screen locks while the opened app is still bringing up its window: the
/// launch stands, and the reply says that the window may not be known.
#[cfg(not(windows))]
#[tokio::test]
async fn open_app_a_lock_while_it_opens_is_said_on_the_reply() {
    let (mut planes, desk, _) = rig();
    let opened = desk.clone();
    let read = Arc::new(move || Some(!opened.state().opens.is_empty()));
    let plane = planes.computer.as_mut().ok().and_then(Arc::get_mut);
    plane
        .expect("the rig alone holds its plane")
        .session_lock_for_test = Some(read);
    let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(desk.state().opens.len(), 1);
    assert!(
        reply["remedy"]
            .as_str()
            .unwrap()
            .contains("while the app was opening"),
        "{reply}"
    );
}

#[cfg(not(windows))]
#[tokio::test]
async fn open_app_partial_inventory_launches_a_unique_signer_approved_match() {
    let (planes, desk, _) = rig();
    desk.state().installed.complete = false;
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(reply["installed_list"], "partial");
    assert_eq!(questions, 1);
    assert_eq!(desk.state().opens.len(), 1);
    assert!(!desk.state().opens[0].activates);
}

#[cfg(windows)]
#[tokio::test]
async fn windows_open_app_refuses_unlisted_script_host_before_consent() {
    use cerebellum_computer::platform::windows::launch::installed_for_open_app_test;

    let (planes, desk, _) = rig();
    let (_, identity) = installed_for_open_app_test("Command Prompt");
    for target in ["Command Prompt", "cmd.exe", &identity] {
        let (inventory, _) = installed_for_open_app_test(target);
        desk.state().installed = inventory;
        let (reply, questions) = wire(&planes, "open_app", json!({"target":target})).await;
        assert_eq!(
            reply["outcome"], "no_installed_app_named",
            "{target}: {reply}"
        );
        assert_eq!(reply["installed_list"], "complete");
        assert_eq!(questions, 0);
        assert!(desk.state().opens.is_empty());
    }
}

#[cfg(windows)]
mod daemon_calls {
    use super::*;
    use crate::cingulate_client::wire::Execution;
    use cerebellum_computer::app_state::source::{
        OpenedApp, WindowsLaunchGate, WindowsResumeFailure,
    };
    use cerebellum_computer::platform::windows::launch::installed_launch_fixture;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone, Copy, Debug)]
    enum WorkerResult {
        Negative,
        Disconnected,
        ImageRefused,
        ImageExitUnconfirmed,
        NotResumed,
        AlreadyRunnable,
        Unwound,
        NoWindow,
    }

    #[tokio::test]
    async fn daemon_worker_reply_and_card_use_the_same_launch_evidence() {
        use WorkerResult::*;
        for (case, outcome, dispatched, unconfirmed, execution) in [
            (
                Negative,
                "launch_failed",
                false,
                false,
                Execution::ApprovedNotExecuted,
            ),
            (
                Disconnected,
                "launch_failed",
                false,
                true,
                Execution::ApprovedNotExecuted,
            ),
            (
                ImageRefused,
                "launch_failed",
                false,
                false,
                Execution::ApprovedNotExecuted,
            ),
            (
                ImageExitUnconfirmed,
                "launch_failed",
                false,
                true,
                Execution::ApprovedNotExecuted,
            ),
            (
                NotResumed,
                "launch_failed",
                false,
                false,
                Execution::ApprovedNotExecuted,
            ),
            (
                AlreadyRunnable,
                "dispatch_outcome_unknown",
                true,
                false,
                Execution::OutcomeUnknown,
            ),
            (
                Unwound,
                "dispatch_outcome_unknown",
                true,
                false,
                Execution::OutcomeUnknown,
            ),
            (
                NoWindow,
                "launched_no_window",
                true,
                false,
                Execution::Executed,
            ),
        ] {
            let (planes, desk, activity) = rig();
            let app = installed_launch_fixture();
            desk.state().installed.apps = vec![app.clone()];
            let plane = planes.computer.as_ref().unwrap();
            let creates = Arc::new(AtomicUsize::new(0));
            let native = Arc::new(AtomicUsize::new(0));
            let creates_worker = creates.clone();
            let native_worker = native.clone();
            *plane.launch_script.lock().unwrap() = Some(Box::new(move |attempt, evidence| {
                let (_, cleanup) = attempt.handoff(
                    || Some(()),
                    |(), cleanup| {
                        cleanup.commit()?;
                        creates_worker.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    },
                )?;
                let ((), cleanup) = cleanup.receive(|_| match case {
                    Negative => Ok(None),
                    Disconnected => Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
                    _ => Ok(Some(())),
                })?;
                let gate = open_app::daemon_resume_gate(&cleanup, evidence);
                let finish_cleanup = cleanup.into_cleanup();
                if matches!(case, ImageRefused | ImageExitUnconfirmed) {
                    gate.refuse_image();
                    finish_cleanup(matches!(case, ImageRefused));
                    return Err(OpenAppError::IdentityMismatch);
                }
                let result = gate.resume(&mut || {
                    native_worker.fetch_add(1, Ordering::SeqCst);
                    match case {
                        NotResumed => Err(WindowsResumeFailure::NotResumed),
                        AlreadyRunnable | Unwound | NoWindow => {
                            gate.note_possible_resume();
                            assert!(
                                !matches!(case, Unwound),
                                "worker unwound after native success"
                            );
                            if matches!(case, AlreadyRunnable) {
                                Err(WindowsResumeFailure::AlreadyRunnable)
                            } else {
                                Ok(())
                            }
                        }
                        _ => panic!("a launch refusal reached native resume"),
                    }
                });
                match result {
                    Some(Ok(())) => Ok(OpenedApp {
                        pid: 42,
                        already_running: false,
                        has_window: false,
                        frontmost: false,
                        process_started_ms: 3,
                        first_window_ms: None,
                        windows_process_generation: None,
                    }),
                    Some(Err(WindowsResumeFailure::AlreadyRunnable)) => {
                        Err(OpenAppError::ResumeOutcomeUnknown)
                    }
                    Some(Err(WindowsResumeFailure::NotResumed)) => {
                        finish_cleanup(true);
                        Err(OpenAppError::ResumeFailed)
                    }
                    None => Err(gate.resume_refusal()),
                }
            }));
            let (reply, questions) =
                wire(&planes, "open_app", json!({"target": app.bundle_identity})).await;
            assert_eq!(questions, 1, "{case:?}: {reply}");
            assert_eq!(reply["outcome"], outcome, "{case:?}: {reply}");
            assert_eq!(
                reply["detail"]["dispatched"], dispatched,
                "{case:?}: {reply}"
            );
            assert_eq!(
                reply["detail"]["exit_confirmed"].as_bool(),
                unconfirmed.then_some(false),
                "{case:?}: {reply}"
            );
            assert!(reply.get("launch_note").is_none(), "{case:?}: {reply}");
            if matches!(case, Unwound | AlreadyRunnable) {
                assert!(
                    !reply["remedy"].as_str().unwrap().contains("retry"),
                    "{reply}"
                );
            }
            assert_eq!(creates.load(Ordering::SeqCst), 1);
            assert_eq!(
                native.load(Ordering::SeqCst),
                usize::from(matches!(
                    case,
                    NotResumed | AlreadyRunnable | Unwound | NoWindow
                ))
            );
            assert!(desk.state().opens.is_empty(), "the worker fell back in-job");
            let card = planes.consent.raised("el_test_1").unwrap();
            assert_eq!(
                card.lifecycle.final_report.unwrap().execution,
                execution,
                "{case:?}: {reply}"
            );
            assert!(activity.flush(Duration::from_secs(1)));
            let log = activity.lines();
            let lines: Vec<Value> = log
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert!(
                !log.contains("fixtures"),
                "an app path reached the log: {log}"
            );
            if matches!(case, NotResumed | AlreadyRunnable | Unwound | NoWindow) {
                assert_eq!(lines[0]["do"], "begin", "{log}");
                assert_eq!(lines[1]["do"], "end", "{log}");
                assert_eq!(lines[0]["id"], lines[1]["id"], "{log}");
                let end = if matches!(case, Unwound) {
                    "not_finished"
                } else {
                    outcome
                };
                assert_eq!(lines[1]["how"], end, "{log}");
            } else {
                assert_eq!(lines.len(), 1, "{log}");
                assert_eq!(lines[0]["do"], "note", "{log}");
                assert_eq!(lines[0]["how"], outcome, "{log}");
            }
        }
    }

    /// The approved program can no longer be read once its process exists.
    /// Nobody stopped the call, so the reply mustn't say `cancelled`.
    #[tokio::test]
    async fn windows_launch_of_a_program_lost_after_creation_is_not_answered_as_cancelled() {
        let (planes, desk, _) = rig();
        let app = installed_launch_fixture();
        desk.state().installed.apps = vec![app.clone()];
        let plane = planes.computer.as_ref().unwrap();
        let program = desk.clone();
        *plane.launch_script.lock().unwrap() = Some(Box::new(move |attempt, evidence| {
            let (_, cleanup) = attempt.handoff(|| Some(()), |(), cleanup| cleanup.commit())?;
            let ((), cleanup) = cleanup.receive(|_| Ok(Some(())))?;
            let gate = open_app::daemon_resume_gate(&cleanup, evidence);
            let finish_cleanup = cleanup.into_cleanup();
            // Had the watcher of the call's permissions noticed it first, it would
            // have stopped the call, which is answered as `cancelled`.
            program.state().signature_lost_on = Some(std::thread::current().id());
            let resumed = gate.resume(&mut || panic!("an unread program was resumed"));
            assert!(resumed.is_none());
            finish_cleanup(true);
            Err(gate.resume_refusal())
        }));
        let (reply, questions) =
            wire(&planes, "open_app", json!({"target": app.bundle_identity})).await;
        assert_eq!(questions, 1, "{reply}");
        assert_eq!(reply["outcome"], "launch_failed", "{reply}");
        assert_eq!(
            reply["detail"]["reason"], "identity_indeterminate",
            "{reply}"
        );
        assert_eq!(reply["detail"]["dispatched"], false, "{reply}");
    }

    #[tokio::test]
    async fn windows_open_app_rejects_partial_names_before_consent_or_launch() {
        let (planes, desk, _) = rig();
        let mut app = installed_launch_fixture();
        app.name = "Registry Editor".into();
        desk.state().installed.apps = vec![app.clone()];
        let plane = planes.computer.as_ref().unwrap();
        plane.install_launch_route(crate::computer_capability::LaunchRoute::Refused);
        let launches = Arc::new(AtomicUsize::new(0));
        let arm = || {
            let launches = launches.clone();
            *plane.launch_script.lock().unwrap() = Some(Box::new(move |_, _| {
                launches.fetch_add(1, Ordering::SeqCst);
                Err(OpenAppError::Failed)
            }));
        };

        for approved in [false, true] {
            if approved {
                for (target, expected_questions) in [
                    (app.bundle_identity.as_str(), 1),
                    (" rEGISTRY eDITOR ", 0),
                    ("FIXTURE-EDITOR.EXE", 0),
                ] {
                    arm();
                    let before = launches.load(Ordering::SeqCst);
                    let (reply, questions) =
                        wire(&planes, "open_app", json!({"target":target})).await;
                    assert_eq!(questions, expected_questions, "{target}: {reply}");
                    assert_eq!(reply["outcome"], "launch_failed", "{target}: {reply}");
                    assert_eq!(launches.load(Ordering::SeqCst), before + 1, "{target}");
                }
            }
            for target in ["Editor", "Regist", "fixture-ed"] {
                arm();
                let before = launches.load(Ordering::SeqCst);
                let (reply, questions) = wire(&planes, "open_app", json!({"target":target})).await;
                assert_eq!(
                    reply["outcome"], "no_installed_app_named",
                    "{target}: {reply}"
                );
                assert_eq!(reply["installed_list"], "complete", "{reply}");
                assert_eq!(questions, 0, "{target}: {reply}");
                assert_eq!(launches.load(Ordering::SeqCst), before, "{target}");
                assert!(desk.state().opens.is_empty(), "{target}: {reply}");
            }
        }
    }

    #[tokio::test]
    async fn denied_and_incomplete_daemon_launches_do_not_start_the_fake_target() {
        for (decision, expected) in [("deny", "consent_denied"), ("allow_30m", "launch_failed")] {
            let (planes, desk, _) = rig();
            let app = installed_launch_fixture();
            desk.state().installed.apps = vec![app.clone()];
            let plane = planes.computer.as_ref().unwrap();
            if decision == "deny" {
                *plane.launch_script.lock().unwrap() =
                    Some(Box::new(|_, _| panic!("launch called after denial")));
            } else {
                plane.install_launch_route(crate::computer_capability::LaunchRoute::Refused);
            }
            let (reply, questions) = wire_with_decision(
                &planes,
                "open_app",
                json!({"target": app.bundle_identity}),
                decision,
            )
            .await;
            assert_eq!(questions, 1, "{reply}");
            assert_eq!(reply["outcome"], expected, "{reply}");
            assert!(desk.state().opens.is_empty());
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn windows_open_app_refuses_one_visible_match_in_a_partial_installed_inventory() {
    let (planes, desk, _) = rig();
    desk.state().installed.complete = false;
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(
        reply["outcome"], "no_installed_app_named",
        "partial installed match was admitted: {reply}"
    );
    assert_eq!(reply["installed_list"], "partial");
    assert_eq!(questions, 0);
    assert!(desk.state().opens.is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn windows_open_app_resolves_character_map_only_once_the_catalog_is_complete() {
    use cerebellum_computer::platform::windows::identity::Principal;

    let (planes, desk, _) = rig();
    let exact = Principal::Signed {
        root: [7; 32],
        cn: "Fixture signer".into(),
        organization: "Fixture organization".into(),
        program: "charmap.exe".into(),
    }
    .to_string();
    let charmap = installed("Character Map", &exact);
    desk.state().installed.apps = vec![charmap.clone()];
    desk.state().installed.complete = false;
    let (reply, questions) = wire(&planes, "open_app", json!({"target":exact})).await;
    assert_eq!(reply["outcome"], "no_installed_app_named", "{reply}");
    assert_eq!(questions, 0);
    assert!(desk.state().opens.is_empty());

    desk.state()
        .installed
        .apps
        .push(installed("Large Image", "fixture.large"));
    desk.state().installed.complete = true;
    let (reply, questions) = wire(&planes, "open_app", json!({"target":exact})).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(questions, 1);
    assert_eq!(desk.state().opened_paths, [charmap.path]);
}

#[cfg(windows)]
#[tokio::test]
async fn windows_open_app_withholds_package_only_target_even_with_whole_computer() {
    use crate::agent_grants::{AgentGrant, AgentGrants, GrantHolder, GrantSubject};
    use crate::computer_grants::{GrantCaller, GrantNeed, NoIdentityReader};
    use cerebellum_computer::platform::windows::identity::Principal;

    let (mut planes, desk, _) = rig();
    let package = Principal::Packaged {
        family: "FixtureCalculator_publisher".into(),
        application: "App".into(),
    }
    .to_string();
    desk.state().installed.apps = vec![installed("Calculator", &package)];

    let grants = Arc::new(AgentGrants::in_memory(Some("fixture-machine".into())));
    let now = grants.now_ms();
    let caller = GrantCaller::new("test-session".into(), "test-project".into(), true);
    grants
        .upsert(
            AgentGrant {
                id: "fixture-whole-computer".into(),
                holder: GrantHolder::Head {
                    agent_id: "test-project".into(),
                },
                subject: GrantSubject::WholeComputer,
                browser_target: None,
                machine_uuid: "fixture-machine".into(),
                granted_at_ms: now,
                expires_at_ms: None,
                card_ref: None,
                max_level: 3,
                hazards: vec![],
                team_id: None,
                designated_requirement: None,
            },
            now,
        )
        .unwrap();
    planes.management = Arc::new(
        crate::management::ManagementPlane::new(Arc::new(support::Fixed(
            cerebellum_computer::platform::TargetResolution::NotRunning,
        )))
        .with_agent_grants(grants),
    );
    assert!(planes.management.apps.computer_grants().holds(
        &caller,
        &GrantNeed::App {
            bundle_identity: package.clone(),
            display_name: "Calculator".into(),
            code: Arc::new(NoIdentityReader),
        }
    ));

    for target in ["Calculator", package.as_str()] {
        let (reply, questions) = wire(&planes, "open_app", json!({"target":target})).await;
        assert_eq!(
            reply["outcome"], "no_installed_app_named",
            "packaged candidate was admitted: {reply}"
        );
        assert_eq!(reply["installed_list"], "complete");
        assert_eq!(
            reply["remedy"],
            "Browser and Computer Use can't open packaged Windows apps such as Calculator. Ask the person to open it, then try again.",
            "{reply}"
        );
        assert_eq!(questions, 0);
        assert!(desk.state().opens.is_empty());
    }
}

#[tokio::test]
async fn open_app_partial_inventory_missing_match_discloses_unreadable_part() {
    let (planes, desk, _) = rig();
    for complete in [true, false] {
        desk.state().installed.complete = complete;
        let (reply, questions) = wire(&planes, "open_app", json!({"target":"Missing"})).await;
        assert_eq!(reply["outcome"], "no_installed_app_named", "{reply}");
        let remedy = reply["remedy"].as_str().unwrap();
        assert_eq!(
            reply["installed_list"],
            if complete { "complete" } else { "partial" }
        );
        if complete {
            #[cfg(target_os = "windows")]
            assert_eq!(remedy, "list_apps shows installed applications; use an exact name or app identity. Apps from the Microsoft Store can't be opened by this tool. Ask the person to open it.");
            #[cfg(not(target_os = "windows"))]
            assert!(remedy.contains("app identity (a bundle id on macOS)"));
        } else {
            #[cfg(target_os = "windows")]
            assert_eq!(
                remedy,
                "the installed list is incomplete; retry list_apps, then open_app again. Apps from the Microsoft Store can't be opened by this tool. Ask the person to open it."
            );
            #[cfg(target_os = "macos")]
            assert_eq!(remedy, "the application may be in the unreadable part of the installed inventory; restore access and retry, or use the exact name or app identity (a bundle id on macOS) of an app shown by list_apps");
        }
        assert_eq!(questions, 0);
        assert!(desk.state().opens.is_empty());
    }
}

#[tokio::test]
async fn list_apps_targets_unreadable_has_platform_remedy() {
    let (planes, desk, _) = rig();
    desk.state().running = None;
    let (reply, questions) = wire(&planes, "list_apps", json!({})).await;
    assert_eq!(reply["outcome"], "targets_unreadable", "{reply}");
    assert_eq!(reply["unreadable"]["reason"], "window_list_unavailable");
    #[cfg(target_os = "windows")]
    assert_eq!(
        reply["remedy"],
        "the running applications could not be read; retry, or name an application by app identity"
    );
    #[cfg(target_os = "macos")]
    assert_eq!(reply["remedy"], "the running applications could not be read; retry, or name an application by app identity (a bundle id on macOS)");
    assert_eq!(questions, 0);
}

async fn assert_launch_failed_remedy(error: OpenAppError, expected: &str) {
    let (planes, desk, _) = rig();
    desk.state().open_error = Some(error);
    let (reply, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reply["outcome"], "launch_failed", "{reply}");
    assert_eq!(reply["remedy"], expected);
    assert_eq!(questions, 1);
    assert_eq!(desk.state().opens.len(), 1);
}

#[tokio::test]
async fn open_app_process_wait_timeout_has_platform_remedy() {
    #[cfg(target_os = "windows")]
    let expected = "The launcher did not return a process within its 30000 ms process wait; use list_apps before retrying because the application may still start";
    #[cfg(target_os = "macos")]
    let expected = "On macOS, LaunchServices did not return a process within its 30000 ms process wait; list_apps before retrying because the application may still start";
    assert_launch_failed_remedy(OpenAppError::TimedOut, expected).await;
}

#[tokio::test]
async fn open_app_launch_failure_has_platform_remedy() {
    #[cfg(target_os = "windows")]
    let expected = "The application could not be opened; use list_apps before retrying because the application may still start";
    #[cfg(target_os = "macos")]
    let expected = "On macOS, LaunchServices could not open the application; list_apps before retrying because the application may still start";
    assert_launch_failed_remedy(OpenAppError::Failed, expected).await;
}

#[tokio::test]
async fn open_app_replies_while_the_readiness_writer_is_stalled() {
    let (history, release) =
        crate::open_app_history::LaunchHistory::in_memory().with_stalled_writer_for_test();
    let (planes, desk, _) = rig_with_history(false, history);
    desk.state().opened.first_window_ms = Some(30_000);

    let reply = tokio::time::timeout(
        crate::test_support::HANG_GUARD,
        wire(&planes, "open_app", json!({"target":"Safari"})),
    )
    .await;
    release.send(()).unwrap();
    let (reply, _) = reply.expect("the optional readiness writer delayed the Open App reply");
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(desk.state().opens.len(), 1);
    flush_history(&planes).await;
    let app = crate::open_app_history::AppKey::verified(
        "com.apple.Safari",
        &support::team_identity(support::FIXTURE_TEAM),
    )
    .unwrap();
    let advice = planes
        .computer
        .as_ref()
        .unwrap()
        .launch_history
        .advice(&app);
    assert_eq!(advice.usual_ready_ms, Some(30_000));
}

#[tokio::test]
async fn open_app_slow_retry_learns_timeout_and_reports_usual_readiness() {
    let (planes, desk, _) = rig();
    // A previous ready launch supplies a median; the next cold start times out.
    desk.state().opened.first_window_ms = Some(30_000);
    let (ready, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(ready["outcome"], "launched", "{ready}");
    assert!(ready.get("usual_ready_ms").is_none());
    flush_history(&planes).await;
    desk.state().open_error = Some(cerebellum_computer::app_state::source::OpenAppError::TimedOut);
    let (timed_out, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(timed_out["outcome"], "launch_failed", "{timed_out}");
    assert_eq!(timed_out["usual_ready_ms"], 30_000);
    flush_history(&planes).await;
    {
        let mut state = desk.state();
        state.open_error = None;
        state.opened.first_window_ms = Some(50_000);
    }
    let (retry, questions) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(retry["outcome"], "launched", "{retry}");
    assert_eq!(questions, 0);
    assert_eq!(retry["usual_ready_ms"], 30_000);
    assert!(retry["launch_note"]
        .as_str()
        .unwrap()
        .contains("slower than usual"));
    let state = desk.state();
    assert_eq!(state.opens[1].ready_timeout, Duration::from_secs(40));
    assert_eq!(state.opens[2].ready_timeout, Duration::from_secs(80));
    assert!(!state.opens[2].activates);
}

#[tokio::test]
async fn open_app_second_slow_launch_after_timeout_gets_a_longer_deadline() {
    let (planes, desk, _) = rig();
    {
        let mut state = desk.state();
        state.opened.has_window = false;
        state.opened.first_window_ms = None;
    }
    let (first, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(first["outcome"], "launched_no_window", "{first}");
    flush_history(&planes).await;
    {
        let mut state = desk.state();
        state.opened.has_window = true;
        state.opened.first_window_ms = Some(50_000);
    }
    let (second, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(second["outcome"], "launched", "{second}");
    assert!(
        second.get("usual_ready_ms").is_none(),
        "a timeout budget is not an observed ready time: {second}"
    );
    assert!(second.get("launch_note").is_none());
    assert_eq!(desk.state().opens[1].ready_timeout, Duration::from_secs(80));
    flush_history(&planes).await;
    desk.state().opened.first_window_ms = Some(75_000);
    let (third, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(third["outcome"], "launched", "{third}");
    assert_eq!(third["usual_ready_ms"], 50_000);
    assert!(third["launch_note"]
        .as_str()
        .unwrap()
        .contains("slower than usual"));
}

#[tokio::test]
async fn open_app_history_real_recording_path_excludes_planted_display_text_and_paths() {
    const SECRET: &str = "plantedlaunchsecret7b9a";
    let root = std::env::temp_dir().join(format!(
        "ck-open-app-leak-{}-{}",
        std::process::id(),
        crate::wall_clock_ms()
    ));
    let path = root.join("launches.json");
    let (planes, desk, _) = rig_with_history(
        false,
        crate::open_app_history::LaunchHistory::at(path.clone()),
    );
    {
        let mut state = desk.state();
        state.installed.apps[0].name = format!("Editor-{SECRET}");
        state.installed.apps[0].path = root.join(format!("{SECRET}.app"));
        state.window = Some((91, Some(format!("Document {SECRET}"))));
    }
    let scanner = |bytes: &[u8]| {
        bytes
            .windows(SECRET.len())
            .any(|part| part == SECRET.as_bytes())
    };
    let control = serde_json::to_vec(&json!({"name":format!("Editor-{SECRET}"),"title":format!("Document {SECRET}"),"path":format!("/{SECRET}.app")})).unwrap();
    assert!(
        scanner(&control),
        "the planted-string scanner must find its positive control"
    );
    assert!(!path.exists(), "opening the store must not create it");
    let (reply, _) = wire(
        &planes,
        "open_app",
        json!({"target":format!("Editor-{SECRET}")}),
    )
    .await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(desk.state().opens.len(), 1);
    flush_history(&planes).await;
    let bytes = std::fs::read(&path).unwrap();
    let document: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(document["apps"][0]["launches"].as_array().unwrap().len(), 1);
    assert_eq!(
        document["apps"][0]["launches"][0]["observation"]["first_window_ms"],
        100
    );
    assert!(
        !scanner(&bytes),
        "display text or a path leaked into launch history"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn open_app_history_read_and_write_failures_never_block_or_surface_on_wire() {
    let root = std::env::temp_dir().join(format!(
        "ck-open-app-store-failure-{}-{}",
        std::process::id(),
        crate::wall_clock_ms()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("history.json");
    std::fs::write(&path, b"corrupt history").unwrap();
    let (planes, desk, _) = rig_with_history(
        false,
        crate::open_app_history::LaunchHistory::at(path.clone()),
    );
    let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert!(reply.get("usual_ready_ms").is_none());
    assert_eq!(
        desk.state().opens[0],
        cerebellum_computer::app_state::source::OpenAppBounds::default()
    );
    flush_history(&planes).await;
    assert_eq!(std::fs::read(&path).unwrap(), b"corrupt history");
    std::fs::remove_file(&path).unwrap();
    let history = crate::open_app_history::LaunchHistory::at(path.clone());
    // A directory planted after load makes the first atomic replacement fail.
    std::fs::create_dir(&path).unwrap();
    let (planes, desk, _) = rig_with_history(false, history);
    for _ in 0..2 {
        let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
        assert_eq!(reply["outcome"], "launched", "{reply}");
        assert!(reply.get("usual_ready_ms").is_none());
        assert!(reply.get("launch_note").is_none());
    }
    assert!(desk
        .state()
        .opens
        .iter()
        .all(|bounds| *bounds == cerebellum_computer::app_state::source::OpenAppBounds::default()));
    flush_history(&planes).await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn open_app_refusals_do_not_create_or_replace_launch_history() {
    let root = std::env::temp_dir().join(format!(
        "ck-open-app-refusals-{}-{}",
        std::process::id(),
        crate::wall_clock_ms()
    ));
    let path = root.join("history.json");
    let (planes, desk, _) = rig_with_history(
        false,
        crate::open_app_history::LaunchHistory::at(path.clone()),
    );
    let (refused, _) = wire(
        &planes,
        "open_app",
        json!({"target":"Safari","url":"unregistered:page"}),
    )
    .await;
    assert_eq!(refused["outcome"], "url_scheme_refused", "{refused}");
    flush_history(&planes).await;
    assert!(!path.exists());
    desk.state().opened.first_window_ms = Some(30_000);
    for _ in 0..3 {
        let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
        assert_eq!(reply["outcome"], "launched", "{reply}");
    }
    flush_history(&planes).await;
    let recorded = std::fs::read(&path).unwrap();
    // More refusals than the retention limit must not displace real launches.
    for _ in 0..21 {
        let (reply, _) = wire(
            &planes,
            "open_app",
            json!({"target":"Safari","url":"unregistered:page"}),
        )
        .await;
        assert_eq!(reply["outcome"], "url_scheme_refused", "{reply}");
        assert!(reply.get("usual_ready_ms").is_none());
        assert!(reply.get("launch_note").is_none());
        flush_history(&planes).await;
        assert_eq!(std::fs::read(&path).unwrap(), recorded);
    }
    let (denied_planes, denied_desk, _) = rig_with_history(
        false,
        crate::open_app_history::LaunchHistory::at(path.clone()),
    );
    let (denied, questions) = wire_with_decision(
        &denied_planes,
        "open_app",
        json!({"target":"Safari"}),
        "deny",
    )
    .await;
    assert_eq!(denied["outcome"], "consent_denied", "{denied}");
    assert_eq!(questions, 1);
    assert!(denied_desk.state().opens.is_empty());
    assert!(denied.get("usual_ready_ms").is_none());
    assert!(denied.get("launch_note").is_none());
    flush_history(&denied_planes).await;
    assert_eq!(std::fs::read(&path).unwrap(), recorded);
    desk.state().signature.as_mut().unwrap().ad_hoc = true;
    let (unsigned, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(unsigned["outcome"], "consent_unavailable", "{unsigned}");
    assert!(unsigned.get("usual_ready_ms").is_none());
    assert!(unsigned.get("launch_note").is_none());
    flush_history(&planes).await;
    assert_eq!(std::fs::read(&path).unwrap(), recorded);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn open_app_url_readmission_failure_is_not_a_launch_history_sample() {
    let root = std::env::temp_dir().join(format!(
        "ck-open-app-readmission-{}-{}",
        std::process::id(),
        crate::wall_clock_ms()
    ));
    let path = root.join("history.json");
    let (planes, desk, _) = rig_with_history(
        false,
        crate::open_app_history::LaunchHistory::at(path.clone()),
    );
    let (ready, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(ready["outcome"], "launched", "{ready}");
    flush_history(&planes).await;
    let recorded = std::fs::read(&path).unwrap();
    {
        let mut state = desk.state();
        state.url_schemes = vec!["synthetic-editor".into()];
        // The bundle drops its registered scheme between admission and dispatch.
        state.url_schemes_after_read = Some(Vec::new());
    }
    let (refused, _) = wire(
        &planes,
        "open_app",
        json!({"target":"Safari","url":"synthetic-editor:page"}),
    )
    .await;
    assert_eq!(refused["outcome"], "launch_failed", "{refused}");
    assert_eq!(desk.state().opens.len(), 1);
    assert!(desk.state().opened_urls.is_empty());
    flush_history(&planes).await;
    assert_eq!(
        std::fs::read(&path).unwrap(),
        recorded,
        "URL readmission failed before any launch attempt; history must remain untouched"
    );
    assert!(refused.get("usual_ready_ms").is_none());
    assert!(refused.get("launch_note").is_none());
    std::fs::remove_dir_all(root).unwrap();
}
