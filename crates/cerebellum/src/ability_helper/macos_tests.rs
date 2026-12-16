use super::{macos::AbilityHelperLauncher, *};
use crate::ability_source::UnitKind;
use cerebellum_macos::{
    process_start_time, BarredChild, CodeSigningError, ProcessGeneration, ProcessStartTime,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex,
    },
    task::{Context, Waker},
};
use tokio::{sync::Notify, time::timeout};

// The launcher fixture and helper peers are shared with the standalone
// `ability_helper_signing` test binary, which runs the hardened-runtime cases.
mod shared_fixture;
pub(super) use shared_fixture::Fixture;
use shared_fixture::{
    assert_fd3_case, designated_requirement, fixture, hello, status, TestImage, BOUND,
    CHILD_COMMIT, PEER_OK, WRONG_ID, WRONG_LEAF,
};

const PEER_AD_HOC: &str = "ad_hoc_child";
const PEER_UNHARDENED: &str = "unhardened_peer_child";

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
async fn linker_signed_fd3_peers_refuse_and_close_at_exit() {
    let image = TestImage::new();
    let requirement = designated_requirement(std::process::id());
    assert_fd3_case(&image.path(), PEER_AD_HOC, requirement.clone(), false).await;
    // This test process is the peer: Cargo leaves it linker-signed, without
    // the hardened runtime. The child holds the correct requirement, so only
    // the hardened-runtime check refuses it; the child asserts that reason.
    // Whether macOS lets the child read this peer's signature depends on where
    // the executable lives, so that read is not what refuses it.
    assert_fd3_case(&image.path(), PEER_UNHARDENED, requirement, false).await;
}

#[derive(Clone, Copy, Debug)]
struct Spawned {
    target: ProcessGeneration,
    #[cfg(feature = "desk-probe")]
    guardian: u32,
}

impl Spawned {
    fn new(child: &BarredChild) -> Self {
        Self {
            target: child.generation(),
            #[cfg(feature = "desk-probe")]
            guardian: child.desk_probe_guardian_pid(),
        }
    }

    fn reaped(self) -> bool {
        let target_gone = process_start_time(self.target.pid) == ProcessStartTime::NoSuchProcess;
        #[cfg(feature = "desk-probe")]
        let target_gone =
            target_gone && process_start_time(self.guardian) == ProcessStartTime::NoSuchProcess;
        target_gone
    }

