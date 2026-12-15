use super::{macos::AbilityHelperLauncher, *};
use crate::{ability_source::UnitKind, login_capture::run_bounded};
use cerebellum_ability::{
    helper_server::{Server, Setup, Store, SystemClock, UnixTransport},
    page::ScopeChoice,
    Token,
};
use cerebellum_macos::{
    apply_helper_sandbox, bundle_code_signing_identity, code_signing_identity,
    current_process_leaf_sha1, inherited_socket::open_helper_socket, local_socket_peer_pid,
    parent_peer_satisfies_requirement, process_start_time, BarredChild, CodeSigningError,
    HelperSandbox, ParentPeerError, ProcessGeneration, ProcessStartTime,
};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    os::unix::fs::DirBuilderExt,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex,
    },
    task::{Context, Waker},
};
use tokio::{sync::Notify, time::timeout};

const BOUND: Duration = Duration::from_secs(10);
const CHILD_COMMIT: &str = "fixture-helper-revision";
const WRONG_ID: &str = "identifier \"ck-cerebellum-not-the-fixture\"";
const WRONG_LEAF: &str = "certificate leaf = H\"0000000000000000000000000000000000000000\"";

type ObserveSpawn = Arc<dyn Fn(&Path, &BarredChild) + Send + Sync>;

#[derive(Clone, Default)]
pub(super) struct Fixture {
    pub(super) arguments: Vec<OsString>,
    pub(super) requirement: Option<Result<String, CodeSigningError>>,
    pub(super) start_time: Option<fn(u32) -> Option<u64>>,
    on_spawn: Option<ObserveSpawn>,
    on_release: Option<Arc<dyn Fn(ProcessGeneration) + Send + Sync>>,
    on_send: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Fixture {
    pub(super) fn suspended(&self, path: &Path, child: &BarredChild) {
        if let Some(hook) = &self.on_spawn {
            hook(path, child);
        }
    }

    pub(super) fn releasing(&self, generation: ProcessGeneration) {
        if let Some(hook) = &self.on_release {
            hook(generation);
        }
    }

    pub(super) fn sent(&self) {
        if let Some(hook) = &self.on_send {
            hook();
        }
    }
}

struct TestImage(PathBuf);

impl TestImage {
    fn empty(dir: PathBuf) -> Self {
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Self(dir)
    }

    fn new() -> Self {
        let mut random = [0; 8];
        getrandom::getrandom(&mut random).unwrap();
        let dir = Path::new("/tmp").join(format!(
            "ck-ability-launch-{:016x}",
            u64::from_ne_bytes(random)
        ));
        let image = Self::empty(dir);
        copy_bounded(&std::env::current_exe().unwrap(), &image.path());
        write_expected_peer(&image.0);
        image
    }

