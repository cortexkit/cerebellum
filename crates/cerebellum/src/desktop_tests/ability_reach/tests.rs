use super::*;
use cerebellum_computer::app_state::source::InstalledApp;
#[cfg(windows)]
use cerebellum_computer::platform::windows::identity::Principal;
use cerebellum_computer::platform::{ProcessGrant, TargetResolution};
use cerebellum_core::clock::FakeClock;
#[cfg(any(target_os = "macos", windows))]
use cerebellum_desktop::for_tests::root::ComputerPlaneFixture;
use cerebellum_desktop::for_tests::root::{app_state_source, read_state_unqueued, serve_open_app};
#[cfg(not(windows))]
use cerebellum_permissions::ability_grants::MacosIdentity;
#[cfg(windows)]
use cerebellum_permissions::ability_grants::WindowsIdentity;
use cerebellum_permissions::ability_grants::{
    turn_on::AbilityVersion, AbilityGrants, AppReach, GrantRow, InvocationGuard, Picks, Reach,
};
use cerebellum_permissions::cancel_handle::CancelHandle;
#[cfg(windows)]
use cerebellum_permissions::computer_grants::AppIdentity;
use cerebellum_permissions::computer_grants::{AppCode, ConsentContext, ExpectedApp};

#[allow(dead_code)]
mod desk {
    use crate as cerebellum;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/it/support/computer.rs"
    ));
}

const BUNDLE: &str = desk::TARGET_BUNDLE_ID;
#[cfg(not(windows))]
const SIGNER: &str = desk::FIXTURE_TEAM;
#[cfg(windows)]
const SIGNER: &str = "Fixture Publisher";
#[cfg(windows)]
const PROGRAM: &str = "Fixture.exe";
#[cfg(not(windows))]
const FIXTURE_PATH: &str = "/Applications/Fixture.app";
#[cfg(windows)]
const FIXTURE_PATH: &str = r"C:\CK-Test\Fixture.exe";
#[cfg(not(windows))]
const OTHER_COPY_PATH: &str = "/Applications/OtherCopy.app";
#[cfg(windows)]
const OTHER_COPY_PATH: &str = r"C:\CK-Test\OtherCopy\Fixture.exe";

type Plane = ComputerPlane<desk::RefusingBackend>;

fn rig() -> (Plane, desk::Desk) {
    let desk = desk::Desk::new(Vec::new());
    desk.state().installed.apps.push(InstalledApp {
        name: "Fixture".into(),
        bundle_identity: BUNDLE.into(),
        path: FIXTURE_PATH.into(),
        version: Some("1".into()),
        build_version: None,
        #[cfg(windows)]
        windows_entry: None,
    });
    #[cfg(windows)]
    set_windows_publisher(&desk, SIGNER);
    let plane = Plane::new().with_app_state_source(desk.source());
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let plane = plane.with_session_lock_for_test(Some(false));
    (plane, desk)
}

#[cfg(not(windows))]
use desk::team_identity as fixture_identity;

#[cfg(windows)]
fn fixture_identity(organization: &str) -> AppIdentity {
    AppIdentity {
        team_id: None,
        designated_requirement: Principal::Signed {
            root: [0x2a; 32],
            cn: "Fixture Signer".into(),
            organization: organization.into(),
            program: PROGRAM.into(),
        }
        .to_string(),
        ad_hoc: false,
        apple_anchored: false,
    }
}

#[cfg(windows)]
fn set_windows_publisher(desk: &desk::Desk, organization: &str) {
    let mut state = desk.state();
    let signature = state.signature.as_mut().unwrap();
    signature.team_id = None;
    signature.designated_requirement = Some(fixture_identity(organization).designated_requirement);
}

