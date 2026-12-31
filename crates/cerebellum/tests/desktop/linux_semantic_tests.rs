use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use cerebellum_computer::platform::vocabulary::validate_capability_result;
use cerebellum_linux::atspi::fixture::{disconnect_client, Effects, KeyboardFocus, TestAtspiBus};
use cerebellum_linux::{process_generation, ProcessGeneration, ProcessGenerationReading};
use subc_protocol::FrameType;
use tokio::sync::oneshot;

use super::tests::{bind_fixture, request};
use super::*;
use std::path::PathBuf;

fn fixture_proof(pid: u32) -> Result<VerifiedApp, IdentityRefusal> {
    let ProcessGenerationReading::Started {
        boot_id,
        start_ticks,
    } = process_generation(pid)
    else {
        return Err(IdentityRefusal::StaleReference);
    };
    let exe = format!("/proc/{pid}/exe");
    let metadata = std::fs::metadata(&exe).map_err(|_| IdentityRefusal::StaleReference)?;
    let path = std::fs::read_link(exe).map_err(|_| IdentityRefusal::StaleReference)?;
    Ok(VerifiedApp {
        generation: ProcessGeneration {
            pid,
            boot_id,
            start_ticks,
        },
        exe_device: metadata.dev(),
        exe_inode: metadata.ino(),
        path,
        subject: "dpkg:semantic-fixture".into(),
    })
}

fn fixture_daemon_image(pid: u32) -> Result<atspi::DaemonImage, IdentityRefusal> {
    Ok(atspi::DaemonImage {
        executable: fixture_proof(pid)?,
        deleted_library: false,
    })
}

// Most semantic fixtures test effects or consent, not installation. Supply
// their desktop names without installing packages in the operator's database.
fn fixture_desktop_names(app: &semantic::Application) -> Vec<DesktopName> {
    vec![DesktopName {
        name: app.name.clone(),
        id: format!("fixture-{}.desktop", app.pid),
    }]
}

type SessionControl = Arc<Mutex<Option<DesktopSession>>>;

fn rig(
    kind: SessionKind,
    accessibility: AccessibilityBus,
    native_proof: bool,
) -> (cerebellum::Planes, SessionControl) {
    rig_with(
        kind,
        accessibility,
        native_proof,
        Environment::new(),
        false,
        |_| {},
    )
}

fn rig_with_write_timing(
    kind: SessionKind,
    accessibility: AccessibilityBus,
    timing: Arc<std::sync::Mutex<WriteTimingForTest>>,
) -> cerebellum::Planes {
    rig_with(
        kind,
        accessibility,
        false,
        Environment::new(),
        false,
        |session| pretend_atspi_timing(session, timing),
    )
    .0
}

fn rig_with(
    kind: SessionKind,
    accessibility: AccessibilityBus,
    native_proof: bool,
    environment: Environment,
    fronting_reviewed: bool,
    configure: impl FnOnce(&mut LinuxSession),
) -> (cerebellum::Planes, SessionControl) {
    let admitted = Arc::new(
        [
            "list_apps",
            "read_state",
            "press_element",
            "write_text",
            "wait",
        ]
        .into_iter()
        .map(|action| format!("computer.{action}"))
        .collect(),
    );
    let mut session = linux_session(true, Arc::clone(&admitted));
    let desktop = Arc::new(Mutex::new(Some(DesktopSession {
        id: "semantic-fixture".into(),
        kind,
        locked: false,
        environment,
        accessibility: Some(accessibility),
    })));
    let reading = desktop.clone();
    pretend_session_reads(
        &mut session,
        Box::new(move || {
            let reading = reading.clone();
            Box::pin(async move {
                let desktop = reading.lock().await.clone();
                Ok(observed_desktop(
                    desktop.ok_or(session::NoSupportedSession)?,
                    None,
                    None,
                    PermissionLivenessReport::from_results([PermissionProbeResult {
                        service: PermissionService::Accessibility,
                        liveness: PermissionLiveness::Live,
                        responsible_process: "fixture".into(),
                        off_main: true,
                    }]),
                ))
            })
        }),
    );
    pretend_identity_reader(&mut session, Arc::new(IdentityReader::new().unwrap()));
    if !native_proof {
        pretend_app_identity(&mut session, fixture_proof);
        pretend_desktop_names(&mut session, Some(fixture_desktop_names));
        // The portable build runner mounts its root nosuid and does not ship
        // the dbus-daemon package record. Native fixtures use the real proof.
        pretend_daemon_image(&mut session, Arc::new(fixture_daemon_image));
    }
    configure(&mut session);
    let admitted = linux_admissions(&session).clone();
    let pointer_fronting = fronting_reviewed && takeover_reviewed(&session);
    let pointer_measurement = admitted.contains("computer.takeover_drag");
    let session = Arc::new(session);
    let driver_session = session.clone();
    let plane = ComputerPlane::with_synthetic_driver_and_result_schema_enforcement(
        ResultSchemaEnforcement::Withhold,
        move || scripted_linux_driver(&driver_session),
    )
    .with_app_state_source(Arc::new(Source(session.clone())))
    .with_fronting_bracket_admitted(fronting_reviewed)
    .with_app_use_fronting_admitted(fronting_reviewed)
    .with_takeover_pointer_fronting_admitted(pointer_fronting);
    let plane = if pointer_measurement {
        plane.with_measured_pointer_recovery_for_test()
    } else {
        plane
    };
    let mut planes = cerebellum::for_tests::desktop_planes(Arc::default(), None);
    planes.computer_admitted = admitted;
    planes.computer = Ok(Arc::new(with_scripted_linux_session(plane, session)));
    bind_fixture(&planes);
    (cerebellum::for_tests::install_cards(planes, 7, 1), desktop)
}

#[path = "linux_picture_tests.rs"]
mod picture_tests;

#[path = "linux_hidden_apps_tests.rs"]
mod hidden_apps_tests;

#[path = "linux_updated_app_tests.rs"]
mod updated_app_tests;

#[path = "linux_keyboard_tests.rs"]
mod keyboard_tests;

#[cfg(test)]
#[path = "linux_pointer_tests.rs"]
mod pointer_tests;

#[tokio::test]
async fn unproved_bus_cannot_claim_a_provable_app_pid() {
    let proved = TestAtspiBus::start().await;
    let unproved = TestAtspiBus::start().await;
    let _editor = proved.app("Granted fixture").await;
    let _other = unproved.app("Same process, unproved bus").await;
    let pid = std::process::id();
    let app = fixture_proof(pid).unwrap();
    let raw_bus = atspi::Bus::connect(&unproved.selected).await.unwrap();
    let claimed = raw_bus.applications().await.unwrap().pop().unwrap();
    assert_eq!(raw_bus.pid(&claimed).await.unwrap(), app.generation.pid);
    let reads_before_refusal = unproved.registry_reads();

    let unproved_pid = unproved.daemon_pid();
    let (planes, desktop) = rig_with(
        SessionKind::Wayland,
        proved.selected.clone(),
        false,
        Environment::new(),
        false,
        |session| {
            pretend_daemon_image(
                session,
                Arc::new(move |pid| {
                    if pid == unproved_pid {
                        Err(IdentityRefusal::PackageChecksumUnavailable)
                    } else {
                        fixture_daemon_image(pid)
                    }
                }),
            );
        },
    );
    let granted = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Granted fixture"}),
        || {},
    )
    .await;
    assert_eq!(granted["outcome"], "completed", "{granted}");
    let grants = planes.management.apps.computer_grants().agent_grants();
    assert!(grants
        .live_rows(None, grants.now_ms())
        .unwrap()
        .iter()
        .any(|row| {
            row.subject == cerebellum::agent_grants::GrantSubject::App(app.subject.clone())
        }));

    desktop.lock().await.as_mut().unwrap().accessibility = Some(unproved.selected.clone());
    let listed = wire(&planes, "list_apps", json!({})).await;
    assert_eq!(listed["reason"], "no_supported_session", "{listed}");
    assert_eq!(unproved.registry_reads(), reads_before_refusal);
}