    fn path(&self) -> PathBuf {
        self.0.join(helper_identifier(UnitKind::Fda))
    }
}

impl Drop for TestImage {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn designated_requirement(pid: u32) -> String {
    code_signing_identity(pid, BOUND)
        .unwrap()
        .designated_requirement
        .expect("the test executable must have a valid signature")
}

fn write_expected_peer(directory: &Path) {
    let pid = std::process::id();
    fs::write(
        directory.join("expected-peer"),
        format!("{pid}\n{}", designated_requirement(pid)),
    )
    .unwrap();
}

/// `fs::copy` with a deadline, so a stalled copy of a test image fails the
/// test instead of hanging it. A copy still running at the deadline is
/// abandoned on its thread. The limit is generous: on a busy macOS VM, copies
/// made while other tests start helpers have taken over a minute.
fn copy_bounded(from: &Path, to: &Path) {
    const COPY_LIMIT: Duration = Duration::from_secs(300);
    let (send, receive) = mpsc::channel();
    let (source, target) = (from.to_owned(), to.to_owned());
    std::thread::spawn(move || {
        let _ = send.send(fs::copy(source, target));
    });
    match receive.recv_timeout(COPY_LIMIT) {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => panic!("copying {} to {}: {error}", from.display(), to.display()),
        Err(_) => panic!(
            "copying {} to {} did not finish within {COPY_LIMIT:?}",
            from.display(),
            to.display()
        ),
    }
}

/// An owner-only folder for codesign to work in. macOS has stalled codesign
/// on files in /tmp, so a folder next to Cargo's test executable comes first.
/// Where the build output cannot take a new folder, signing happens in the
/// test image's own owner-only folder in /tmp instead.
fn signing_dir(image: &TestImage) -> Option<TestImage> {
    let next_to_test = std::env::current_exe()
        .unwrap()
        .with_file_name(image.0.file_name().unwrap());
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&next_to_test)
        .ok()
        .map(|()| TestImage(next_to_test))
}

fn harden_test_image(path: &Path, signing_dir: &Path) {
    const SIGNING_LIMIT: Duration = Duration::from_secs(60);
    let identifier = path.file_name().unwrap();
    let staged = signing_dir.join(identifier);
    if staged != path {
        copy_bounded(path, &staged);
    }
    // run_bounded discards stderr, so the shell sends codesign's diagnostics
    // to a file that a failure message can quote.
    let diagnostics = signing_dir.join(format!("{}.codesign-stderr", identifier.display()));
    let options = ["-c", "exec /usr/bin/codesign \"$@\" 2>\"$0\""];
    let codesign = [
        "--force",
        "--sign",
        "-",
        "--options",
        "runtime",
        "--identifier",
    ];
    let arguments = options
        .into_iter()
        .map(OsStr::new)
        .chain([diagnostics.as_os_str()])
        .chain(codesign.into_iter().map(OsStr::new))
        .chain([identifier, staged.as_os_str()])
        .collect::<Vec<_>>();
    run_bounded(Path::new("/bin/sh"), &arguments, SIGNING_LIMIT).unwrap_or_else(|error| {
        panic!(
            "codesign for {} failed (deadline {SIGNING_LIMIT:?}): {error:?}; stderr: {}",
            staged.display(),
            fs::read_to_string(&diagnostics).unwrap_or_default().trim(),
        )
    });
    let _ = fs::remove_file(&diagnostics);
    if staged != path {
        copy_bounded(&staged, path);
    }
}

fn fixture(child_test: &str) -> Fixture {
    Fixture {
        arguments: ["--ignored", "--exact", child_test, "--test-threads=1"]
            .into_iter()
            .map(OsString::from)
            .collect(),
        requirement: Some(Ok(designated_requirement(std::process::id()))),
        ..Default::default()
    }
}

const PEER_OK: &str = concat!(module_path!(), "::peer_ok_child");
const PEER_OK_PIM: &str = concat!(module_path!(), "::peer_ok_pim_child");
const PEER_AD_HOC: &str = concat!(module_path!(), "::ad_hoc_child");
const PEER_UNHARDENED: &str = concat!(module_path!(), "::unhardened_peer_child");
const PEER_WRONG_ID: &str = concat!(module_path!(), "::wrong_identifier_child");
const PEER_WRONG_LEAF: &str = concat!(module_path!(), "::wrong_leaf_child");
const HARDENED_LAUNCHER: &str = concat!(module_path!(), "::hardened_launcher_fixture");
const HARDENED_HELPER: &str = "ckdev-ability-fda";

// Libtest names omit the crate name from module_path!().
fn test_name(path: &str) -> &str {
    path.split_once("::").unwrap().1
}

struct TestStore;

impl Store for TestStore {
    fn status(
        &mut self,
        tokens: &[Token],
        _: std::time::Instant,
    ) -> Result<Vec<TokenStatus>, ErrorCode> {
        Ok(tokens
            .iter()
            .map(|&token| TokenStatus {
                token,
                status: PermissionStatus::Granted,
            })
            .collect())
    }

    fn setup(&mut self, _: Token, _: std::time::Instant) -> Result<Setup, ErrorCode> {
        panic!("the fixture only handles status requests")
    }

    fn choices(&mut self, _: Token, _: std::time::Instant) -> Result<Vec<ScopeChoice>, ErrorCode> {
        panic!("the fixture only handles status requests")
    }

