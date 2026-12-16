//! Test-only launcher fixture and helper peers, shared by the library's unit
//! tests and the standalone `ability_helper_signing` test binary. The library
//! mounts this file under `macos_tests`; the standalone binary mounts it at
//! its crate root with `#[path]`. Each parent supplies the helper transport
//! names imported from `super` below, so both compile the same code.

use super::{
    helper_identifier, read_frame, write_frame, AbilityHelperLauncher, ErrorCode, Launcher,
    PermissionStatus, Process, Reply, Request, TokenStatus, REPLY_MAX, REQUEST_MAX,
};
use crate::ability_source::UnitKind;
use cerebellum_ability::{
    helper_server::{Server, Setup, Store, SystemClock, UnixTransport},
    page::ScopeChoice,
    Token,
};
use cerebellum_macos::{
    apply_helper_sandbox, code_signing_identity, current_process_leaf_sha1,
    inherited_socket::open_helper_socket, local_socket_peer_pid, parent_peer_satisfies_requirement,
    process_start_time, BarredChild, CodeSigningError, HelperSandbox, ParentPeerError,
    ProcessGeneration, ProcessStartTime,
};
use std::{
    ffi::OsString,
    fs,
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

pub(crate) const BOUND: Duration = Duration::from_secs(10);
pub(crate) const CHILD_COMMIT: &str = "fixture-helper-revision";
pub(crate) const WRONG_ID: &str = "identifier \"ck-cerebellum-not-the-fixture\"";
pub(crate) const WRONG_LEAF: &str =
    "certificate leaf = H\"0000000000000000000000000000000000000000\"";
/// The helper peer that accepts its launcher, by function name below.
pub(crate) const PEER_OK: &str = "peer_ok_child";

type ObserveSpawn = Arc<dyn Fn(&Path, &BarredChild) + Send + Sync>;

#[derive(Clone, Default)]
pub(crate) struct Fixture {
    pub(crate) arguments: Vec<OsString>,
    pub(crate) requirement: Option<Result<String, CodeSigningError>>,
    pub(crate) start_time: Option<fn(u32) -> Option<u64>>,
    pub(crate) on_spawn: Option<ObserveSpawn>,
    pub(crate) on_release: Option<Arc<dyn Fn(ProcessGeneration) + Send + Sync>>,
    pub(crate) on_send: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Fixture {
    pub(crate) fn suspended(&self, path: &Path, child: &BarredChild) {
        if let Some(hook) = &self.on_spawn {
            hook(path, child);
        }
    }

    pub(crate) fn releasing(&self, generation: ProcessGeneration) {
        if let Some(hook) = &self.on_release {
            hook(generation);
        }
    }

    pub(crate) fn sent(&self) {
        if let Some(hook) = &self.on_send {
            hook();
        }
    }
}

pub(crate) struct TestImage(pub(crate) PathBuf);

impl TestImage {
    pub(crate) fn empty() -> Self {
        let mut random = [0; 8];
        getrandom::getrandom(&mut random).unwrap();
        let dir = Path::new("/tmp").join(format!(
            "ck-ability-launch-{:016x}",
            u64::from_ne_bytes(random)
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn new() -> Self {
        let image = Self::empty();
        copy_bounded(&std::env::current_exe().unwrap(), &image.path());
        write_expected_peer(&image.0);
        image
    }

    pub(crate) fn path(&self) -> PathBuf {
        self.0.join(helper_identifier(UnitKind::Fda))
    }
}

impl Drop for TestImage {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

pub(crate) fn designated_requirement(pid: u32) -> String {
    code_signing_identity(pid, BOUND)
        .unwrap()
        .designated_requirement
        .expect("the test executable must have a valid signature")
}

pub(crate) fn write_expected_peer(directory: &Path) {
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
pub(crate) fn copy_bounded(from: &Path, to: &Path) {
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

/// Launcher fixture that starts the named peer child below in a copy of the
/// running test executable.
pub(crate) fn fixture(child: &str) -> Fixture {
    Fixture {
        arguments: [
            "--ignored",
            "--exact",
            &peer_test(child),
            "--test-threads=1",
        ]
        .into_iter()
        .map(OsString::from)
        .collect(),
        requirement: Some(Ok(designated_requirement(std::process::id()))),
        ..Default::default()
    }
}

// Libtest names omit the crate name from module_path!().
pub(crate) fn test_name(path: &str) -> &str {
    path.split_once("::").unwrap().1
}

/// The libtest name of a peer child defined in this module. Its module path
/// differs between the library and the standalone binary that mount it.
fn peer_test(child: &str) -> String {
    format!("{}::{child}", test_name(module_path!()))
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

pub(crate) fn status() -> Request {
    Request::Status {
        tokens: vec![Token::Mail],
    }
}

pub(crate) async fn hello(process: &mut dyn Process) {
    // macOS may take time to start a copy of the test binary after release.
    // This guard bounds fixture startup, not the helper's protocol deadlines.
    let reply: Reply = timeout(
        crate::test_support::HANG_GUARD,
        read_frame(process.channel(), REPLY_MAX),
    )
    .await
    .expect("helper fixture did not send Hello after release")
    .unwrap();
    assert!(matches!(reply, Reply::Hello { build_commit } if build_commit == CHILD_COMMIT));
}

/// Starts `child` from the image at `path` through the real launcher, sends
/// one status request, and checks that the reply is the granted status only
/// when `accepted`. It then checks that the launcher released the same process
/// it spawned from `path`, that the helper closes with no further bytes, and
/// that reaping ends that exact process.
pub(crate) async fn assert_fd3_case(
    path: &Path,
    child: &str,
    child_requirement: String,
    accepted: bool,
) {
    let mut fixture = fixture(child);
    fixture.requirement = Some(Ok(child_requirement));
    let spawned = Arc::new(Mutex::new(None));
    fixture.on_spawn = Some(Arc::new({
        let spawned = spawned.clone();
        move |path, child| *spawned.lock().unwrap() = Some((path.to_owned(), child.generation()))
    }));
    let released = Arc::new(Mutex::new(None));
    fixture.on_release = Some(Arc::new({
        let released = released.clone();
        move |generation| *released.lock().unwrap() = Some(generation)
    }));
    let launcher = AbilityHelperLauncher { fixture };
    let mut process = timeout(BOUND, launcher.start(UnitKind::Fda, path))
        .await
        .unwrap()
        .unwrap();
    let (spawned_path, generation) = spawned
        .lock()
        .unwrap()
        .take()
        .unwrap_or_else(|| panic!("{child}: the launcher spawned no suspended child"));
    assert_eq!(spawned_path, path, "{child}: spawned another image");
    assert_eq!(
        released.lock().unwrap().take(),
        Some(generation),
        "{child}: released a process other than the one it spawned"
    );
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
    assert_ne!(
        process_start_time(generation.pid),
        ProcessStartTime::Started(generation.start_time_micros),
        "{child}: the released helper is still running after reap"
    );
}