fn pick(signer: Option<&str>) -> AppReach {
    AppReach {
        title: "Picked fixture".into(),
        #[cfg(not(windows))]
        macos: Some(MacosIdentity {
            bundle_id: BUNDLE.into(),
            team_id: signer.map(str::to_owned),
        }),
        #[cfg(windows)]
        macos: None,
        #[cfg(not(windows))]
        windows: None,
        #[cfg(windows)]
        windows: signer.map(|organization| WindowsIdentity {
            publisher: organization.into(),
            exe: PROGRAM.into(),
        }),
        linux: None,
    }
}

fn guard(pick: AppReach) -> Arc<InvocationGuard> {
    guard_until(pick, None)
}

fn guard_until(pick: AppReach, deadline: Option<tokio::time::Instant>) -> Arc<InvocationGuard> {
    let store = Arc::new(AbilityGrants::in_memory());
    let row = GrantRow {
        agent_id: desk::GRANTEE.into(),
        ability: "@fixture/reach".into(),
        reach: Reach {
            mail_address: false,
            app_commands: vec![],
            apps: vec![pick.clone()],
            sites: vec![],
            stores: vec![],
        },
        reach_digest: "sha256:fixture".into(),
        acts_allowed: true,
        picks: Picks {
            mail_address: None,
            apps: vec![pick.title],
            sites: vec![],
            stores: Default::default(),
        },
        granted_at_ms: 1,
        machine_uuid: None,
    };
    let snapshot = || store.snapshot(&row.agent_id, &row.ability).unwrap();
    store
        .compare_and_write(row.clone(), snapshot().stamp)
        .unwrap()
        .unwrap();
    InvocationGuard::bind(
        &store,
        &row,
        snapshot().stamp,
        AbilityVersion {
            ability: row.ability.clone(),
            reach: row.reach.clone(),
            reach_digest: row.reach_digest.clone(),
            acts: true,
        },
        deadline,
        None,
    )
    .unwrap()
}

fn context<'a>(
    management: &'a Arc<crate::ManagementPlane>,
    consent: ConsentContext,
    clock: &'a FakeClock,
) -> ServeContext<'a, FakeClock> {
    ServeContext {
        grantee: desk::GRANTEE,
        cancel: CancelHandle::pending(),
        identity: desk::identity(),
        apps: &management.apps,
        consent,
        clock,
        now_ms: 1,
    }
}

#[tokio::test]
async fn installed_reach_uses_the_selected_copy_and_distinguishes_readable_signers() {
    let (plane, desk) = rig();
    let management = desk::management_with(Arc::new(desk::Fixed(TargetResolution::NotRunning)));
    let args = json!({"target":"Fixture"});
    let resolve = |mut args: Value, picks: Vec<AppReach>| {
        let plane = &plane;
        let management = &management;
        async move {
            plane
                .ability_app_target(
                    &management.apps,
                    "conversation",
                    ComputerCapability::OpenApp,
                    &mut args,
                    &picks,
                )
                .await
        }
    };
    assert!(matches!(
        resolve(args.clone(), vec![pick(Some(SIGNER))]).await,
        Ok(ReachTarget::Ready(Some(ExpectedApp::Installed { .. })))
    ));
    assert!(resolve(args.clone(), vec![pick(None)]).await.is_err());
    #[cfg(not(windows))]
    {
        assert!(resolve(args.clone(), vec![pick(Some("other team"))])
            .await
            .is_err());
        desk.state().signature.as_mut().unwrap().team_id = None;
        assert!(resolve(args.clone(), vec![pick(None)]).await.is_ok());
        desk.state().signature = None;
        assert!(resolve(args, vec![pick(None)]).await.is_err());
    }
    #[cfg(windows)]
    {
        // The signed publisher and program must each match byte for byte.
        assert!(resolve(args.clone(), vec![pick(Some("fixture Publisher"))])
            .await
            .is_err());
        let mut wrong_program = pick(Some(SIGNER));
        wrong_program.windows.as_mut().unwrap().exe = "fixture.exe".into();
        assert!(resolve(args.clone(), vec![wrong_program]).await.is_err());
        desk.state().signature = None;
        assert!(resolve(args, vec![pick(Some(SIGNER))]).await.is_err());
    }

    let refused = plane
        .ability_app_target(
            &management.apps,
            "conversation",
            ComputerCapability::Wait,
            &mut json!({}),
            &[],
        )
        .await;
    assert!(
        matches!(refused, Ok(ReachTarget::Invalid(value)) if value["reason"] == "missing_field" && value["field"] == "app")
    );
    assert!(desk.state().opened_paths.is_empty());
}

