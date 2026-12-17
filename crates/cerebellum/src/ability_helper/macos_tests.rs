use super::{macos::AbilityHelperLauncher, *};
use crate::ability_source::UnitKind;
use cerebellum_macos::CodeSigningError;
use std::sync::atomic::{AtomicBool, Ordering};

// The launcher fixture and helper peers are shared with the standalone
// `ability_helper_signing` test binary. That binary runs every case that
// starts a helper copy of the test executable directly through the launcher;
// the cases here need the private session manager and terminal arbiter.
mod shared_fixture;
pub(super) use shared_fixture::Fixture;
use shared_fixture::{
    designated_requirement, fixture, observe_spawn, status, TestImage, BOUND, CHILD_COMMIT,
    PEER_OK, WRONG_ID, WRONG_LEAF,
};

fn gate() -> TerminalArbiter {
    TerminalArbiter::new(
        subc_protocol::Frame::build(
            subc_protocol::FrameType::Request,
            crate::control_flags(),
            19,
            1,
            7,
            b"{}".to_vec(),
        )
        .unwrap(),
    )
}

#[tokio::test]
async fn identity_refusals_do_not_release_and_reap_the_barred_child() {
    let image = TestImage::new();
    let pass = designated_requirement(std::process::id());
    for (name, requirement, changed_start_time) in [
        ("wrong identifier", Some(Ok(WRONG_ID.into())), false),
        ("different leaf", Some(Ok(WRONG_LEAF.into())), false),
        ("ad-hoc module", None, false),
        (
            "unreadable leaf",
            Some(Err(CodeSigningError::LeafCertificateUnavailable)),
            false,
        ),
        ("changed start time", Some(Ok(pass)), true),
    ] {
        let mut fixture = fixture(PEER_OK);
        fixture.requirement = requirement;
        if changed_start_time {
            fixture.start_time =
                Some(|pid| cerebellum_macos::process_start_time_micros(pid).map(|start| start + 1));
        }
        let released = Arc::new(AtomicBool::new(false));
        fixture.on_release = Some(Arc::new({
            let released = released.clone();
            move |_| released.store(true, Ordering::SeqCst)
        }));
        let spawned = observe_spawn(&mut fixture);
        let manager = Manager::with_directory(
            UnitKind::Fda,
            CHILD_COMMIT.into(),
            Arc::new(AbilityHelperLauncher { fixture }),
            Some(image.0.clone()),
        );
        let result = manager
            .request(status(), Instant::now() + BOUND, &gate())
            .await;
        assert!(matches!(result, Err(Failure::Unverified)), "{name}");
        assert!(!released.load(Ordering::SeqCst), "released after {name}");
        let (path, child) = spawned
            .lock()
            .unwrap()
            .take()
            .expect("a suspended child was created");
        assert_eq!(path, manager.executable_path().unwrap());
        assert!(child.reaped(), "{name}: {child:?}");
    }
}

#[tokio::test]
async fn missing_installed_directory_refuses_without_spawning() {
    let launcher = AbilityHelperLauncher {
        fixture: Fixture {
            on_spawn: Some(Arc::new(|_, _| {
                panic!("must not launch without the installed directory")
            })),
            ..Default::default()
        },
    };
    let manager =
        Manager::with_directory(UnitKind::Fda, CHILD_COMMIT.into(), Arc::new(launcher), None);
    assert!(manager.executable_path().is_err());
    assert!(matches!(
        manager
            .request(status(), Instant::now() + BOUND, &gate())
            .await,
        Err(Failure::Unverified)
    ));
}

#[tokio::test]
async fn verified_child_with_another_revision_is_refused_and_reaped() {
    let image = TestImage::new();
    let manager_for = |revision: &str| {
        let mut fixture = fixture(PEER_OK);
        let spawned = observe_spawn(&mut fixture);
        let manager = Manager::with_directory(
            UnitKind::Fda,
            revision.into(),
            Arc::new(AbilityHelperLauncher { fixture }),
            Some(image.0.clone()),
        );
        (manager, spawned)
    };

    // macOS validates the large test binary on its first launch. Prove that
    // this exact copy serves status before changing only the expected revision.
    let (matching, spawned) = manager_for(CHILD_COMMIT);
    let deadline = Instant::now() + crate::test_support::HANG_GUARD;
    let reply = matching.request(status(), deadline, &gate()).await;
    matching.invalidate().await;
    let (path, child) = spawned.lock().unwrap().take().expect("matching child");
    assert_eq!(path, image.path());
    child.wait_until_reaped().await;
    let Completion::Reply(Reply::Status { tokens }) = reply.expect("matching revision") else {
        panic!("expected a status reply");
    };
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].token, cerebellum_ability::Token::Mail);
    assert_eq!(tokens[0].status, PermissionStatus::Granted);

    let (manager, spawned) = manager_for("different-revision");
    let result = manager
        .request(status(), Instant::now() + BOUND, &gate())
        .await;
    assert_eq!(result.err(), Some(Failure::RevisionMismatch));
    let (path, child) = spawned.lock().unwrap().take().expect("mismatched child");
    assert_eq!(path, manager.executable_path().unwrap());
    child.wait_until_reaped().await;
}
