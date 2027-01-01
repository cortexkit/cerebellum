//! Test-only launcher fixture and helper peers, shared by the library's unit
//! tests and the standalone `ability_helper_signing` test binary. The library
//! mounts this file under `macos_tests`; the standalone binary mounts it at
//! its crate root with `#[path]`. Each parent supplies the helper transport
//! names imported from `super` below, so both compile the same code. Only the
//! standalone binary starts helpers directly; the library starts them only
//! through its private session manager.

use super::{helper_identifier, ErrorCode, PermissionStatus, Request, TokenStatus};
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
use tokio::time::timeout;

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
    let child = peer_test(child);
    Fixture {
        arguments: ["--ignored", "--exact", child.as_str(), "--test-threads=1"]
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

struct TestStore {
    abort_on_call: bool,
}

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
        panic!("the fixture does not handle setup requests")
    }

    fn choices(
        &mut self,
        _: Token,
        _: &[String],
        _: std::time::Instant,
    ) -> Result<Vec<ScopeChoice>, ErrorCode> {
        panic!("the fixture does not handle choices requests")
    }

    fn call(
        &mut self,
        _: Token,
        _: &str,
        _: &serde_json::Value,
        _: &serde_json::Value,
        _: std::time::Instant,
    ) -> Result<serde_json::Value, ErrorCode> {
        if self.abort_on_call {
            // End the fixture process without unwinding or writing a reply.
            std::process::abort();
        }
        Ok(serde_json::json!({"items": [{"id": "fresh-helper"}]}))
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
            TestStore {
                abort_on_call: false,
            }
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
#[ignore = "helper: started by the ability launcher fixture"]
fn peer_ok_child() {
    serve_child(PeerCase::Accept, HelperSandbox::Fda);
}

#[test]
#[ignore = "helper: started by the ability launcher fixture"]
fn abort_on_call_child() {
    serve_subprocess_failure_fixture(true);
}

#[test]
#[ignore = "helper: started by the ability launcher fixture"]
fn healthy_call_child() {
    serve_subprocess_failure_fixture(false);
}

fn serve_subprocess_failure_fixture(abort_on_call: bool) {
    // This fixture serves synthetic replies only. It tests session replacement,
    // not the production check that verifies the launching process's signature.
    Server::new(
        UnixTransport::new(open_helper_socket().unwrap()).unwrap(),
        SystemClock,
        CHILD_COMMIT.into(),
        move || TestStore { abort_on_call },
        || Some(()),
        |_, ()| true,
    )
    .serve();
}

#[test]
#[ignore = "helper: started by the ability launcher fixture"]
fn peer_ok_pim_child() {
    serve_child(PeerCase::Accept, HelperSandbox::Pim);
}

#[test]
#[ignore = "helper: started by the ability launcher fixture"]
fn unhardened_peer_child() {
    serve_child(PeerCase::Unhardened, HelperSandbox::Fda);
}

#[test]
#[ignore = "helper: started by the ability launcher fixture"]
fn ad_hoc_child() {
    serve_child(PeerCase::AdHocSelf, HelperSandbox::Fda);
}

#[test]
#[ignore = "helper: started by the ability launcher fixture"]
fn wrong_identifier_child() {
    serve_child(PeerCase::Reject(WRONG_ID), HelperSandbox::Fda);
}

#[test]
#[ignore = "helper: started by the ability launcher fixture"]
fn wrong_leaf_child() {
    serve_child(PeerCase::Reject(WRONG_LEAF), HelperSandbox::Fda);
}

pub(crate) fn status() -> Request {
    Request::Status {
        tokens: vec![Token::Mail],
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Spawned {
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

    pub(crate) fn reaped(self) -> bool {
        let target_gone = process_start_time(self.target.pid) == ProcessStartTime::NoSuchProcess;
        #[cfg(feature = "desk-probe")]
        let target_gone =
            target_gone && process_start_time(self.guardian) == ProcessStartTime::NoSuchProcess;
        target_gone
    }

    pub(crate) async fn wait_until_reaped(self) {
        timeout(BOUND, async {
            while !self.reaped() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("fixture not reaped: {self:?}"));
    }
}

pub(crate) fn observe_spawn(fixture: &mut Fixture) -> Arc<Mutex<Option<(PathBuf, Spawned)>>> {
    let spawned = Arc::new(Mutex::new(None));
    fixture.on_spawn = Some(Arc::new({
        let spawned = spawned.clone();
        move |path, barred| *spawned.lock().unwrap() = Some((path.to_owned(), Spawned::new(barred)))
    }));
    spawned
}