    fn call(
        &mut self,
        _: Token,
        _: &str,
        _: &serde_json::Value,
        _: &serde_json::Value,
        _: std::time::Instant,
    ) -> Result<serde_json::Value, ErrorCode> {
        panic!("the fixture only handles status requests")
    }

    fn proceed(&mut self, _: Token) -> Result<PermissionStatus, ErrorCode> {
        panic!("the fixture only handles status requests")
    }
}

enum PeerCase {
    Accept,
    AdHocSelf,
    Reject(&'static str),
    /// The peer satisfies the requirement but runs without the hardened runtime.
    Unhardened,
}

fn serve_child(case: PeerCase, profile: HelperSandbox) {
    let socket = open_helper_socket().unwrap();
    assert!(open_helper_socket().is_err());
    let marker = (!matches!(case, PeerCase::Accept)).then(|| socket.try_clone().unwrap());
    apply_helper_sandbox(profile).unwrap();
    Server::new(
        UnixTransport::new(socket).unwrap(),
        SystemClock,
        CHILD_COMMIT.into(),
        move || {
            if let Some(mut marker) = marker {
                // A failed check must not even create the store. An extra byte
                // on the socket makes this observable to the parent after EOF.
                marker.write_all(b"!").unwrap();
            }
            TestStore
        },
        || match case {
            PeerCase::AdHocSelf => current_process_leaf_sha1(BOUND).ok(),
            _ => Some([0; 20]),
        },
        |transport, _| {
            let peer = local_socket_peer_pid(transport.stream()).unwrap();
            let executable = std::env::current_exe().unwrap();
            let fixture = executable.parent().unwrap();
            let expected = fs::read_to_string(fixture.join("expected-peer")).unwrap();
            let (pid, expected_requirement) = expected.split_once('\n').unwrap();
            assert_eq!(peer, pid.parse::<u32>().unwrap());
            let requirement = match case {
                PeerCase::Accept | PeerCase::Unhardened => expected_requirement,
                PeerCase::Reject(requirement) => requirement,
                PeerCase::AdHocSelf => panic!("ad-hoc self check must not reach peer verification"),
            };
            // The production helper check: this child's parent is the
            // launcher, which is also the peer on fd 3.
            let checked =
                parent_peer_satisfies_requirement(transport.stream(), || Ok(requirement), BOUND);
            let accepted = checked.is_ok();
            if matches!(case, PeerCase::Accept) && !accepted {
                // The helper sandbox refuses file writes; the parent then sees
                // only the refusal.
                let _ = fs::write(fixture.join("peer-check-error"), format!("{checked:?}"));
            }
            if matches!(case, PeerCase::Reject(_)) {
                assert!(matches!(checked, Err(ParentPeerError::NotSatisfied(_))));
            }
            if matches!(case, PeerCase::Unhardened) {
                // Refused for the missing hardened runtime, which also shows
                // that the peer really lacks it.
                assert!(matches!(checked, Err(ParentPeerError::NotHardened)));
            }
            accepted
        },
    )
    .serve();
}

#[test]
#[ignore = "started by the ability launcher fixture"]
fn peer_ok_child() {
    serve_child(PeerCase::Accept, HelperSandbox::Fda);
}

#[test]
#[ignore = "started by the ability launcher fixture"]
fn peer_ok_pim_child() {
    serve_child(PeerCase::Accept, HelperSandbox::Pim);
}

#[test]
#[ignore = "started by the ability launcher fixture"]
fn unhardened_peer_child() {
    serve_child(PeerCase::Unhardened, HelperSandbox::Fda);
}

#[test]
#[ignore = "started by the ability launcher fixture"]
fn ad_hoc_child() {
    serve_child(PeerCase::AdHocSelf, HelperSandbox::Fda);
}

#[test]
#[ignore = "started by the ability launcher fixture"]
fn wrong_identifier_child() {
    serve_child(PeerCase::Reject(WRONG_ID), HelperSandbox::Fda);
}

#[test]
#[ignore = "started by the ability launcher fixture"]
fn wrong_leaf_child() {
    serve_child(PeerCase::Reject(WRONG_LEAF), HelperSandbox::Fda);
}

fn status() -> Request {
    Request::Status {
        tokens: vec![Token::Mail],
    }
}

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

async fn hello(process: &mut dyn Process) {
    let reply: Reply = timeout(BOUND, read_frame(process.channel(), REPLY_MAX))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(reply, Reply::Hello { build_commit } if build_commit == CHILD_COMMIT));
}

async fn assert_fd3_case(path: &Path, child: &str, child_requirement: String, accepted: bool) {
    let mut fixture = fixture(test_name(child));
    fixture.requirement = Some(Ok(child_requirement));
    let launcher = AbilityHelperLauncher { fixture };
    let mut process = timeout(BOUND, launcher.start(UnitKind::Fda, path))
        .await
        .unwrap()
        .unwrap();
    hello(process.as_mut()).await;
    write_frame(process.channel(), &status(), REQUEST_MAX)
        .await
        .unwrap();
    let reply: Reply = timeout(BOUND, read_frame(process.channel(), REPLY_MAX))
        .await
        .unwrap()
        .unwrap();
    if accepted {
        assert!(
            matches!(&reply, Reply::Status { tokens } if tokens.len() == 1 && tokens[0].token == Token::Mail && tokens[0].status == PermissionStatus::Granted),
            "{reply:?}; {}",
            fs::read_to_string(path.with_file_name("peer-check-error")).unwrap_or_default(),
        );
    } else {
        assert!(
            matches!(
                reply,
                Reply::Error {
                    code: ErrorCode::HelperUnverified
                }
            ),
            "{child}: {reply:?}"
        );
    }
    process.channel().shutdown().await.unwrap();
    assert_eq!(
        timeout(BOUND, process.channel().read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0,
        "{child}: expected EOF without another frame or dispatch marker"
    );
    timeout(BOUND, process.reap()).await.unwrap().unwrap();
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

#[test]
fn fd3_serves_only_a_verified_hardened_peer_and_closes_at_exit() {
    let image = TestImage::new();
    let launcher = image.0.join("ckdev-ability-service");
    let helper = image.0.join(HARDENED_HELPER);
    copy_bounded(&image.path(), &launcher);
    fs::rename(image.path(), &helper).unwrap();
    // See signing_dir for where the copies are signed. Both signed copies
    // still launch from the internal disk in /tmp: macOS assigns privacy
    // permissions to the child rather than the launcher, so launching it from
    // an external disk could trigger a prompt.
    let staging = signing_dir(&image);
    let signing_path = staging.as_ref().map_or(&image.0, |dir| &dir.0);
    harden_test_image(&helper, signing_path);
    harden_test_image(&launcher, signing_path);
    let arguments = ["--ignored", "--exact", test_name(HARDENED_LAUNCHER)];
    run_bounded(&launcher, &arguments.map(OsStr::new), BOUND * 6).unwrap_or_else(|error| {
        panic!(
            "hardened launcher fixture: {error:?}; {}",
            fs::read_to_string(image.0.join("peer-check-error")).unwrap_or_default(),
        )
    });
}

#[tokio::test]
#[ignore = "started by the signed ability launcher fixture"]
async fn hardened_launcher_fixture() {
    let executable = std::env::current_exe().unwrap();
    let directory = executable.parent().unwrap();
    write_expected_peer(directory);
    let path = directory.join(HARDENED_HELPER);
    let requirement = bundle_code_signing_identity(&path, BOUND)
        .unwrap()
        .designated_requirement
        .unwrap();
    for (child, accepted) in [
        (PEER_OK, true),
        // The same module check passes under the PIM helper's profile.
        (PEER_OK_PIM, true),
        (PEER_WRONG_ID, false),
        (PEER_WRONG_LEAF, false),
    ] {
        assert_fd3_case(&path, child, requirement.clone(), accepted).await;
    }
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
        let mut fixture = fixture(test_name(PEER_OK));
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
    let mut fixture = fixture(test_name(PEER_OK));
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
        let mut fixture = fixture(test_name(PEER_OK));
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
    let mut fixture = fixture(test_name(PEER_OK));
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
        fixture: fixture(test_name(PEER_OK)),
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
        let mut fixture = fixture(test_name(PEER_OK));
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