#[tokio::test]
async fn every_element_must_belong_to_the_named_picked_process() {
    use cerebellum_computer::app_state::source::{RawAppState, RawElement};
    let (plane, desk) = rig();
    let target = desk::grant();
    let management = desk::management_with(Arc::new(desk::FixedWithCode(
        TargetResolution::Resolved(target.clone()),
        desk::InjectedCode::new(Ok(fixture_identity(SIGNER))),
    )));
    let picks = [pick(Some(SIGNER))];
    let mut foreign = target.clone();
    foreign.bundle_identity = "com.example.Other".into();
    foreign.pid += 1;
    let observe = |process, token| {
        management
            .apps
            .app_state_sessions()
            .observe(
                "conversation",
                process,
                &RawAppState {
                    roots: vec![RawElement::fixture(token, "AXButton")],
                    focused: None,
                    unreadable_subtrees: 0,
                    limits_hit: Default::default(),
                },
            )
            .roots[0]
            .element_id
            .clone()
            .unwrap()
    };
    let inside = observe(&target, 1);
    let outside = observe(&foreign, 2);
    let resolve = |capability, mut args: Value| {
        let (plane, management, picks) = (&plane, &management, &picks);
        async move {
            plane
                .ability_app_target(
                    &management.apps,
                    "conversation",
                    capability,
                    &mut args,
                    picks,
                )
                .await
        }
    };
    assert!(
        matches!(resolve(ComputerCapability::PressElement, json!({"target":BUNDLE,"element_id":inside})).await,
        Ok(ReachTarget::Ready(Some(ExpectedApp::Process(process)))) if process == target)
    );
    for (capability, args) in [
        (
            ComputerCapability::PressElement,
            json!({"target":BUNDLE,"element_id":outside}),
        ),
        (
            ComputerCapability::PressElement,
            json!({"target":BUNDLE,"element_ids":[inside,outside]}),
        ),
        (
            ComputerCapability::WriteText,
            json!({"target":BUNDLE,"element_id":outside,"text":"no","write_mode":"replace_value"}),
        ),
    ] {
        assert!(resolve(capability, args).await.is_err());
    }
    assert!(desk.state().presses.is_empty());
    assert!(desk.state().writes.is_empty());
}

#[tokio::test]
async fn picked_inactive_read_preserves_not_running_and_wait_cannot_use_an_unpicked_app() {
    let (plane, desk) = rig();
    let management = desk::management_with(Arc::new(desk::Fixed(TargetResolution::NotRunning)));
    let picks = [pick(Some(SIGNER))];
    let mut args = json!({"target":"Fixture"});
    let Ok(ReachTarget::Ready(Some(expected))) = plane
        .ability_app_target(
            &management.apps,
            "conversation",
            ComputerCapability::ReadState,
            &mut args,
            &picks,
        )
        .await
    else {
        panic!("the picked inactive app must resolve");
    };
    assert_eq!(args["target"], BUNDLE);
    let guard = guard(picks[0].clone());
    let carrier = desk::ScriptedCarrier::answering(&[]);
    let mut consent = desk::relayed(&carrier);
    consent.expected_app = Some(guard.for_app(expected));
    let clock = FakeClock::new();
    let reply = read_state_unqueued(&plane, &args, context(&management, consent, &clock), |_| {
        panic!("a non-running app should not open a capture backend")
    })
    .await;
    assert_eq!(reply["outcome"], "not_running", "{reply}");
    assert!(carrier.questions().is_empty());
    assert_eq!(desk.state().app_reads, 0);

    let mut wait =
        json!({"app":BUNDLE, "predicate":"element_present Identifier=save", "timeout_ms":1});
    assert!(plane
        .ability_app_target(
            &management.apps,
            "conversation",
            ComputerCapability::Wait,
            &mut wait,
            &[]
        )
        .await
        .is_err());
}