#[tokio::test]
async fn slow_atspi_proof_is_off_the_reader_and_reused_only_for_the_same_daemon() {
    use std::os::unix::fs::DirBuilderExt;

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let directory = PathBuf::from(format!("/tmp/ck-atspi-reproof-{}", std::process::id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let scratch = Scratch(directory);
    let socket = scratch.0.join("bus");
    let address = format!("unix:path={}", socket.display());
    let first = TestAtspiBus::start_at(Some(&address)).await;
    let editor = first.app("Cold fixture").await;
    let proofs = Arc::new(AtomicUsize::new(0));
    let count = proofs.clone();
    let (planes, desktop) = rig_with(
        SessionKind::Wayland,
        first.selected.clone(),
        false,
        Environment::new(),
        false,
        |session| {
            pretend_daemon_image(
                session,
                Arc::new(move |pid| {
                    count.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(SESSION_READ_LIMIT + Duration::from_millis(100));
                    fixture_daemon_image(pid)
                }),
            );
        },
    );
    let session = linux_session_for(planes.computer.as_ref().unwrap()).unwrap();
    assert!(session
        .arrival_refusal(ComputerCapability::ListApps)
        .await
        .is_none());
    assert_eq!(proofs.load(Ordering::SeqCst), 0);
    let cold = wire(&planes, "list_apps", json!({})).await;
    assert_eq!(cold["outcome"], "completed", "{cold}");
    assert!(cold.to_string().contains("Cold fixture"), "{cold}");
    assert_eq!(proofs.load(Ordering::SeqCst), 1);
    let warm = wire(&planes, "list_apps", json!({})).await;
    assert_eq!(warm["outcome"], "completed", "{warm}");
    assert_eq!(proofs.load(Ordering::SeqCst), 1);

    let first_pid = first.daemon_pid();
    drop(editor);
    drop(first);
    match std::fs::remove_file(&socket) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("removing the exited daemon's socket: {error}"),
    }
    let replacement = TestAtspiBus::start_at(Some(&address)).await;
    assert_eq!(replacement.selected.address, address);
    assert_ne!(replacement.daemon_pid(), first_pid);
    let _editor = replacement.app("Replacement fixture").await;
    desktop.lock().await.as_mut().unwrap().accessibility = Some(replacement.selected.clone());
    let listed = wire(&planes, "list_apps", json!({})).await;
    assert_eq!(listed["outcome"], "completed", "{listed}");
    assert!(
        listed.to_string().contains("Replacement fixture"),
        "{listed}"
    );
    assert_eq!(proofs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_new_atspi_connection_to_the_same_daemon_gets_its_own_proof() {
    let fixture = TestAtspiBus::start().await;
    let _editor = fixture.app("Reconnected fixture").await;
    let proofs = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&proofs);
    let (planes, _) = rig_with(
        SessionKind::Wayland,
        fixture.selected.clone(),
        false,
        Environment::new(),
        false,
        |session| {
            pretend_daemon_image(
                session,
                Arc::new(move |pid| {
                    count.fetch_add(1, Ordering::SeqCst);
                    fixture_daemon_image(pid)
                }),
            );
        },
    );
    let session = linux_session_for(planes.computer.as_ref().unwrap()).unwrap();
    let before = refresh_session(session).await.unwrap().0;
    assert_eq!(
        refresh_session(session).await.unwrap().0.serial(),
        before.serial()
    );
    assert_eq!(proofs.load(Ordering::SeqCst), 1);

    disconnect_client(before.bus().unwrap()).await;
    assert!(
        !can_discover_session(session).await,
        "the disconnected epoch must be cleared first"
    );
    let listed = wire(&planes, "list_apps", json!({})).await;
    assert!(
        listed.to_string().contains("Reconnected fixture"),
        "{listed}"
    );
    let after = refresh_session(session).await.unwrap().0;
    assert_ne!(before.serial(), after.serial());
    assert!(
        before.same_session_as(&after),
        "the daemon tuple, address and GetId did not change"
    );
    assert_eq!(proofs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn pending_candidate_atspi_proof_makes_no_app_calls_and_cannot_publish_after_timeout() {
    use cerebellum_permissions::test_support::HANG_GUARD;

    let bus = TestAtspiBus::start().await;
    let editor = bus.app("After proof fixture").await;
    let (proof_started, started) = oneshot::channel();
    let (resume, finish) = std::sync::mpsc::channel();
    let blocked = std::sync::Mutex::new(Some((proof_started, finish)));
    let proofs = Arc::new(AtomicUsize::new(0));
    let count = proofs.clone();
    let (planes, _) = rig_with(
        SessionKind::Wayland,
        bus.selected.clone(),
        false,
        Environment::new(),
        false,
        |session| {
            pretend_daemon_image(
                session,
                Arc::new(move |pid| {
                    count.fetch_add(1, Ordering::SeqCst);
                    if let Some((started, finish)) = blocked.lock().unwrap().take() {
                        started.send(()).unwrap();
                        finish.recv_timeout(HANG_GUARD).unwrap();
                    }
                    fixture_daemon_image(pid)
                }),
            );
        },
    );
    let session = linux_session_for(planes.computer.as_ref().unwrap()).unwrap();
    let inventory = wire(&planes, "list_apps", json!({}));
    tokio::pin!(inventory);
    tokio::select! {
        started = tokio::time::timeout(HANG_GUARD, started) => started.unwrap().unwrap(),
        reply = &mut inventory => panic!("call completed before the proof started: {reply}"),
    }
    assert_eq!(bus.registry_reads(), 0);
    assert_eq!(editor.effects.root_name_reads.load(Ordering::SeqCst), 0);
    let refused = tokio::time::timeout(HANG_GUARD, inventory).await.unwrap();
    assert_eq!(refused["reason"], "no_supported_session", "{refused}");
    assert_eq!(bus.registry_reads(), 0);
    assert_eq!(editor.effects.root_name_reads.load(Ordering::SeqCst), 0);

    resume.send(()).unwrap();
    // This lock is held until the worker has finished. Waiting for it makes
    // the cache assertion observe the late result, not race the proof.
    assert!(
        !tokio::time::timeout(HANG_GUARD, daemon_proof_pending(session))
            .await
            .unwrap()
    );
    assert_eq!(bus.registry_reads(), 0);
    let retry = wire(&planes, "list_apps", json!({})).await;
    assert!(retry.to_string().contains("After proof fixture"), "{retry}");
    assert_eq!(proofs.load(Ordering::SeqCst), 2);
    assert!(bus.registry_reads() > 0);
    assert!(editor.effects.root_name_reads.load(Ordering::SeqCst) > 0);
}

#[test]
fn daemon_pid_namespace_refuses_different_or_unreadable_ids() {
    let local = PidNamespace {
        device: 7,
        inode: 9,
    };
    let other_device = PidNamespace { device: 8, ..local };
    let other_inode = PidNamespace { inode: 10, ..local };
    assert_eq!(
        require_daemon_pid_namespace(Some(local), Some(local)),
        Ok(())
    );
    for (daemon, caller) in [
        (Some(other_device), Some(local)),
        (Some(other_inode), Some(local)),
        (None, Some(local)),
        (Some(local), None),
        (None, None),
    ] {
        assert_eq!(
            require_daemon_pid_namespace(daemon, caller),
            Err(IdentityRefusal::AppIdentityUnproven)
        );
    }
}

async fn assert_candidate_has_no_registry_or_app_traffic(
    readings: DaemonReadings,
    expected_proofs: usize,
) {
    let fixture = TestAtspiBus::start().await;
    let editor = fixture.app("Unadmitted fixture").await;
    let proofs = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&proofs);
    let (planes, _) = rig_with(
        SessionKind::Wayland,
        fixture.selected.clone(),
        false,
        Environment::new(),
        false,
        |session| {
            pretend_daemon_readings(session, Arc::new(readings));
            pretend_daemon_image(
                session,
                Arc::new(move |pid| {
                    count.fetch_add(1, Ordering::SeqCst);
                    fixture_daemon_image(pid)
                }),
            );
        },
    );
    let result = wire(&planes, "list_apps", json!({})).await;
    assert_eq!(result["reason"], "no_supported_session", "{result}");
    assert_eq!(proofs.load(Ordering::SeqCst), expected_proofs);
    assert_eq!(fixture.registry_reads(), 0);
    assert_eq!(editor.effects.root_name_reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn atspi_deleted_library_refuses_with_restart_remedy() {
    use std::{fs, os::unix::fs::DirBuilderExt, path::Path};

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let scratch = Scratch(PathBuf::from(format!(
        "/tmp/ck-atspi-lib-{}",
        std::process::id()
    )));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&scratch.0)
        .unwrap();
    // Reuse a library already loaded by this test process. Only the private
    // copy is loaded into the fixture bus and replaced below.
    let maps = fs::read_to_string("/proc/self/maps").unwrap();
    let source = maps
        .lines()
        .filter_map(|line| line.split_ascii_whitespace().last())
        .map(Path::new)
        .find(|path| {
            path.is_absolute()
                && matches!(
                    path.file_name().and_then(|name| name.to_str()),
                    Some("libgcc_s.so.1" | "libm.so.6")
                )
        })
        .expect("the test process maps a Linux support library");
    let library = scratch.0.join("fixture.so");
    fs::copy(source, &library).unwrap();

    let fixture = TestAtspiBus::start_with_library(&library).await;
    let replacement = scratch.0.join("replacement.so");
    fs::copy(&library, &replacement).unwrap();
    fs::rename(replacement, &library).unwrap();

    for (broken, expected) in [
        (false, "session_restart_required"),
        (true, "no_supported_session"),
    ] {
        let library = library.clone();
        let (planes, _) = rig_with(
            SessionKind::Wayland,
            fixture.selected.clone(),
            false,
            Environment::new(),
            false,
            |session| {
                pretend_daemon_image(
                    session,
                    Arc::new(move |pid| {
                        // This runner cannot prove package ownership or put the
                        // fixture library under a protected system mount. Use the
                        // daemon's real kernel mapping as the injected reading.
                        let maps = fs::read_to_string(format!("/proc/{pid}/maps")).unwrap();
                        let deleted = format!("{} (deleted)", library.display());
                        assert!(maps.lines().any(|line| line.ends_with(&deleted)
                            && line
                                .split_ascii_whitespace()
                                .nth(1)
                                .is_some_and(|mode| mode.contains('x'))));
                        if broken {
                            return Err(IdentityRefusal::ExecutableMappingUnverifiable);
                        }
                        Ok(atspi::DaemonImage {
                            executable: fixture_proof(pid)?,
                            deleted_library: true,
                        })
                    }),
                );
            },
        );
        let result = wire(&planes, "list_apps", json!({})).await;
        assert_eq!(result["reason"], expected, "{result}");
        if !broken {
            assert_eq!(result["remedy"], "A system update changed the desktop's accessibility service. Sign out and back in, then try again.");
        }
        validate_capability_result("computer.list_apps", &result).unwrap();
        assert_eq!(fixture.registry_reads(), 0);
    }
}

#[tokio::test]
async fn atspi_procfs_pid_numbering_refusal_stops_registry_and_app_reads() {
    for procfs_ids in [
        (|_: &atspi::Bus| Some(vec![std::process::id(), std::process::id()]))
            as fn(&atspi::Bus) -> _,
        |_| Some(vec![std::process::id() + 1]),
        |_| Some(Vec::new()),
        |_| None,
    ] {
        assert_candidate_has_no_registry_or_app_traffic(
            DaemonReadings {
                procfs_ids,
                ..Default::default()
            },
            0,
        )
        .await;
    }
}

#[tokio::test]
async fn atspi_daemon_namespace_refusal_stops_registry_and_app_reads() {
    let readings = DaemonReadings {
        daemon_namespace: |bus| {
            bus.read_local_pid_namespace()
                .ok()
                .map(|local| PidNamespace {
                    inode: local.inode ^ 1,
                    ..local
                })
        },
        ..Default::default()
    };
    assert_candidate_has_no_registry_or_app_traffic(readings, 0).await;
    let unreadable = DaemonReadings {
        local_namespace: |_| None,
        ..Default::default()
    };
    assert_candidate_has_no_registry_or_app_traffic(unreadable, 0).await;
}

#[tokio::test]
async fn atspi_post_proof_daemon_change_stops_registry_and_app_reads() {
    let changed = DaemonReadings {
        generation_after_proof: |_| Some("different generation".into()),
        ..Default::default()
    };
    assert_candidate_has_no_registry_or_app_traffic(changed, 1).await;
    let unreadable = DaemonReadings {
        generation_after_proof: |_| None,
        ..Default::default()
    };
    assert_candidate_has_no_registry_or_app_traffic(unreadable, 1).await;
}

#[tokio::test]
async fn atspi_epoch_replacement_during_cold_proof_is_not_admitted() {
    let first = TestAtspiBus::start().await;
    let replacement = TestAtspiBus::start().await;
    let _editor = replacement.app("Replacement fixture").await;
    let (proof_started, started) = oneshot::channel();
    let (resume, finish_proof) = std::sync::mpsc::channel();
    let blocked = std::sync::Mutex::new(Some((proof_started, finish_proof)));
    let (planes, desktop) = rig_with(
        SessionKind::Wayland,
        first.selected.clone(),
        false,
        Environment::new(),
        false,
        |session| {
            pretend_daemon_image(
                session,
                Arc::new(move |pid| {
                    if let Some((proof_started, finish_proof)) = blocked.lock().unwrap().take() {
                        proof_started.send(()).unwrap();
                        finish_proof
                            .recv_timeout(cerebellum_permissions::test_support::HANG_GUARD)
                            .unwrap();
                    }
                    fixture_daemon_image(pid)
                }),
            );
        },
    );
    let session = linux_session_for(planes.computer.as_ref().unwrap()).unwrap();
    let change = async {
        tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, started)
            .await
            .unwrap()
            .unwrap();
        // Arrival is independent of the blocked proof and must still read the
        // changed desktop while the serving call still waits for the proof.
        desktop.lock().await.as_mut().unwrap().accessibility = Some(replacement.selected.clone());
        assert!(session
            .arrival_refusal(ComputerCapability::ListApps)
            .await
            .is_none());
        resume.send(()).unwrap();
    };
    let (listed, ()) = tokio::join!(wire(&planes, "list_apps", json!({})), change);
    assert_eq!(listed["reason"], "no_supported_session", "{listed}");
    assert!(!daemon_proof_pending(session).await);

    let retry = wire(&planes, "list_apps", json!({})).await;
    assert!(retry.to_string().contains("Replacement fixture"), "{retry}");
}

#[tokio::test]
async fn text_floor_verdicts_share_ancestors_only_within_one_read() {
    use cerebellum_computer::app_state::source::{ElementValue, RawAppState, ReadBounds};

    let bus = TestAtspiBus::start().await;
    let editor = bus.app("Floor Editor").await;
    let (planes, _) = rig(SessionKind::Wayland, bus.selected.clone(), false);
    let marker = "fixture floor value";
    *editor.effects.text.lock().unwrap() = marker.into();
    let session = linux_session_for(planes.computer.as_ref().unwrap()).unwrap();
    let (grant, _) = select_app(session, "Floor Editor", true).await.unwrap();
    let read = || {
        let source = Source(session.clone());
        let grant = grant.clone();
        tokio::task::spawn_blocking(move || source.read_tree(&grant, None, ReadBounds::default()))
    };
    let check = |state: RawAppState, clear: bool| {
        let children = &state.roots[0].children;
        for field in [
            "Message",
            "Unknown role",
            "Password",
            "Payment",
            "Card child",
            "Unknown field",
        ] {
            let expected = if clear && matches!(field, "Message" | "Unknown role") {
                ElementValue::Text(marker.into())
            } else {
                ElementValue::Absent
            };
            let actual = children
                .iter()
                .chain(children.iter().flat_map(|node| &node.children))
                .find(|node| node.title.as_deref() == Some(field))
                .unwrap();
            assert_eq!(actual.value, expected, "{field}");
        }
    };
    check(read().await.unwrap().unwrap(), true);
    assert_eq!(editor.effects.window_parent_reads.load(Ordering::SeqCst), 1);

    editor.effects.window_payment.store(true, Ordering::SeqCst);
    check(read().await.unwrap().unwrap(), false);
}

/// The label has no text to read, so all its questions are independent. The
/// other six must arrive while the one about its state is still unanswered.
#[tokio::test]
async fn a_tree_read_asks_one_elements_questions_together_and_once_each() {
    use cerebellum_computer::app_state::source::ReadBounds;

    let bus = TestAtspiBus::start().await;
    let editor = bus.app("Question Editor").await;
    let (planes, _) = rig(SessionKind::Wayland, bus.selected.clone(), false);
    let session = linux_session_for(planes.computer.as_ref().unwrap()).unwrap();
    let (grant, _) = select_app(session, "Question Editor", true).await.unwrap();
    let before = editor.effects.label_questions.load(Ordering::SeqCst);
    let questions = || editor.effects.label_questions.load(Ordering::SeqCst) - before;

    let (requested, release) = editor.effects.hold_next_label_state();
    let source = Source(session.clone());
    let read =
        tokio::task::spawn_blocking(move || source.read_tree(&grant, None, ReadBounds::default()));
    requested.await.unwrap();
    tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, async {
        while questions() < 6 {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the other questions waited for the state");
    release.send(()).expect("the state is still awaited");

    let state = read.await.unwrap().unwrap();
    let label = state.roots[0]
        .children
        .iter()
        .find(|node| node.title.as_deref() == Some("Awaiting"))
        .expect("the held label is still read");
    assert_eq!(label.role.as_deref(), Some("label"));
    assert_eq!(questions(), 6, "each question is asked once");
}

async fn wire(planes: &cerebellum::Planes, action: &str, args: Value) -> Value {
    wire_observing_consent(planes, action, args, || {
        panic!("unexpected consent for {action}")
    })
    .await
}

async fn wire_observing_consent(
    planes: &cerebellum::Planes,
    action: &str,
    args: Value,
    before_consent: impl FnMut(),
) -> Value {
    wire_with_decision(planes, action, args, "allow_30m", before_consent).await
}

async fn wire_with_decision(
    planes: &cerebellum::Planes,
    action: &str,
    args: Value,
    decision: &str,
    mut before_consent: impl FnMut(),
) -> Value {
    static NEXT: AtomicU64 = AtomicU64::new(100);
    let name = format!("computer.{action}");
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    cerebellum::handle_frame_for_test(
        request(NEXT.fetch_add(1, Ordering::Relaxed), &name, args),
        &tx,
        planes,
    )
    .await
    .unwrap();
    tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, async {
        loop {
            let service = cerebellum::for_tests::consent_service(planes).unwrap();
            tokio::select! {
                question = service.card(7, 1) => {
                    before_consent();
                    assert!(service.answer(question.header.corr, cerebellum::cingulate_client::ScriptedAnswer::Answered(json!({"decision":decision}))));
                }
                frame = rx.recv() => {
                    let frame = frame.unwrap();
                    let reply: Value = serde_json::from_slice(&frame.body).unwrap();
                    assert_eq!(frame.header.ty, FrameType::Response, "{reply}");
                    validate_capability_result(&name, &reply).unwrap();
                    return reply;
                }
            }
        }
    }).await.expect("Linux semantic call failed to settle")
}

fn state_text(reply: &Value) -> &str {
    assert_eq!(reply["outcome"], "completed", "{reply}");
    reply["state_text"].as_str().unwrap()
}

fn element(reply: &Value, name: &str) -> String {
    state_text(reply)
        .lines()
        .find(|line| line.contains(name))
        .unwrap_or_else(|| panic!("{name} missing from {reply}"))
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned()
}

fn wait_args(app: &str, timeout_ms: u32) -> Value {
    json!({"app":app, "predicate":{"kind":"element_present", "element":{"RoleAndTitle":{"role":"label","title":"Ready"}}}, "timeout_ms":timeout_ms})
}

async fn poll_started(effects: &Effects, baseline: usize) {
    tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, async {
        while effects.polls.load(Ordering::SeqCst) <= baseline {
            effects.polled.notified().await;
        }
    })
    .await
    .expect("the authorized fixture was not polled");
}

#[tokio::test]
async fn linux_same_process_gtk_theme_peer_does_not_hide_the_qt_editor() {
    use cerebellum_linux::atspi::fixture::{EditorContainer, KeyboardEditorView};

    let bus = TestAtspiBus::start().await;
    let gtk = bus.app("Kate Fixture").await;
    gtk.effects.empty_root.store(true, Ordering::SeqCst);
    let qt = bus.app("Kate Fixture").await;
    assert!(qt
        .effects
        .keyboard_editor_view
        .set(KeyboardEditorView {
            toolkit: "Qt",
            container: EditorContainer::Panel,
        })
        .is_ok());
    let (planes, _) = rig(SessionKind::X11, bus.selected.clone(), false);

    let reply = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Kate Fixture"}),
        || {},
    )
    .await;

    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert!(state_text(&reply).contains("button Apply"), "{reply}");
}

#[tokio::test]
async fn linux_same_process_daemon_pid_without_full_credentials_refuses_the_app() {
    let bus = TestAtspiBus::start().await;
    let _editor = bus.app("Kate Fixture").await;
    let gtk = bus.app("Kate Fixture").await;
    let root = atspi::Object {
        peer: gtk.peer().to_owned(),
        path: atspi::ROOT.into(),
    };
    let _failure = bus.fail_credentials_for(&gtk);
    let reader = atspi::Bus::connect(&bus.selected).await.unwrap();
    assert_eq!(reader.pid(&root).await, Err(atspi::Error::Unreadable));
    assert_eq!(reader.unix_pid(&root).await, Ok(std::process::id()));
    let (planes, _) = rig(SessionKind::X11, bus.selected.clone(), false);

    let reply = wire(&planes, "read_state", json!({"target":"Kate Fixture"})).await;

    assert_eq!(reply["outcome"], "targets_unreadable", "{reply}");
    assert_eq!(reply["reason"], "accessibility_tree_unavailable", "{reply}");
}

fn keep_fixture_clock_paused() -> std::sync::mpsc::Sender<()> {
    let (done, finished) = std::sync::mpsc::channel();
    // A blocking task prevents Tokio from auto-advancing past an outstanding
    // D-Bus reply. Stop preventing it at the real hang guard even if the test
    // gets stuck, so the wire helper's timeout can report the failure.
    tokio::task::spawn_blocking(move || {
        let _ = finished.recv_timeout(cerebellum_permissions::test_support::HANG_GUARD);
    });
    done
}

async fn resume_fixture_clock() {
    // AT-SPI sets absolute deadlines on the standard monotonic clock.
    let now = Instant::from_std(std::time::Instant::now());
    tokio::time::advance(now.saturating_duration_since(Instant::now())).await;
    tokio::time::resume();
}

async fn await_current_focus_request(
    effects: &Arc<Effects>,
    timing: &std::sync::Mutex<WriteTimingForTest>,
    write: Pin<&mut impl Future<Output = Value>>,
) -> oneshot::Sender<()> {
    let (arm, held) = oneshot::channel();
    let effects = Arc::clone(effects);
    timing.lock().unwrap().before_current_focus = Some(Box::new(move || {
        let _ = arm.send(effects.hold_next_label_state());
    }));
    tokio::select! {
        release = async {
            let (requested, release) = held.await.expect("current focus checkpoint was dropped");
            requested.await.expect("the fixture dropped the current focus read");
            release
        } => release,
        reply = write => panic!("the write never read current focus: {reply}"),
    }
}

async fn normal_clock_refuses_held_focus() {
    let _clock = keep_fixture_clock_paused();
    let bus = TestAtspiBus::start().await;
    let editor = bus.app("Semantic Editor").await;
    let other = bus.app("Unrelated Editor").await;
    other.effects.window_inactive.store(true, Ordering::SeqCst);
    let timing = Arc::default();
    let planes = rig_with_write_timing(
        SessionKind::Wayland,
        bus.selected.clone(),
        Arc::clone(&timing),
    );
    let read = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Semantic Editor"}),
        || {},
    )
    .await;
    let entry = element(&read, "Message");
    let write = wire(
        &planes,
        "write_text",
        json!({"element_id":entry,"text":"must not post","write_mode":"replace_value"}),
    );
    tokio::pin!(write);
    let release = await_current_focus_request(&editor.effects, &timing, write.as_mut()).await;
    // The earlier state read recorded focus, and the write already checked
    // the addressed element's ancestry. Catch up to the standard clock used
    // to set the AT-SPI deadline, then let that timer expire on current focus.
    resume_fixture_clock().await;
    let refused = write.await;
    assert_eq!(refused["outcome"], "secure_field_refused", "{refused}");
    assert_eq!(refused["reason"], "focus_unreadable", "{refused}");
    assert_eq!(editor.effects.posts.load(Ordering::SeqCst), 0);
    let _ = release.send(());
}

#[tokio::test(start_paused = true)]
async fn linux_semantic_wire_uses_exact_peer_and_applies_addressed_floors() {
    let _clock = keep_fixture_clock_paused();
    for kind in [SessionKind::X11, SessionKind::Wayland] {
        let bus = TestAtspiBus::start().await;
        let editor = bus.app("Semantic Editor").await;
        let other = bus.app("Unrelated Editor").await;
        // The two fixture connections share this test's PID, but only the editor is active.
        other.effects.window_inactive.store(true, Ordering::SeqCst);
        let timing = Arc::default();
        let planes = rig_with_write_timing(kind, bus.selected.clone(), Arc::clone(&timing));
        let listed = wire(&planes, "list_apps", json!({})).await;
        assert_eq!(listed["outcome"], "completed", "{listed}");
        assert!(listed.to_string().contains("Semantic Editor"), "{listed}");

        let first =
            wire_observing_consent(&planes, "wait", wait_args("Semantic Editor", 350), || {
                assert_eq!(editor.effects.polls.load(Ordering::SeqCst), 0);
            })
            .await;
        assert_eq!(first["outcome"], "timeout", "{first}");
        assert_eq!(other.effects.polls.load(Ordering::SeqCst), 0);
        let baseline = editor.effects.polls.load(Ordering::SeqCst);
        let other_changed = async {
            poll_started(&editor.effects, baseline).await;
            other.effects.ready.store(true, Ordering::SeqCst);
        };
        let (waited, ()) = tokio::join!(
            wire(&planes, "wait", wait_args("Semantic Editor", 350)),
            other_changed
        );
        assert_eq!(waited["outcome"], "timeout", "{waited}");

        let filtered = wire(
            &planes,
            "read_state",
            json!({"target":"Semantic Editor","role_filter":"button"}),
        )
        .await;
        assert!(state_text(&filtered).contains("button Apply"), "{filtered}");
        assert!(!state_text(&filtered).contains("no open window"));
        let read = wire(&planes, "read_state", json!({"target":"Semantic Editor"})).await;
        let entry = element(&read, "Message");
        let button = element(&read, "Apply");
        let write = wire(
            &planes,
            "write_text",
            json!({"element_id": entry, "text":"Hello 🦀", "write_mode":"replace_value"}),
        );
        let written = if kind == SessionKind::Wayland {
            tokio::pin!(write);
            let release =
                await_current_focus_request(&editor.effects, &timing, write.as_mut()).await;
            // Keep this reply held until an independent call with a live
            // clock hits the production focus deadline. The paused clock
            // lets the original write finish when its peer finally replies.
            tokio::task::spawn_blocking(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .start_paused(true)
                    .build()
                    .unwrap()
                    .block_on(normal_clock_refuses_held_focus());
            })
            .await
            .unwrap();
            release.send(()).expect("the held focus reply was dropped");
            write.await
        } else {
            write.await
        };
        let WriteTimingForTest {
            setter_ack, settle, ..
        } = *timing.lock().unwrap();
        assert_eq!(
            written["effect_status"], "effect_observed",
            "{kind:?} write: {} fixture posts; setter acknowledgement {setter_ack:?}; settle loop {settle:?}; reply {written}",
            editor.effects.posts.load(Ordering::SeqCst),
        );
        assert_eq!(*editor.effects.text.lock().unwrap(), "Hello 🦀");
        assert!(other.effects.text.lock().unwrap().is_empty());
        let pressed = wire(&planes, "press_element", json!({"element_id":button})).await;
        assert_eq!(pressed["outcome"], "completed", "{pressed}");
        assert!(editor.effects.ready.load(Ordering::SeqCst));
        assert_eq!(other.effects.posts.load(Ordering::SeqCst), 0);
        assert_eq!(
            wire(&planes, "wait", wait_args("Semantic Editor", 700)).await["outcome"],
            "predicate_satisfied"
        );

        editor.effects.unreadable_role.store(true, Ordering::SeqCst);

        for (field, reason) in [
            ("Password", "secure_field_focused"),
            ("Payment", "secure_field_focused"),
            ("Card child", "secure_field_focused"),
            ("Unknown field", "focus_unreadable"),
            ("Unknown role", "focus_unreadable"),
        ] {
            let element_id = element(&read, field);
            for (action, args) in [
                ("press_element", json!({"element_id":element_id})),
                (
                    "write_text",
                    json!({"element_id":element_id,"text":"blocked","write_mode":"replace_value"}),
                ),
            ] {
                let reply = wire(&planes, action, args).await;
                assert_eq!(reply["outcome"], "secure_field_refused", "{reply}");
                assert_eq!(reply["reason"], reason, "{reply}");
            }
        }
        *editor.effects.text.lock().unwrap() = "changed outside cerebellum".into();
        let changed = wire(
            &planes,
            "write_text",
            json!({"element_id":entry,"text":"must not overwrite","write_mode":"replace_value"}),
        )
        .await;
        assert_eq!(changed["outcome"], "state_changed_by_person", "{changed}");
        assert_eq!(changed["reason"], "readback_mismatch", "{changed}");
        assert_eq!(
            *editor.effects.text.lock().unwrap(),
            "changed outside cerebellum"
        );
        editor.effects.entry_payment.store(true, Ordering::SeqCst);
        let changed = wire(
            &planes,
            "write_text",
            json!({"element_id":entry,"text":"blocked","write_mode":"replace_value"}),
        )
        .await;
        assert_eq!(changed["reason"], "secure_field_focused", "{changed}");
        assert_eq!(editor.effects.posts.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn linux_semantic_press_after_slow_post_write_focus_read() {
    let _clock = keep_fixture_clock_paused();
    let bus = TestAtspiBus::start().await;
    let editor = bus.app("Semantic Editor").await;
    let other = bus.app("Unrelated Editor").await;
    other.effects.window_inactive.store(true, Ordering::SeqCst);
    let (planes, _) = rig(SessionKind::X11, bus.selected.clone(), false);
    let read = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Semantic Editor"}),
        || {},
    )
    .await;
    let entry = element(&read, "Message");
    let button = element(&read, "Apply");

    write_with_slow_post_write_focus(&planes, &editor.effects, &entry).await;

    let pressed = wire(&planes, "press_element", json!({"element_id":button})).await;
    assert_eq!(pressed["outcome"], "completed", "{pressed}");
    assert_eq!(editor.effects.posts.load(Ordering::SeqCst), 2);
    assert_eq!(other.effects.posts.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn linux_semantic_press_refuses_focus_change_after_slow_post_write_focus_read() {
    let _clock = keep_fixture_clock_paused();
    let bus = TestAtspiBus::start().await;
    let editor = bus.app("Semantic Editor").await;
    let (planes, _) = rig(SessionKind::X11, bus.selected.clone(), false);
    let read = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Semantic Editor"}),
        || {},
    )
    .await;
    let entry = element(&read, "Message");
    let button = element(&read, "Apply");

    write_with_slow_post_write_focus(&planes, &editor.effects, &entry).await;
    *editor.effects.keyboard_focus.lock().unwrap() = Some(Box::new(|| KeyboardFocus::None));

    let pressed = wire(&planes, "press_element", json!({"element_id":button})).await;
    assert_eq!(pressed["outcome"], "state_changed_by_person", "{pressed}");
    assert_eq!(pressed["reason"], "focus_changed", "{pressed}");
    assert_eq!(editor.effects.posts.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn linux_semantic_press_refuses_when_fresh_focus_read_times_out() {
    let _clock = keep_fixture_clock_paused();
    let bus = TestAtspiBus::start().await;
    let editor = bus.app("Semantic Editor").await;
    let (planes, _) = rig(SessionKind::X11, bus.selected.clone(), false);
    let read = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Semantic Editor"}),
        || {},
    )
    .await;
    let button = element(&read, "Apply");

    // Hold all label state replies: focus can be sampled before the press
    // checks it again at dispatch.
    let gate = editor
        .effects
        .label_state_gate
        .get_or_init(|| tokio::sync::Semaphore::new(0));
    let press = wire(&planes, "press_element", json!({"element_id":button}));
    tokio::pin!(press);
    tokio::select! {
        () = editor.effects.label_state_held.notified() => {},
        reply = &mut press => panic!("the press did not reach a held focus read: {reply}"),
    }
    resume_fixture_clock().await;
    let refused = press.await;
    gate.close();
    assert_eq!(refused["outcome"], "secure_field_refused", "{refused}");
    assert_eq!(refused["reason"], "focus_unreadable", "{refused}");
    assert_eq!(editor.effects.posts.load(Ordering::SeqCst), 0);
}

async fn await_label_state_request(
    requested: oneshot::Receiver<()>,
    write: Pin<&mut impl Future<Output = Value>>,
) {
    tokio::select! {
        requested = requested => requested.expect("the fixture dropped the held label read"),
        reply = write => panic!("the write finished before reading the held label: {reply}"),
    }
}

async fn write_with_slow_post_write_focus(
    planes: &cerebellum::Planes,
    effects: &Arc<Effects>,
    entry: &str,
) {
    let readback = effects
        .text_read_gate_after_post
        .get_or_init(|| tokio::sync::Semaphore::new(0));
    let write = wire(
        planes,
        "write_text",
        json!({"element_id":entry,"text":"Hello 🦀","write_mode":"replace_value"}),
    );
    tokio::pin!(write);
    tokio::select! {
        () = effects.text_read_held.notified() => {},
        reply = &mut write => panic!("the write never reached post-setter readback: {reply}"),
    }

    // Arm the hold before releasing the value read, so it only catches a
    // post-write focus sample. Holding the label does not lock the entry.
    let (requested, release) = effects.hold_next_label_state();
    readback.close();
    await_label_state_request(requested, write.as_mut()).await;

    // The next tree read can reach the label only after the short focus
    // sample gave up. Pause again there, before releasing either reply, so
    // the write's full tree and the following press don't race the clock.
    let (next_requested, next_release) = effects.hold_next_label_state();
    resume_fixture_clock().await;
    await_label_state_request(next_requested, write.as_mut()).await;
    tokio::time::pause();
    release
        .send(())
        .expect("the timed-out label reply was dropped");
    next_release
        .send(())
        .expect("the next label reply was dropped");
    let written = write.await;
    assert_eq!(written["outcome"], "completed", "{written}");
    assert_eq!(written["effect_status"], "effect_observed", "{written}");
    assert!(state_text(&written).contains("Hello 🦀"), "{written}");
}

#[tokio::test]
async fn linux_semantic_action_that_was_sent_and_then_failed_may_have_happened() {
    let bus = TestAtspiBus::start().await;
    let editor = bus.app("Semantic Editor").await;
    let (planes, _) = rig(SessionKind::Wayland, bus.selected.clone(), false);
    let read = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Semantic Editor"}),
        || {},
    )
    .await;
    editor.effects.answers_failure.store(true, Ordering::SeqCst);
    for (index, (action, arguments)) in [
        (
            "press_element",
            json!({"element_id":element(&read, "Apply")}),
        ),
        (
            "write_text",
            json!({"element_id":element(&read, "Message"),"text":"sent","write_mode":"replace_value"}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let reply = wire(&planes, action, arguments).await;
        assert_eq!(editor.effects.posts.load(Ordering::SeqCst), index + 1);
        assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
        assert_eq!(reply["detail"]["dispatched"], true, "{reply}");
    }
}

/// Write `text` over the selection of a field that holds "AB". The person
/// types "C" while the write checks the field, if `typed` says so.
async fn insert_into_ab(selection: Option<(i32, i32)>, typed: bool, text: &str) -> (Value, String) {
    let bus = TestAtspiBus::start().await;
    let editor = bus.app("Semantic Editor").await;
    let effects = &editor.effects;
    *effects.text.lock().unwrap() = "AB".into();
    *effects.selection.lock().unwrap() = selection;
    let (planes, _) = rig(SessionKind::Wayland, bus.selected.clone(), false);
    let read = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Semantic Editor"}),
        || {},
    )
    .await;
    if typed {
        // The call reads the selection once to know what to expect, and once
        // more to plan the write. The checks that follow see the field first.
        *effects.typed_after_selection_reads.lock().unwrap() = Some((
            effects.selection_reads.load(Ordering::SeqCst) + 2,
            "C".into(),
        ));
    }
    let written = wire(
        &planes,
        "write_text",
        json!({"element_id":element(&read, "Message"),"text":text,"write_mode":"insert_at_caret"}),
    )
    .await;
    assert!(effects
        .typed_after_selection_reads
        .lock()
        .unwrap()
        .is_none());
    let refused = written["outcome"] == "stale_element";
    assert_eq!(
        effects.posts.load(Ordering::SeqCst),
        usize::from(!refused),
        "{written}"
    );
    let text = effects.text.lock().unwrap().clone();
    (written, text)
}

#[tokio::test]
async fn linux_semantic_insert_replaces_only_the_selection() {
    for (selection, text, expected) in [
        (None, "X", "ABX"),
        (None, "\u{e9}", "AB\u{e9}"),
        (Some((0, 1)), "X", "XB"),
    ] {
        let (written, text) = insert_into_ab(selection, false, text).await;
        assert_eq!(written["outcome"], "completed", "{written}");
        assert_eq!(text, expected, "{written}");
    }
}

/// A key the person types while the write is being checked is never lost, and
/// a field that somebody else changed is never reported as written as planned.
#[tokio::test]
async fn linux_semantic_insert_keeps_what_the_person_types_meanwhile() {
    let (written, text) = insert_into_ab(None, true, "X").await;
    assert_eq!(text, "ABCX", "{written}");
    assert_eq!(written["outcome"], "delivery_unconfirmed", "{written}");
    assert_eq!(written["reason"], "readback_mismatch", "{written}");

    let (written, text) = insert_into_ab(Some((0, 1)), true, "X").await;
    assert_eq!(text, "ABC", "{written}");
    assert_eq!(written["outcome"], "stale_element", "{written}");
}

#[tokio::test]
async fn linux_semantic_write_is_indeterminate_when_readback_is_held() {
    let bus = TestAtspiBus::start().await;
    let editor = bus.app("Semantic Editor").await;
    let timing = Arc::default();
    let planes = rig_with_write_timing(
        SessionKind::Wayland,
        bus.selected.clone(),
        Arc::clone(&timing),
    );
    let read = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Semantic Editor"}),
        || {},
    )
    .await;
    let entry = element(&read, "Message");
    let gate = editor
        .effects
        .text_read_gate_after_post
        .get_or_init(|| tokio::sync::Semaphore::new(0));
    let written = wire(
        &planes,
        "write_text",
        json!({"element_id":entry,"text":"Hello 🦀","write_mode":"replace_value"}),
    )
    .await;
    // Keep the post-write read blocked until the call gives up confirming it.
    gate.close();
    tokio::time::timeout(
        cerebellum_permissions::test_support::HANG_GUARD,
        editor.effects.text_read_held.notified(),
    )
    .await
    .unwrap_or_else(|_| panic!("the write never reached the fixture's held readback: {written}"));
    assert_eq!(editor.effects.posts.load(Ordering::SeqCst), 1, "{written}");
    assert_eq!(
        *editor.effects.text.lock().unwrap(),
        "Hello 🦀",
        "{written}"
    );
    assert_eq!(written["outcome"], "delivery_unconfirmed", "{written}");
    assert_eq!(
        written["effect_status"], "effect_indeterminate",
        "{written}"
    );
    assert_eq!(written["reason"], "readback_mismatch", "{written}");
    let timing = timing.lock().unwrap();
    assert!(timing.setter_ack.is_some(), "{written}");
    assert!(timing.settle.is_some(), "{written}");
}

#[tokio::test]
async fn linux_semantic_owner_loss_does_not_rebind_on_the_same_bus() {
    for kind in [SessionKind::X11, SessionKind::Wayland] {
        let bus = TestAtspiBus::start().await;
        let editor = bus.app("Semantic Editor").await;
        let (planes, _) = rig(kind, bus.selected.clone(), false);
        let read = wire_observing_consent(
            &planes,
            "read_state",
            json!({"target":"Semantic Editor"}),
            || {},
        )
        .await;
        let button = element(&read, "Apply");
        let baseline = editor.effects.polls.load(Ordering::SeqCst);
        let replace = async {
            poll_started(&editor.effects, baseline).await;
            editor.close().await;
            let replacement = bus.app("Semantic Editor").await;
            replacement.effects.ready.store(true, Ordering::SeqCst);
            replacement
        };
        let (waited, replacement) = tokio::join!(
            wire(&planes, "wait", wait_args("Semantic Editor", 2000)),
            replace
        );
        assert_eq!(waited["reason"], "stale_reference", "{waited}");
        let refused = wire(&planes, "press_element", json!({"element_id":button})).await;
        assert_eq!(refused["reason"], "stale_reference", "{refused}");
        assert_eq!(replacement.effects.polls.load(Ordering::SeqCst), 0);
        assert_eq!(replacement.effects.posts.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn linux_semantic_wait_and_element_do_not_rebind_after_epoch_change() {
    assert_wait_after_atspi_loss(AtspiLoss::Replaced).await;
}

#[tokio::test]
async fn linux_semantic_wait_reports_no_supported_session_without_a_replacement_bus() {
    assert_wait_after_atspi_loss(AtspiLoss::Gone).await;
}

#[tokio::test]
async fn linux_semantic_wait_reports_no_supported_session_after_same_bus_connection_loss() {
    assert_wait_after_atspi_loss(AtspiLoss::Disconnected).await;
}

/// The person locks the screen while a wait polls the real accessibility bus.
/// The element turns up only then, and the wait must neither report it nor run
/// on to its timeout.
#[tokio::test]
async fn linux_semantic_wait_ends_when_the_screen_locks() {
    for kind in [SessionKind::X11, SessionKind::Wayland] {
        let bus = TestAtspiBus::start().await;
        let editor = bus.app("Semantic Editor").await;
        let (planes, desktop) = rig(kind, bus.selected.clone(), false);
        wire_observing_consent(
            &planes,
            "read_state",
            json!({"target":"Semantic Editor"}),
            || {},
        )
        .await;
        let baseline = editor.effects.polls.load(Ordering::SeqCst);
        let lock = async {
            poll_started(&editor.effects, baseline).await;
            desktop.lock().await.as_mut().unwrap().locked = true;
            editor.effects.ready.store(true, Ordering::SeqCst);
        };
        let (waited, ()) = tokio::join!(
            wire(&planes, "wait", wait_args("Semantic Editor", 20_000)),
            lock
        );
        assert_eq!(waited["outcome"], "screen_locked", "{waited}");
        assert_eq!(waited["reason"], "screen_locked", "{waited}");
        assert!(waited["attempts"].as_u64().unwrap() >= 1, "{waited}");
        assert!(waited.get("evidence").is_none(), "{waited}");
        assert!(
            waited["remedy"]
                .as_str()
                .unwrap()
                .contains("this wait was running"),
            "{waited}"
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum AtspiLoss {
    Replaced,
    Gone,
    Disconnected,
}

async fn assert_wait_after_atspi_loss(loss: AtspiLoss) {
    for kind in [SessionKind::X11, SessionKind::Wayland] {
        let address = format!(
            "unix:abstract=ck-atspi-loss-{}-{kind:?}-{loss:?}",
            std::process::id()
        );
        let mut bus = Some(TestAtspiBus::start_at(Some(&address)).await);
        let initial = bus.as_ref().unwrap().selected.clone();
        let editor = bus.as_ref().unwrap().app("Semantic Editor").await;
        let (captured, reading_captured) = oneshot::channel();
        let (resume, resume_reading) = oneshot::channel();
        let checkpoint = Arc::new(std::sync::Mutex::new(Some((captured, resume_reading))));
        let baseline = Arc::new(AtomicUsize::new(usize::MAX));
        let effects = editor.effects.clone();
        let (planes, desktop) = rig_with(
            kind,
            initial.clone(),
            false,
            Environment::new(),
            false,
            |session| {
                let baseline = baseline.clone();
                wrap_session_reads(session, |read| {
                    Box::new(move || {
                        let reading = read();
                        let (effects, baseline, checkpoint) =
                            (effects.clone(), baseline.clone(), checkpoint.clone());
                        Box::pin(async move {
                            let reading = reading.await;
                            // After the wait reads the label, pause its next session reading
                            // between discovering the old bus and checking the cached connection.
                            if effects.polls.load(Ordering::SeqCst)
                                > baseline.load(Ordering::SeqCst)
                            {
                                let signal = checkpoint.lock().unwrap().take();
                                if let Some((captured, resume_reading)) = signal {
                                    captured.send(()).unwrap();
                                    resume_reading.await.unwrap();
                                }
                            }
                            reading
                        })
                    })
                });
            },
        );
        let read = wire_observing_consent(
            &planes,
            "read_state",
            json!({"target":"Semantic Editor"}),
            || {},
        )
        .await;
        let button = element(&read, "Apply");
        let session = linux_session_for(planes.computer.as_ref().unwrap()).unwrap();
        let cached_bus = cached_accessibility_bus(session).await.unwrap();
        baseline.store(
            editor.effects.polls.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        let replace = async {
            tokio::time::timeout(
                cerebellum_permissions::test_support::HANG_GUARD,
                reading_captured,
            )
            .await
            .expect("the wait did not capture a session reading after polling the app")
            .unwrap();
            let polls_at_loss = editor.effects.polls.load(Ordering::SeqCst);
            let mut reading = desktop.lock().await;
            let replacement = match loss {
                AtspiLoss::Replaced => {
                    drop(bus.take());
                    let replacement_bus = TestAtspiBus::start_at(Some(&address)).await;
                    let replacement = replacement_bus.app("Semantic Editor").await;
                    assert_eq!(initial.address, replacement_bus.selected.address);
                    assert_ne!(initial.id, replacement_bus.selected.id);
                    assert_eq!(editor.peer(), replacement.peer());
                    replacement.effects.ready.store(true, Ordering::SeqCst);
                    reading.as_mut().unwrap().accessibility =
                        Some(replacement_bus.selected.clone());
                    Some((replacement_bus, replacement))
                }
                AtspiLoss::Gone => {
                    drop(bus.take());
                    *reading = None;
                    None
                }
                AtspiLoss::Disconnected => {
                    disconnect_client(cached_bus).await;
                    assert_eq!(
                        atspi::Bus::identify(&initial.address).await.unwrap(),
                        initial
                    );
                    None
                }
            };
            resume
                .send(())
                .expect("the captured session reading timed out");
            (replacement, polls_at_loss)
        };
        let (waited, (replacement, polls_at_loss)) = tokio::join!(
            wire(&planes, "wait", wait_args("Semantic Editor", 2000)),
            replace
        );
        assert_eq!(waited["outcome"], "indeterminate", "{waited}");
        assert_eq!(editor.effects.polls.load(Ordering::SeqCst), polls_at_loss);
        if let Some((_replacement_bus, replacement)) = replacement {
            assert_eq!(waited["reason"], "stale_reference", "{waited}");
            let refused = wire(&planes, "press_element", json!({"element_id":button})).await;
            assert_eq!(refused["reason"], "stale_reference", "{refused}");
            assert_eq!(replacement.effects.polls.load(Ordering::SeqCst), 0);
            assert_eq!(replacement.effects.posts.load(Ordering::SeqCst), 0);
        } else {
            assert_eq!(waited["reason"], "no_supported_session", "{waited}");
        }
    }
}

#[tokio::test]
#[ignore = "ci: requires the hosted GTK fixture, a private AT-SPI bus, and Xvfb/Openbox or Weston with a virtual seat"]
async fn native_gtk_semantic_actions() {
    let required = |key| std::env::var(key).unwrap_or_else(|_| panic!("fixture requires {key}"));
    let kind = match required("CK_SEMANTIC_KIND").as_str() {
        "x11" => SessionKind::X11,
        "wayland" => SessionKind::Wayland,
        kind => panic!("unexpected GTK fixture backend {kind}"),
    };
    let selected = atspi::Bus::identify(&required("AT_SPI_BUS_ADDRESS"))
        .await
        .unwrap();
    let bus = atspi::Bus::connect(&selected).await.unwrap();
    let identity = IdentityReader::new().unwrap();
    let started = Instant::now();
    let daemon = prove_accessibility_daemon(
        &bus,
        &DaemonReadings::default(),
        |bus| bus.read_daemon_image(&identity),
        |step| {
            println!("GTK {kind:?} independent daemon probe: {step}");
        },
    )
    .unwrap();
    let peer = bus.daemon_peer();
    println!(
        "GTK {kind:?} AT-SPI SO_PEERCRED: pid={} uid={} executable={} package={}",
        peer.pid,
        peer.uid,
        daemon.executable.path.display(),
        daemon.executable.subject,
    );
    assert_eq!(
        peer.pid,
        required("CK_SEMANTIC_DAEMON_PID").parse::<u32>().unwrap()
    );
    assert_eq!(
        bus.read_daemon_pid_namespace().unwrap(),
        bus.read_local_pid_namespace().unwrap()
    );
    assert_eq!(
        bus.read_procfs_thread_group_ids().unwrap(),
        [std::process::id()]
    );
    assert_eq!(daemon.executable.path.file_name().unwrap(), "dbus-daemon");
    assert!(!daemon.deleted_library);
    println!(
        "GTK {kind:?} independent cold daemon proof: {:?}",
        started.elapsed()
    );
    let started = Instant::now();
    let warm = prove_accessibility_daemon(
        &bus,
        &DaemonReadings::default(),
        |bus| bus.read_daemon_image(&identity),
        |step| {
            println!("GTK {kind:?} independent warm daemon probe: {step}");
        },
    )
    .unwrap();
    println!(
        "GTK {kind:?} independent K1 proof with warm reader: {:?}",
        started.elapsed()
    );
    assert_eq!(daemon, warm);
    wait_for_gtk_registry(&bus, kind).await;
    let (planes, _) = rig_with(kind, selected, true, Environment::new(), false, |session| {
        observe_native_atspi_daemon(session);
        pretend_desktop_names(session, Some(fixture_desktop_names));
    });
    let target_file = required("CK_SEMANTIC_TARGET");
    let other_file = required("CK_SEMANTIC_OTHER");
    let assert_focus_unchanged = || {
        assert!(std::fs::read_to_string(&target_file)
            .unwrap()
            .starts_with("0\t"));
        assert_eq!(std::fs::read_to_string(&other_file).unwrap(), "1\t0\t\n");
    };

    let started = Instant::now();
    let listed = wire(&planes, "list_apps", json!({})).await;
    println!("GTK {kind:?} cold list_apps: {:?}", started.elapsed());
    let listed_text = listed.to_string();
    assert!(
        listed_text.contains("Semantic Target") && listed_text.contains("Semantic Other"),
        "both GTK fixtures registered but were not listed on {kind:?}: {listed}"
    );
    let session = linux_session_for(planes.computer.as_ref().unwrap()).unwrap();
    let started = Instant::now();
    assert!(refresh_session(session).await.is_ok());
    println!(
        "GTK {kind:?} discovery and cached daemon verdict: {:?}",
        started.elapsed()
    );
    assert!(
        !listed.to_string().contains("Semantic Operator"),
        "{listed}"
    );
    assert!(
        !listed.to_string().contains("Semantic Hidden Tree"),
        "{listed}"
    );
    assert_focus_unchanged();

    let unregistered = wire(
        &planes,
        "read_state",
        json!({"target":"Semantic Hidden Tree"}),
    )
    .await;
    match kind {
        SessionKind::X11 => assert_eq!(
            unregistered["reason"], "backend_unavailable",
            "{unregistered}"
        ),
        SessionKind::Wayland => {
            assert_eq!(
                unregistered["outcome"], "no_running_app_named",
                "{unregistered}"
            )
        }
    }

    let blocked = wire(&planes, "read_state", json!({"target":"Semantic Operator"})).await;
    assert_eq!(blocked["reason"], "operator_app_blocked", "{blocked}");
    let target = "Semantic Target";
    let field = tokio::time::timeout(Duration::from_secs(2), print_gtk_state_words(&bus, target))
        .await
        .expect("reading GTK fixture state words timed out");
    let read =
        wire_observing_consent(&planes, "read_state", json!({"target": target}), || {}).await;
    assert!(
        state_text(&read).contains("window Semantic Target"),
        "{read}"
    );
    let target_app = listed["apps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|app| app["name"] == target)
        .unwrap();
    let subject = target_app["bundle_identity"].as_str().unwrap();
    let ambiguous = wire(&planes, "read_state", json!({"target":subject})).await;
    assert_eq!(ambiguous["reason"], "ambiguous_app", "{ambiguous}");
    let filtered = wire(
        &planes,
        "read_state",
        json!({"target": target, "role_filter":"button"}),
    )
    .await;
    assert!(
        state_text(&filtered).contains("Fixture Apply"),
        "{filtered}"
    );
    assert!(!state_text(&filtered).contains("no open window"));
    let password = element(&read, "Fixture Password");
    let refused = wire(
        &planes,
        "write_text",
        json!({"element_id": password, "text":"blocked", "write_mode":"replace_value"}),
    )
    .await;
    assert_eq!(refused["reason"], "secure_field_focused", "{refused}");
    let text = "owned GTK field 🦀";
    print_gtk_field(&bus, &field, &target_file, "Before write").await;
    let write = wire(&planes, "write_text", json!({"element_id":element(&read, "Fixture Message"),"text":text,"write_mode":"replace_value"})).await;
    print_gtk_field(&bus, &field, &target_file, "After write").await;
    assert_eq!(write["effect_status"], "effect_observed", "{write}");
    assert_eq!(
        std::fs::read_to_string(&target_file).unwrap(),
        format!("0\t0\t{text}\n")
    );
    let press = wire(
        &planes,
        "press_element",
        json!({"element_id":element(&read, "Fixture Apply")}),
    )
    .await;
    assert_eq!(press["outcome"], "completed", "{press}");
    let wait = wire(&planes, "wait", wait_args(target, 2000)).await;
    assert_eq!(wait["outcome"], "predicate_satisfied", "{wait}");
    assert_eq!(
        std::fs::read_to_string(&target_file).unwrap(),
        format!("0\t1\t{text}\n")
    );
    assert_focus_unchanged();
}

async fn wait_for_gtk_registry(bus: &atspi::Bus, kind: SessionKind) {
    tokio::time::timeout(Duration::from_secs(35), async {
        loop {
            let entries = tokio::time::timeout(Duration::from_secs(2), async {
                let mut entries = Vec::new();
                for root in bus.applications().await? {
                    let name = bus.name(&root).await;
                    entries.push((root, name));
                }
                Ok::<_, atspi::Error>(entries)
            })
            .await;
            println!("GTK {kind:?} registry GetChildren: {entries:?}");
            if let Ok(Ok(entries)) = entries {
                if ["Semantic Target", "Semantic Other"].iter().all(|wanted| {
                    entries
                        .iter()
                        .any(|(_, name)| name.as_deref() == Ok(*wanted))
                }) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("GTK {kind:?} registry did not list both fixture apps within 35s"));
}

async fn print_gtk_field(bus: &atspi::Bus, field: &atspi::Object, fixture_file: &str, phase: &str) {
    let readback = tokio::time::timeout(Duration::from_secs(2), bus.text(field)).await;
    let gtk_value = std::fs::read_to_string(fixture_file).unwrap();
    println!("{phase}: AT-SPI text {readback:?}; GTK fixture record {gtk_value:?}");
}

async fn print_gtk_state_words(bus: &atspi::Bus, target: &str) -> atspi::Object {
    let mut root = None;
    for app in bus.applications().await.unwrap() {
        if bus.name(&app).await.as_deref() == Ok(target) {
            root = Some(app);
            break;
        }
    }
    let mut pending = vec![root.expect("GTK target on the accessibility bus")];
    let mut seen = std::collections::HashSet::new();
    let mut field = None;
    while let Some(object) = pending.pop() {
        if !seen.insert(object.clone()) {
            continue;
        }
        assert!(seen.len() <= 32, "unexpected GTK test tree size");
        let name = bus.name(&object).await.unwrap_or_default();
        let role = bus.role(&object).await.unwrap();
        let words = bus.state(&object).await.unwrap();
        println!("GTK GetState {name:?} ({role:?}): {words:#010x?}");
        if name == "Fixture Message" {
            assert!(
                field.replace(object.clone()).is_none(),
                "duplicate fixture field"
            );
        }
        pending.extend(
            bus.children(&object)
                .await
                .unwrap()
                .into_iter()
                .flatten()
                .filter(|child| child.peer == object.peer),
        );
    }
    field.expect("ordinary GTK fixture entry")
}