    async fn wait_until_reaped(self) {
        timeout(BOUND, async {
            while !self.reaped() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("fixture not reaped: {self:?}"));
    }
}

fn observe_spawn(fixture: &mut Fixture) -> Arc<Mutex<Option<(PathBuf, Spawned)>>> {
    let spawned = Arc::new(Mutex::new(None));
    fixture.on_spawn = Some(Arc::new({
        let spawned = spawned.clone();
        move |path, barred| *spawned.lock().unwrap() = Some((path.to_owned(), Spawned::new(barred)))
    }));
    spawned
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
    let mut fixture = fixture(PEER_OK);
    let spawned = observe_spawn(&mut fixture);
    let manager = Manager::with_directory(
        UnitKind::Fda,
        "different-revision".into(),
        Arc::new(AbilityHelperLauncher { fixture }),
        Some(image.0.clone()),
    );
    assert!(matches!(
        manager
            .request(status(), Instant::now() + BOUND, &gate())
            .await,
        Err(Failure::RevisionMismatch)
    ));
    let (path, child) = spawned.lock().unwrap().take().unwrap();
    assert_eq!(path, manager.executable_path().unwrap());
    child.wait_until_reaped().await;
}

#[derive(Clone, Copy, Debug)]
enum CancelAt {
    Suspended,
    Release,
    Queued,
}

#[tokio::test]
async fn dropping_start_reaps_at_each_handoff_without_waiting_on_the_runtime() {
    let image = TestImage::new();
    let path = image.path();
    for point in [CancelAt::Suspended, CancelAt::Release, CancelAt::Queued] {
        let mut fixture = fixture(PEER_OK);
        let spawned = observe_spawn(&mut fixture);
        let entered = Arc::new(Notify::new());
        let (unblock, wait) = mpsc::channel::<()>();
        let pause = Arc::new({
            let entered = entered.clone();
            let wait = Mutex::new(wait);
            move || {
                entered.notify_one();
                assert!(matches!(
                    wait.lock().unwrap().recv_timeout(BOUND),
                    Err(mpsc::RecvTimeoutError::Disconnected)
                ));
            }
        });
        match point {
            CancelAt::Suspended => {
                let record = fixture.on_spawn.take().unwrap();
                fixture.on_spawn = Some(Arc::new(move |path, child| {
                    record(path, child);
                    pause();
                }));
            }
            CancelAt::Release => fixture.on_release = Some(Arc::new(move |_| pause())),
            CancelAt::Queued => fixture.on_send = Some(Arc::new(move || pause())),
        }
        let launcher = AbilityHelperLauncher { fixture };
        let mut start = launcher.start(UnitKind::Fda, &path);
        assert!(start
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending());
        timeout(BOUND, entered.notified())
            .await
            .unwrap_or_else(|_| panic!("launch did not reach {point:?}"));
        let (_, child) = spawned.lock().unwrap().take().unwrap();
        drop(start);
        drop(unblock);
        child.wait_until_reaped().await;
    }
}

#[tokio::test]
async fn cancelled_reap_keeps_ownership_and_can_be_killed_then_awaited_again() {
    let image = TestImage::new();
    let mut fixture = fixture(PEER_OK);
    let spawned = observe_spawn(&mut fixture);
    let launcher = AbilityHelperLauncher { fixture };
    let path = image.path();
    let mut process = timeout(BOUND, launcher.start(UnitKind::Fda, &path))
        .await
        .expect("the cancelled reap test timed out waiting for the PEER_OK helper to start")
        .expect("start the PEER_OK helper for the cancelled reap test");
    hello(process.as_mut()).await;
    let mut reap = process.reap();
    assert!(reap
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
        .is_pending());
    drop(reap);
    assert!(!process.has_exited().unwrap());

    process.kill().unwrap();
    timeout(BOUND, process.reap()).await.unwrap().unwrap();
    assert!(process.has_exited().unwrap());
    assert!(process.has_exited().unwrap());
    process.kill().unwrap();
    process.reap().await.unwrap();
    assert!(spawned.lock().unwrap().take().unwrap().1.reaped());
}

#[tokio::test]
async fn try_wait_makes_exit_sticky_after_reaping() {
    let image = TestImage::new();
    let launcher = AbilityHelperLauncher {
        fixture: fixture(PEER_OK),
    };
    let path = image.path();
    let mut process = timeout(BOUND, launcher.start(UnitKind::Fda, &path))
        .await
        .unwrap()
        .unwrap();
    hello(process.as_mut()).await;
    assert!(!process.has_exited().unwrap());
    process.channel().shutdown().await.unwrap();
    timeout(BOUND, async {
        while !process.has_exited().unwrap() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(process.has_exited().unwrap());
    process.kill().unwrap();
    process.reap().await.unwrap();
}

#[test]
fn process_drop_reaps_with_and_without_a_runtime_context() {
    let image = TestImage::new();
    let path = image.path();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for inside_runtime in [true, false] {
        let mut fixture = fixture(PEER_OK);
        let spawned = observe_spawn(&mut fixture);
        let launcher = AbilityHelperLauncher { fixture };
        let mut process = Some(runtime.block_on(async {
            let mut process = timeout(BOUND, launcher.start(UnitKind::Fda, &path))
                .await
                .unwrap()
                .unwrap();
            hello(process.as_mut()).await;
            process
        }));
        let (_, child) = spawned.lock().unwrap().take().unwrap();
        if inside_runtime {
            runtime.block_on(async {
                drop(process.take());
            });
        } else {
            drop(process.take());
        }
        runtime.block_on(child.wait_until_reaped());
    }
}
