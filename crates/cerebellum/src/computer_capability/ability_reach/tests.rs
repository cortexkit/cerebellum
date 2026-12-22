use super::*;
#[cfg(not(windows))]
use crate::ability_grants::MacosIdentity;
#[cfg(windows)]
use crate::ability_grants::WindowsIdentity;
use crate::ability_grants::{
    turn_on::AbilityVersion, AbilityGrants, GrantRow, InvocationGuard, Picks, Reach,
};
use crate::CancelHandle;
use cerebellum_computer::audit::AuditToken;
#[cfg(windows)]
use cerebellum_computer::platform::windows::identity::Principal;
use cerebellum_computer::platform::TargetResolution;
use cerebellum_core::clock::FakeClock;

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

type Plane = ComputerPlane<
    desk::RefusingBackend,
    desk::TestRedactor,
    cerebellum_core::journal::ValidatedSeverityTaxonomy,
    cerebellum_core::journal::InMemoryJournalStorage,
>;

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
    let plane = Plane::new(desk::audit()).with_app_state_source(desk.source());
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
    management: &'a Arc<ManagementPlane>,
    consent: ConsentContext,
    clock: &'a FakeClock,
) -> ServeContext<'a, FakeClock> {
    ServeContext {
        grantee: desk::GRANTEE,
        cancel: CancelHandle::pending(),
        identity: desk::identity(),
        management,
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
                    management,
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
            &management,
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
                .ability_app_target(management, "conversation", capability, &mut args, picks)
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
            &management,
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
    let reply = plane
        .serve_read_state(&args, context(&management, consent, &clock), |_| {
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
            &management,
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
    impl crate::management::TargetResolver for Slow {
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
            &management,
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
    let check = ProcessCheck::new(&consent, &management).unwrap();
    let gate = ProcessGate(
        Arc::new(quarantine::ArbiterGate(None)),
        check,
        Some(process.clone()),
    );
    assert!(gate.begin_mutation());
    let replacement = ProcessGrant {
        process_generation_evidence: "new generation".into(),
        ..process
    };
    resolver.replace(TargetResolution::Resolved(replacement));
    assert!(!gate.begin_mutation());
    assert!(management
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
    let gate = ProcessGate(
        Arc::new(quarantine::ArbiterGate(None)),
        ProcessCheck::new(&consent, &management).unwrap(),
        Some(process),
    );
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
        Err(crate::ability_grants::GuardRefusal::Deadline)
    );
}

#[tokio::test]
async fn running_list_omits_different_and_unreadable_signers_of_the_same_bundle() {
    struct Signers;
    impl crate::management::TargetResolver for Signers {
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
            use crate::computer_grants::AppIdentityUnreadable;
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
            &management,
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
                &management,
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
        let serving = plane.serve_open_app(&args, context(&management, consent, &clock));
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
async fn open_app_cancelled_during_the_audit_ack_does_not_launch() {
    use crate::computer_capability::{open_app::OPEN_APP_AUDIT_ACK, quarantine::CallWork};
    for with_expected_app in [false, true] {
        let (plane, desk) = rig();
        let management = desk::management_with(Arc::new(desk::Fixed(TargetResolution::NotRunning)));
        let carrier = desk::ScriptedCarrier::answering(&["allow_30m"]);
        let mut consent = desk::relayed(&carrier);
        let args = json!({"target":BUNDLE});
        if with_expected_app {
            let app = desk.state().installed.apps[0].clone();
            let expected = installed_identity(plane.app_state_source.as_ref(), &app).unwrap();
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
        let (entered, audit_entered) = tokio::sync::oneshot::channel();
        let (release, stalled) = std::sync::mpsc::channel();
        let barrier = std::sync::Mutex::new(Some((entered, stalled)));
        let serving = OPEN_APP_AUDIT_ACK.scope(
            Arc::new(move || {
                let (entered, stalled) = barrier.lock().unwrap().take().unwrap();
                entered.send(()).unwrap();
                stalled
                    .recv_timeout(crate::test_support::HANG_GUARD)
                    .unwrap();
            }),
            work.scope(plane.serve_open_app(&args, context)),
        );
        tokio::pin!(serving);
        tokio::select! {
            reply = &mut serving => panic!("launch finished before its audit acknowledgment: {reply}"),
            entered = tokio::time::timeout(crate::test_support::HANG_GUARD, audit_entered) => entered.unwrap().unwrap(),
        }
        assert!(terminal.stop(crate::TerminalCause::Cancelled));
        cancel.cancel();
        release.send(()).unwrap();
        let reply = serving.await;
        assert!(
            desk.state().opened_paths.is_empty(),
            "expected app={with_expected_app}: {reply}"
        );
        assert_eq!(
            plane
                .audit
                .request(|audit| Ok(audit.journal().unfinalized_dispatch_count()))
                .receive()
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn open_app_audit_handoff_releases_the_reservation_when_the_waiter_is_dropped() {
    use crate::computer_capability::open_app::{reserve_open_app_audit, OPEN_APP_AUDIT_ACK};
    use crate::computer_capability::quarantine::CallWork;
    let (plane, _) = rig();
    let (entered, audit_entered) = tokio::sync::oneshot::channel();
    let (release, stalled) = std::sync::mpsc::channel();
    let barrier = std::sync::Mutex::new(Some((entered, stalled)));
    let mut reserving = Box::pin(OPEN_APP_AUDIT_ACK.scope(
        Arc::new(move || {
            let (entered, stalled) = barrier.lock().unwrap().take().unwrap();
            entered.send(()).unwrap();
            stalled
                .recv_timeout(crate::test_support::HANG_GUARD)
                .unwrap();
        }),
        reserve_open_app_audit(
            &plane.audit,
            CallWork::current(),
            desk::identity(),
            br#"{}"#,
        ),
    ));
    tokio::select! {
        _ = &mut reserving => panic!("reservation acknowledged before its audit finished"),
        entered = tokio::time::timeout(crate::test_support::HANG_GUARD, audit_entered) => entered.unwrap().unwrap(),
    }
    drop(reserving);
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if plane
                .audit
                .request(|audit| Ok(audit.journal().unfinalized_dispatch_count()))
                .receive()
                .await
                .unwrap()
                == 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("dropped waiter orphaned the provisional launch reservation");
}

#[tokio::test]
async fn open_app_worker_records_the_known_launch_outcome_after_its_waiter_leaves() {
    use super::super::open_app::{arm_launch, reserve_open_app_audit, start_launch};
    use super::super::quarantine::CallWork;
    use cerebellum_computer::audit::ComputerJournalCodec;

    let (plane, _) = rig();
    let work = CallWork::current();
    let cancel = crate::CancelHandle::pending();
    let latch = arm_launch(&work, &cancel);
    let reserved = reserve_open_app_audit(
        &plane.audit,
        work.clone(),
        desk::identity(),
        br#"{"outcome":"dispatch_stopped"}"#,
    )
    .await
    .unwrap();
    let (entered, at_boundary) = tokio::sync::oneshot::channel();
    let (release, stalled) = std::sync::mpsc::channel::<()>();
    let worker_work = work.clone();
    let worker_cancel = cancel.clone();
    let worker_latch = latch.clone();
    let worker = reserved
        .submit(latch, &work, &cancel, move |reservation| {
            assert!(start_launch(
                &worker_latch,
                &worker_work,
                &worker_cancel,
                worker_work.dispatch_deadline()
            ));
            entered.send(()).unwrap();
            stalled
                .recv_timeout(crate::test_support::HANG_GUARD)
                .unwrap();
            worker_latch.complete();
            reservation.known_outcome(&json!({"outcome":"launched_no_window"}));
        })
        .ok()
        .expect("launch worker was submitted");
    at_boundary.await.unwrap();
    cancel.cancel();
    drop(worker);
    release.send(()).unwrap();
    let bytes = tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        loop {
            let bytes = plane
                .audit
                .request(|audit| {
                    Ok((audit.journal().unfinalized_dispatch_count() == 0)
                        .then(|| audit.journal().export_bytes()))
                })
                .receive()
                .await
                .unwrap();
            if let Some(bytes) = bytes {
                break bytes;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let row = ComputerJournalCodec::decode_entry(&bytes).unwrap();
    let result = serde_json::from_value::<Vec<u8>>(row["completed_result"].clone()).unwrap();
    let result: Value = serde_json::from_slice(&result).unwrap();
    assert_eq!(result["outcome"], "launched_no_window");
}

#[test]
fn open_app_audit_holder_does_not_hold_up_runtime_drop_through_other_calls() {
    use crate::computer_capability::audit_thread;
    use cerebellum_computer::app_state::image::ImageCustody;
    use cerebellum_computer::app_state::{AuditImageCustody, ReadStateSummary};
    use cerebellum_computer::audit::{
        AuditShutdown, AuditWriter, ComputerPlaneDescriptor, ObservationState,
    };
    use cerebellum_computer::grounding::ContainmentRung;
    use cerebellum_core::journal::{
        DurableState, InMemoryJournalStorage, JournalStorage, StorageError,
    };
    use std::sync::{mpsc, Mutex};

    type SaveBarrier = Arc<Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>;
    #[derive(Clone, Default)]
    struct BlockingStore {
        inner: InMemoryJournalStorage,
        barrier: SaveBarrier,
    }

    impl JournalStorage for BlockingStore {
        fn load(&self) -> Result<DurableState, StorageError> {
            self.inner.load()
        }

        fn save(&self, state: &DurableState) -> Result<(), StorageError> {
            let barrier = self.barrier.lock().unwrap().take();
            if let Some((entered, release)) = barrier {
                entered.send(()).unwrap();
                release
                    .recv_timeout(crate::test_support::HANG_GUARD)
                    .unwrap();
            }
            self.inner.save(state)
        }

        fn raise_format(
            &self,
            format: cerebellum_core::format_floor::DurableFormat,
        ) -> Result<(), StorageError> {
            self.inner.raise_format(format)
        }
    }

    let signal = Arc::new(AuditShutdown::default());
    let storage = BlockingStore::default();
    let audit =
        AuditWriter::with_shutdown(desk::audit_with_storage(storage.clone()), signal.clone());
    let mut final_writer = audit_thread::token(
        audit.clone(),
        Arc::new(cerebellum_computer::dispatch::OpenGate),
        std::time::Instant::now() + crate::test_support::HANG_GUARD,
    );
    let committed = commit_test_action(&mut final_writer, desk::grant());
    let (holding, held) = mpsc::channel();
    let (release, stalled) = mpsc::channel();
    *storage.barrier.lock().unwrap() = Some((holding, stalled));
    let (dropped, runtime_dropped) = std::sync::mpsc::channel();
    let (ready, runtime_ready) = mpsc::channel();
    let owner_audit = audit.clone();
    let owner = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .build()
            .unwrap();
        let (list_entering, list_entered) = std::sync::mpsc::channel();
        let (token_entering, token_entered) = std::sync::mpsc::channel();
        let (image_entering, image_entered) = std::sync::mpsc::channel();
        let token_audit = owner_audit.clone();
        let image_audit = owner_audit.clone();
        runtime.spawn_blocking(move || {
            final_writer.finalize_dispatched(
                committed,
                br#"{"outcome":"completed"}"#.to_vec(),
                Vec::new(),
            )
        });
        held.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
        let listing = runtime.spawn(async move {
            list_entering.send(()).unwrap();
            audit_thread::list_apps(owner_audit, desk::identity(), json!({})).await
        });
        runtime.spawn_blocking(move || {
            let mut token = audit_thread::token(
                token_audit,
                Arc::new(cerebellum_computer::dispatch::OpenGate),
                std::time::Instant::now() + crate::test_support::HANG_GUARD,
            );
            token_entering.send(()).unwrap();
            token.reserve_ahead(
                desk::identity(),
                ComputerPlaneDescriptor::new(
                    ComputerCapability::PressElement,
                    ContainmentRung::PidStructural,
                    ObservationState::HumanUnobserved,
                ),
            )
        });
        runtime.spawn_blocking(move || {
            let mut custody = AuditImageCustody {
                audit: &image_audit,
                audit_deadline: None,
                identity: desk::identity(),
                now_ms: 0,
                summary: ReadStateSummary {
                    grant_identity: desk::grant(),
                    element_count: 0,
                    unreadable_subtrees: 0,
                },
                finalized: false,
                capture_dispatch: None,
                image_evidence: &Default::default(),
            };
            image_entering.send(()).unwrap();
            custody.reserve()
        });
        for entered in [list_entered, token_entered, image_entered] {
            entered
                .recv_timeout(crate::test_support::HANG_GUARD)
                .unwrap();
        }
        listing.abort();
        ready.send(()).unwrap();
        drop(runtime);
        dropped.send(()).unwrap();
    });
    runtime_ready
        .recv_timeout(crate::test_support::HANG_GUARD)
        .unwrap();
    signal.stop_waiting();
    let shutdown = runtime_dropped.recv_timeout(Duration::from_secs(1));
    release.send(()).unwrap();
    owner.join().unwrap();
    assert_eq!(
        shutdown,
        Ok(()),
        "runtime drop waited for a save already in storage"
    );
    assert!(signal.drain(crate::test_support::HANG_GUARD));
    let reopened = desk::audit_with_storage(storage);
    assert_eq!(
        reopened
            .read_obligation_audit(committed.action_obligation_id())
            .unwrap()
            .lifecycle,
        cerebellum_core::journal::LifecycleState::Finalized
    );
}

#[test]
fn open_app_audit_concurrent_actions_wait_for_a_brief_writer() {
    use cerebellum_computer::audit::ActuationAudit;
    let (plane, _) = rig();
    let until = || std::time::Instant::now() + crate::test_support::HANG_GUARD;
    let mut first = audit_token(&plane, until());
    let mut second = audit_token(&plane, until());
    let first_commit = commit_test_action(&mut first, desk::grant());
    let (holding, held) = std::sync::mpsc::channel();
    let (release, stalled) = std::sync::mpsc::channel();
    let audit = plane.audit.clone();
    let writer = std::thread::spawn(move || {
        audit
            .finalize(
                first_commit.action_obligation_id(),
                None,
                move |audit, _| {
                    holding.send(()).unwrap();
                    stalled
                        .recv_timeout(crate::test_support::HANG_GUARD)
                        .unwrap();
                    audit.finalize_dispatched(
                        first_commit,
                        br#"{"outcome":"completed"}"#.to_vec(),
                        Vec::new(),
                    )
                },
            )
            .wait(None)
            .unwrap();
    });
    held.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
    let (starting, started) = std::sync::mpsc::channel();
    let (result, finished) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut other = desk::grant();
        other.pid += 1;
        other.bundle_identity = "com.example.Other".into();
        let descriptor = action_descriptor();
        starting.send(()).unwrap();
        let outcome = second
            .reserve_actuation(desk::identity(), descriptor.clone())
            .and_then(|handle| second.commit_intent(handle, &descriptor, &test_intent(other)))
            .and_then(|token| {
                second.finalize_dispatched(
                    token,
                    br#"{"outcome":"completed"}"#.to_vec(),
                    Vec::new(),
                )
            });
        result.send(outcome).unwrap();
    });
    started
        .recv_timeout(crate::test_support::HANG_GUARD)
        .unwrap();
    let while_held = finished.recv_timeout(Duration::from_millis(25));
    release.send(()).unwrap();
    writer.join().unwrap();
    reader.join().unwrap();
    assert_eq!(
        while_held,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        "the second action failed without waiting for the first"
    );
    assert_eq!(finished.recv().unwrap(), Ok(()));
    assert_eq!(
        plane
            .audit
            .request(|audit| Ok(audit.journal().unfinalized_dispatch_count()))
            .wait(None)
            .unwrap(),
        0
    );
}

#[test]
fn open_app_audit_final_lands_after_the_writer_wait_expires() {
    use cerebellum_computer::audit::{
        ActuationAudit, ActuationOutcome, ComputerAuditError, ComputerJournalCodec, FrontingRecord,
        FrontingRecordMode, FrontingRecordPurpose, FrontingRecordRestore, FrontingRecordScope,
    };
    use cerebellum_core::journal::LifecycleState;
    for typed in [false, true] {
        let (plane, _) = rig();
        let mut writer = audit_token(
            &plane,
            std::time::Instant::now() + crate::test_support::HANG_GUARD,
        );
        let committed = commit_test_action(&mut writer, desk::grant());
        let id = committed.action_obligation_id();
        let (holding, held) = std::sync::mpsc::channel();
        let (release, stalled) = std::sync::mpsc::channel();
        let barrier = plane.audit.request(move |audit| {
            holding
                .send(audit.read_obligation_audit(id)?.lifecycle)
                .unwrap();
            stalled
                .recv_timeout(crate::test_support::HANG_GUARD)
                .unwrap();
            Ok(())
        });
        assert_eq!(
            held.recv_timeout(crate::test_support::HANG_GUARD).unwrap(),
            LifecycleState::Dispatched
        );
        let audit = plane.audit.clone();
        let (result, finished) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            let mut writer = super::super::audit_thread::token(
                audit,
                Arc::new(cerebellum_computer::dispatch::OpenGate),
                start + Duration::from_millis(100),
            );
            let finalized = if typed {
                let _fronting = FrontingRecordScope::new(|| {
                    Some(FrontingRecord {
                        mode: FrontingRecordMode::Background,
                        fronted: true,
                        purpose: FrontingRecordPurpose::NeedsFront,
                        restore: FrontingRecordRestore::Restored,
                        not_fronted_reason: None,
                        person_input_during_fronting: false,
                        preview_frames: 0,
                    })
                });
                writer.finalize_outcome(
                    committed,
                    &ActuationOutcome::NoAction {
                        refusal: cerebellum_computer::dispatch::DispatchError::DispatchStopped,
                    },
                    &Default::default(),
                )
            } else {
                writer.finalize_dispatched(
                    committed,
                    br#"{"outcome":"completed"}"#.to_vec(),
                    Vec::new(),
                )
            };
            result.send((finalized, start.elapsed())).unwrap();
        });
        let while_held = finished.recv_timeout(Duration::from_secs(1));
        release.send(()).unwrap();
        barrier.wait(None).unwrap();
        worker.join().unwrap();
        let (result, elapsed) = while_held.expect("the worker kept waiting for the writer");
        assert_eq!(result, Err(ComputerAuditError::BindingUnavailable));
        let (state, bytes) = plane
            .audit
            .request(move |audit| {
                Ok((
                    audit.read_obligation_audit(id)?.lifecycle,
                    audit.journal().export_bytes(),
                ))
            })
            .wait(None)
            .unwrap();
        assert_eq!(
            state,
            LifecycleState::Finalized,
            "the final was lost after the wait expired"
        );
        let entry = ComputerJournalCodec::decode_entry(&bytes).unwrap();
        let result = serde_json::from_value::<Vec<u8>>(entry["completed_result"].clone()).unwrap();
        let result = serde_json::from_slice::<Value>(&result).unwrap();
        if typed {
            assert_eq!(result["outcome"], "no_action");
            assert_eq!(result["fronting"]["restore"], "restored");
        } else {
            assert_eq!(result["outcome"], "completed");
        }
        assert!(
            elapsed >= Duration::from_millis(100),
            "finalization deferred without waiting for the writer"
        );
    }
}

fn audit_token(
    plane: &Plane,
    deadline: std::time::Instant,
) -> AuditToken<
    desk::TestRedactor,
    cerebellum_core::journal::ValidatedSeverityTaxonomy,
    cerebellum_core::journal::InMemoryJournalStorage,
> {
    super::super::audit_thread::token(
        plane.audit.clone(),
        Arc::new(cerebellum_computer::dispatch::OpenGate),
        deadline,
    )
}

#[test]
fn element_intent_timeout_settles_the_reserved_row_without_sending_input() {
    use super::super::element_actions::{ElementJournal, IntentRefused};
    use cerebellum_computer::dispatch::MutationGate;
    use cerebellum_core::journal::LifecycleState;
    use std::sync::{mpsc, Mutex};

    struct PausedCommit(Mutex<Option<Box<dyn FnOnce() + Send>>>);
    impl MutationGate for PausedCommit {
        fn begin_mutation(&self) -> bool {
            self.0.lock().unwrap().take().unwrap()();
            true
        }
        fn stopped(&self) -> bool {
            false
        }
    }

    let (plane, _) = rig();
    let audit = plane.audit.clone();
    let (release, stalled) = mpsc::channel::<()>();
    let gate = Arc::new(PausedCommit(Mutex::new(Some(Box::new(move || {
        audit.request(move |_| {
            stalled
                .recv_timeout(crate::test_support::HANG_GUARD)
                .unwrap();
            Ok(())
        });
    })))));
    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    let token = super::super::audit_thread::token(plane.audit.clone(), gate, deadline);
    let grant = desk::grant();
    let mut journal = ElementJournal::new(
        token,
        desk::identity(),
        ComputerCapability::PressElement,
        &grant,
    );
    let result = journal.intent(&grant, "e1", "AXPress", "button");
    release.send(()).unwrap();
    assert!(matches!(result, Err(IntentRefused::AuditUnavailable)));
    let lifecycle = || {
        plane
            .audit
            .request(|audit| Ok(audit.read_obligation_audit(1)?.lifecycle))
            .wait(None)
            .unwrap()
    };
    // The writer skips the timed-out commit, then puts its release at the
    // back of the queue, possibly after the first lifecycle read.
    let _ = lifecycle();
    assert_eq!(lifecycle(), LifecycleState::Rejected);
}

#[test]
fn image_custody_final_survives_a_stalled_writer_without_authorizing_release() {
    use cerebellum_computer::app_state::image::{ImageCustody, WindowImageCapture};
    use cerebellum_computer::app_state::{AuditImageCustody, ReadStateSummary};
    use cerebellum_computer::audit::ComputerJournalCodec;

    let (plane, _) = rig();
    let grant = desk::grant();
    let mut custody = AuditImageCustody {
        audit: &plane.audit,
        audit_deadline: None,
        identity: desk::identity(),
        now_ms: 10,
        summary: ReadStateSummary {
            grant_identity: grant.clone(),
            element_count: 7,
            unreadable_subtrees: 1,
        },
        finalized: false,
        capture_dispatch: None,
        image_evidence: &Default::default(),
    };
    let handle = custody.reserve().unwrap();
    let admission = custody.prepare(&handle).unwrap();
    custody.commit_capture(&handle).unwrap();
    custody
        .retain(
            admission,
            &WindowImageCapture {
                window_id: "9".into(),
                owning_pid: grant.pid,
                window_origin: (0.0, 0.0),
                window_points: (1.0, 1.0),
                captured_px: (1, 1),
                exact_axes: true,
                jpeg: vec![
                    0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01,
                    0x11, 0x00, 0xFF, 0xD9,
                ],
            },
            1,
            1,
        )
        .unwrap();
    let (release, stalled) = std::sync::mpsc::channel::<()>();
    let barrier = plane.audit.request(move |_| {
        stalled
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
        Ok(())
    });
    custody.audit_deadline = Some(std::time::Instant::now() + Duration::from_millis(100));
    let result = custody.finalize(handle);
    release.send(()).unwrap();
    assert!(result.is_err());
    assert!(!custody.finalized);
    barrier.wait(None).unwrap();
    let bytes = plane
        .audit
        .request(|audit| Ok(audit.journal().export_bytes()))
        .wait(None)
        .unwrap();
    let row = ComputerJournalCodec::decode_entry(&bytes).unwrap();
    let material = serde_json::from_value::<Vec<u8>>(row["completed_result"].clone()).unwrap();
    let result = serde_json::from_slice::<Value>(&material).unwrap();
    assert_eq!(result["image_returned"], false);
    assert_eq!(result["element_count"], 7);
}

#[test]
fn accepted_late_cleanup_is_written_after_shutdown_stops_waiters() {
    use cerebellum_computer::audit::{AuditShutdown, AuditWriter};

    let shutdown = Arc::new(AuditShutdown::default());
    let writer = AuditWriter::with_shutdown(desk::audit(), shutdown.clone());
    let (release, stalled) = std::sync::mpsc::channel::<()>();
    let barrier = writer.request(move |_| {
        stalled
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
        Ok(())
    });
    let report = audit_thread::queue_late_cleanup(
        &writer,
        desk::identity(),
        ComputerCapability::ReadState,
        json!({"cleanup":"restore", "restore":"restored"}),
    );
    shutdown.stop_waiting();
    assert!(!shutdown.drain(Duration::ZERO));
    release.send(()).unwrap();
    barrier.wait_for_completion().unwrap();
    report.wait_for_completion().unwrap();
    let row = writer
        .request(|audit| Ok(audit.journal().export_bytes()))
        .wait_for_completion()
        .unwrap();
    let row: Value = serde_json::from_slice(&row).unwrap();
    assert_eq!(row["phase"], "finalized");
    let material: Vec<u8> = serde_json::from_value(row["completed_result"].clone()).unwrap();
    let material: Value = serde_json::from_slice(&material).unwrap();
    assert_eq!(material["restore"], "restored");
}

fn action_descriptor() -> cerebellum_computer::audit::ComputerPlaneDescriptor {
    use cerebellum_computer::audit::{ComputerPlaneDescriptor, ObservationState};
    use cerebellum_computer::grounding::ContainmentRung;
    ComputerPlaneDescriptor::new(
        ComputerCapability::PressElement,
        ContainmentRung::PidStructural,
        ObservationState::HumanUnobserved,
    )
}

fn test_intent(grant: ProcessGrant) -> cerebellum_computer::audit::ActuationIntent {
    cerebellum_computer::audit::ActuationIntent {
        element: None,
        action: "press_element".into(),
        grant_identity: grant,
    }
}

fn commit_test_action(
    token: &mut impl cerebellum_computer::audit::ActuationAudit,
    grant: ProcessGrant,
) -> cerebellum_core::journal::DispatchCommitmentToken {
    let descriptor = action_descriptor();
    let reservation = token
        .reserve_actuation(desk::identity(), descriptor.clone())
        .unwrap();
    token
        .commit_intent(reservation, &descriptor, &test_intent(grant))
        .unwrap()
}