#[tokio::test]
async fn a_resolution_that_outlives_the_lookup_bound_is_out_of_reach() {
    struct Slow;
    impl crate::computer_capability::apps::TargetResolver for Slow {
        fn resolve(&self, _: &str) -> TargetResolution {
            std::thread::sleep(REACH_BOUND + Duration::from_millis(100));
            TargetResolution::Resolved(desk::grant())
        }

        fn app_code(&self, _: &ProcessGrant) -> Arc<dyn AppCode> {
            Arc::new(desk::InjectedCode::new(Ok(fixture_identity(SIGNER))))
        }
    }
    let (plane, _) = rig();
    let management = desk::management_with(Arc::new(Slow));
    let picks = [pick(Some(SIGNER))];
    let mut args = json!({"target":BUNDLE});
    assert!(plane
        .ability_app_target(
            &management.apps,
            "conversation",
            ComputerCapability::ReadState,
            &mut args,
            &picks
        )
        .await
        .is_err());
}

#[tokio::test]
async fn replaced_process_cannot_get_an_app_card_or_cross_the_mutation_gate() {
    let process = desk::grant();
    let resolver = desk::MutableTargetResolver::new(TargetResolution::Resolved(process.clone()));
    let management = desk::management_with(Arc::new(resolver.clone()));
    let carrier = desk::ScriptedCarrier::answering(&["allow_30m"]);
    let mut consent = desk::relayed(&carrier);
    let guard = guard(pick(Some(SIGNER)));
    consent.expected_app = Some(guard.for_app(ExpectedApp::Process(process.clone())));
    let gate = gate_for_expected_app(&consent, &management.apps, Some(process.clone()));
    assert!(gate.begin_mutation());
    let replacement = ProcessGrant {
        process_generation_evidence: "new generation".into(),
        ..process
    };
    resolver.replace(TargetResolution::Resolved(replacement));
    assert!(!gate.begin_mutation());
    assert!(management
        .apps
        .admit_app(BUNDLE, &consent, &CancelHandle::pending())
        .await
        .is_err());
    assert!(carrier.questions().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_ability_press_released_after_deadline_never_crosses_the_mutation_gate() {
    let process = desk::grant();
    let resolver = desk::MutableTargetResolver::new(TargetResolution::Resolved(process.clone()));
    let management = desk::management_with(Arc::new(resolver));
    let carrier = desk::ScriptedCarrier::answering(&["allow_30m"]);
    let mut consent = desk::relayed(&carrier);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let guard = guard_until(pick(Some(SIGNER)), Some(deadline));
    consent.expected_app = Some(guard.for_app(ExpectedApp::Process(process.clone())));
    let gate = gate_for_expected_app(&consent, &management.apps, Some(process));
    let (release, held) = tokio::sync::oneshot::channel();
    let press = tokio::spawn(async move {
        held.await.unwrap();
        gate.begin_mutation()
            .then_some("pressed the fixture element")
    });
    assert_eq!(guard.check(), Ok(()));
    tokio::time::advance(Duration::from_secs(2)).await;
    release.send(()).unwrap();
    assert_eq!(press.await.unwrap(), None);
    assert_eq!(
        guard.check(),
        Err(cerebellum_permissions::ability_grants::GuardRefusal::Deadline)
    );
}

#[tokio::test]
async fn running_list_omits_different_and_unreadable_signers_of_the_same_bundle() {
    struct Signers;
    impl crate::computer_capability::apps::TargetResolver for Signers {
        fn resolve(&self, _: &str) -> TargetResolution {
            TargetResolution::NotRunning
        }

        fn process_for_pid(&self, pid: u32) -> Option<ProcessGrant> {
            Some(ProcessGrant {
                pid,
                ..desk::grant()
            })
        }

        fn app_code(&self, process: &ProcessGrant) -> Arc<dyn AppCode> {
            use cerebellum_permissions::computer_grants::AppIdentityUnreadable;
            Arc::new(desk::InjectedCode::new(match process.pid {
                1 => Ok(fixture_identity(SIGNER)),
                2 => Ok(fixture_identity("OTHER")),
                _ => Err(AppIdentityUnreadable::NoReader),
            }))
        }
    }
    let (plane, desk) = rig();
    let management = desk::management_with(Arc::new(Signers));
    let mut installed = desk.state().installed.clone();
    let mut running = (1..=3)
        .map(|pid| RunningApp {
            name: format!("Fixture {pid}"),
            bundle_identity: BUNDLE.into(),
            pid,
            frontmost: false,
        })
        .collect();
    plane
        .filter_ability_apps(
            &management.apps,
            &[pick(Some(SIGNER))],
            &mut running,
            &mut installed,
        )
        .await;
    assert_eq!(running.iter().map(|app| app.pid).collect::<Vec<_>>(), [1]);
    assert!(installed.apps.is_empty());
}

#[tokio::test]
async fn launch_checks_the_selected_path_and_signer_again_after_app_consent() {
    for replacement in [None, Some("same path"), Some("other path")] {
        let (plane, desk) = rig();
        let management = desk::management_with(Arc::new(desk::Fixed(TargetResolution::NotRunning)));
        let pick = pick(Some(SIGNER));
        let guard = guard(pick.clone());
        let mut args = json!({"target":"Fixture"});
        let Ok(ReachTarget::Ready(Some(expected))) = plane
            .ability_app_target(
                &management.apps,
                "conversation",
                ComputerCapability::OpenApp,
                &mut args,
                &[pick],
            )
            .await
        else {
            panic!("the picked fixture must resolve");
        };
        let carrier = desk::ScriptedCarrier::answering(&["allow_30m"]);
        carrier.defer_awaits();
        let mut consent = desk::relayed(&carrier);
        consent.expected_app = Some(guard.for_app(expected));
        let clock = FakeClock::new();
        let serving = serve_open_app(&plane, &args, context(&management, consent, &clock));
        tokio::pin!(serving);
        tokio::select! {
            reply = &mut serving => panic!("launch finished before its app card: {reply}"),
            _ = carrier.card(1, 1) => {},
        }
        match replacement {
            Some("same path") => {
                #[cfg(not(windows))]
                {
                    desk.state().signature.as_mut().unwrap().team_id =
                        Some("replacement team".into());
                }
                #[cfg(windows)]
                set_windows_publisher(&desk, "Replacement Publisher");
            }
            Some("other path") => {
                desk.state().installed.apps[0].path = OTHER_COPY_PATH.into();
            }
            _ => {}
        }
        carrier.resume_awaits();
        let reply = serving.await;
        if replacement.is_some() {
            assert_ne!(reply["outcome"], "launched", "{reply}");
            assert!(
                desk.state().opened_paths.is_empty(),
                "{replacement:?}: {reply}"
            );
        } else {
            assert_eq!(reply["outcome"], "launched", "{reply}");
            assert_eq!(
                desk.state().opened_paths,
                [std::path::PathBuf::from(FIXTURE_PATH)]
            );
        }
    }
}

#[tokio::test]
async fn open_app_rechecks_a_withdrawn_grant_before_the_effect() {
    use cerebellum_desktop::for_tests::open_app::BEFORE_OPEN_APP_EFFECT;

    let (plane, desk) = rig();
    let management = desk::management_with(Arc::new(desk::Fixed(TargetResolution::NotRunning)));
    let carrier = desk::ScriptedCarrier::answering(&["allow_30m"]);
    let clock = FakeClock::new();
    let mut context = context(&management, desk::relayed(&carrier), &clock);
    context.identity.witness = crate::fixture_dispatch_witness();
    let witness = context.identity.witness.clone();
    let store = management.agent_grants().clone();
    let args = json!({"target":BUNDLE});
    let reply = BEFORE_OPEN_APP_EFFECT
        .scope(
            Arc::new(move || {
                let revoked = store.revoke_matching(store.now_ms(), |_| true).unwrap();
                assert!(
                    !revoked.is_empty(),
                    "the approved app grant must exist at the boundary"
                );
            }),
            // Keep the worker's cancellation handle live to test the captured
            // permission check rather than the asynchronous cancellation watcher.
            cerebellum_permissions::grant_enforcement::scope(
                CancelHandle::pending(),
                serve_open_app(&plane, &args, context),
            ),
        )
        .await;
    assert_eq!(reply["outcome"], "action_deadline_exceeded", "{reply}");
    assert_eq!(reply["detail"]["dispatched"], false, "{reply}");
    assert!(desk.state().opened_paths.is_empty(), "{reply}");
    assert!(
        !witness.committed(),
        "a refused effect must not mark the witness"
    );
}

#[tokio::test]
async fn open_app_cancelled_at_the_effect_boundary_does_not_launch() {
    use cerebellum_desktop::for_tests::{open_app::BEFORE_OPEN_APP_EFFECT, quarantine::CallWork};
    for with_expected_app in [false, true] {
        let (plane, desk) = rig();
        let management = desk::management_with(Arc::new(desk::Fixed(TargetResolution::NotRunning)));
        let carrier = desk::ScriptedCarrier::answering(&["allow_30m"]);
        let mut consent = desk::relayed(&carrier);
        let args = json!({"target":BUNDLE});
        if with_expected_app {
            let app = desk.state().installed.apps[0].clone();
            let expected = installed_identity(app_state_source(&plane).as_ref(), &app).unwrap();
            consent.expected_app = Some(guard(pick(Some(SIGNER))).for_app(expected));
        }
        let clock = FakeClock::new();
        let context = context(&management, consent, &clock);
        let cancel = context.cancel.clone();
        let terminal = Arc::new(crate::TerminalArbiter::new(
            subc_protocol::Frame::build_with_version(
                crate::PROTOCOL_VERSION,
                subc_protocol::FrameType::Request,
                crate::control_flags(),
                1,
                1,
                1,
                br#"{"name":"computer_use","arguments":{"action":"open_app"}}"#.to_vec(),
            )
            .unwrap(),
        ));
        let work = CallWork::new(
            Some(terminal.clone()),
            crate::test_support::HANG_GUARD,
            None,
            None,
        );
        let (entered, at_boundary) = tokio::sync::oneshot::channel();
        let (release, stalled) = std::sync::mpsc::channel();
        let barrier = std::sync::Mutex::new(Some((entered, stalled)));
        let serving = BEFORE_OPEN_APP_EFFECT.scope(
            Arc::new(move || {
                let (entered, stalled) = barrier.lock().unwrap().take().unwrap();
                entered.send(()).unwrap();
                stalled
                    .recv_timeout(crate::test_support::HANG_GUARD)
                    .unwrap();
            }),
            work.scope(serve_open_app(&plane, &args, context)),
        );
        tokio::pin!(serving);
        tokio::select! {
            reply = &mut serving => panic!("launch finished before reaching its effect boundary: {reply}"),
            entered = tokio::time::timeout(crate::test_support::HANG_GUARD, at_boundary) => entered.unwrap().unwrap(),
        }
        assert!(terminal.stop(crate::TerminalCause::Cancelled));
        cancel.cancel();
        release.send(()).unwrap();
        let reply = serving.await;
        assert!(
            desk.state().opened_paths.is_empty(),
            "expected app={with_expected_app}: {reply}"
        );
        assert_eq!(reply["outcome"], "cancelled", "{reply}");
        assert_eq!(reply["detail"]["dispatched"], false, "{reply}");
    }
}
