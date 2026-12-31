use super::*;
use crate::user_browser_bridge::session::read_contract;
use crate::user_browser_bridge::socket::read_frame;
use cerebellum_bridge_protocol::test_identities::{
    install_key_list, sign_image, KeyState, TEST_SIGNER,
};
use cerebellum_bridge_protocol::{Frame, EXTENSION_ORIGIN, PROTOCOL_VERSION};
use cerebellum_linux::bridge::{read_parent_pid, ProcessStat};
use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};
use serde_json::{json, Value};
use std::io::{IoSlice, IoSliceMut, Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const FIXTURE: &str = "user_browser_bridge::linux::tests::process::fixture_process";
const LIMIT: Duration = Duration::from_millis(2500);
/// The name under which test builds expect the native host in the install folder.
const HOST_NAME: &str = "ckdev-cerebellum-native-host";

#[test]
#[ignore = "helper: entry point for signed subprocess fixtures"]
fn fixture_process() {
    let variable = |name| std::env::var_os(name).expect("missing fixture input");
    if variable("CK_FIXTURE_ROLE") == "parent" {
        let status = fixture_command(variable("CK_FIXTURE_CLIENT"))
            .env("CK_FIXTURE_ROLE", "client")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    // Like the native host. Without this, the listener would often refuse the
    // fixture when these tests simulate a kernel before Linux 6.5.
    linux::wait_out_start_tick();
    let peer = UnixStream::connect(variable("CK_FIXTURE_BRIDGE")).unwrap();
    let mut observer = UnixStream::connect(variable("CK_FIXTURE_OBSERVER")).unwrap();
    let pid = read_parent_pid();
    let ticks = ProcessStat::read(pid).unwrap().start_ticks;
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    let fds = [peer.as_fd()];
    assert!(ancillary.push(SendAncillaryMessage::ScmRights(&fds)));
    assert_eq!(
        sendmsg(
            &observer,
            &[IoSlice::new(b"!")],
            &mut ancillary,
            SendFlags::empty()
        )
        .unwrap(),
        1
    );
    observer.write_all(&pid.to_le_bytes()).unwrap();
    observer.write_all(&ticks.to_le_bytes()).unwrap();
    if variable("CK_FIXTURE_LIFETIME") == "live" {
        // Stay alive without consuming any bytes from the bridge socket.
        let mut byte = [0];
        observer
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        assert_eq!(observer.read(&mut byte).unwrap(), 0);
    }
}

#[tokio::test]
#[ignore = "manual: starts signed copies of this program, which must not inherit LD_* variables"]
async fn linux_listener_signed_peers_enforce_image_and_hello_order() {
    let fixture = Fixture::new();
    for image in [&fixture.unsigned, &fixture.parent, &fixture.invalid] {
        // Each of them runs from its listener's install folder.
        let _listener = fixture.bind(image);
        let mut peer = fixture.connect(image, true);
        // An unsigned, wrong-role or invalid-trailer image is refused with no hello at all.
        peer.refused("unsigned_peer").await;
        peer.finish();
    }

    let _listener = fixture.bind(&fixture.host);
    for (reason, field, value) in [
        ("protocol_mismatch", "/protocol", json!(2)),
        (
            "extension_origin_mismatch",
            "/extension_origin",
            json!("chrome-extension://wrong/"),
        ),
        ("parent_attestation_invalid", "/parent/pid", json!(1)),
        (
            "parent_attestation_invalid",
            "/parent/start_ticks",
            json!(0),
        ),
        ("protocol_error", "/parent/v", json!(2)),
    ] {
        let mut peer = fixture.connect(&fixture.host, true);
        let mut hello = peer.hello();
        *hello.pointer_mut(field).unwrap() = value;
        peer.send(hello).await;
        peer.refused(reason).await;
        peer.finish();
    }
    let linux = |browser, manager| {
        json!({"platform":"linux", "v":1, "pid":123, "start_ticks":456,
        "browser":browser, "package":{"manager":manager, "name":"chromium", "version":"1"}})
    };
    for (reason, parent) in [
        ("parent_attestation_invalid", linux("chromium", "dpkg")),
        ("parent_attestation_invalid", linux("google-chrome", "rpm")),
        (
            "parent_attestation_invalid",
            json!({"team_id":"EQHXZ8M8AV", "probe_cdhash":null, "pid":123, "start_time_micros":456}),
        ),
        (
            "parent_attestation_invalid",
            json!({"platform":"windows", "v":1, "chrome":{"pid":123, "creation_100ns":456},
            "launcher":{"pid":124, "creation_100ns":789}}),
        ),
        ("protocol_error", linux("chromium", "pacman")),
        ("protocol_error", linux("another-browser", "dpkg")),
        (
            "protocol_error",
            json!({"platform":"linux-test", "v":1, "pid":123, "start_ticks":456, "extra":true}),
        ),
        (
            "protocol_error",
            json!({"platform":"linux-test", "v":1, "pid":123, "start_ticks":456, "team_id":"EQHXZ8M8AV"}),
        ),
    ] {
        let mut peer = fixture.connect(&fixture.host, true);
        let mut hello = peer.hello();
        hello["parent"] = parent;
        peer.send(hello).await;
        peer.refused(reason).await;
        peer.finish();
    }
}

struct ObservedPeer {
    stream: tokio::net::UnixStream,
    control: UnixStream,
    processes: ChildGuard,
    attestation: Value,
}

impl ObservedPeer {
    fn hello(&self) -> Value {
        json!({"type":"host_hello", "protocol":PROTOCOL_VERSION, "extension_origin":EXTENSION_ORIGIN,
            "parent":self.attestation})
    }

    async fn send(&mut self, hello: Value) {
        let bytes = serde_json::to_vec(&hello).unwrap();
        self.stream
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .await
            .unwrap();
        self.stream.write_all(&bytes).await.unwrap();
    }

    async fn reply(&mut self) -> Frame {
        tokio::time::timeout(LIMIT, read_frame(&mut self.stream))
            .await
            .expect("listener never reached its decision")
            .unwrap()
    }

    async fn refused(&mut self, reason: &str) {
        assert_eq!(
            self.reply().await,
            Frame::HostRefused {
                reason: reason.into()
            }
        );
        let mut byte = [0];
        assert_eq!(
            tokio::time::timeout(LIMIT, self.stream.read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }

    fn finish(self) {
        drop(self.stream);
        drop(self.control);
        assert!(self.processes.finish().success());
    }
}

struct ChildGuard(Child);

impl ChildGuard {
    fn wait(&mut self) -> ExitStatus {
        until(|| self.0.try_wait().unwrap())
    }

    fn finish(mut self) -> ExitStatus {
        self.wait()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().is_ok_and(|status| status.is_none()) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn until<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + LIMIT;
    while Instant::now() < deadline {
        if let Some(result) = check() {
            return result;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("fixture did not reach the expected state before its deadline");
}

fn fixture_command(image: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(image);
    command
        .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
        .stdout(Stdio::null());
    command
}

fn copy_and_sign(unsigned: &Path, role: &str, folder: &str) -> PathBuf {
    let destination = copy_into(unsigned, folder);
    let target = match (std::env::consts::ARCH, cfg!(target_env = "musl")) {
        ("x86_64", false) => "x86_64-unknown-linux-gnu",
        ("aarch64", false) => "aarch64-unknown-linux-gnu",
        ("x86_64", true) => "x86_64-unknown-linux-musl",
        ("aarch64", true) => "aarch64-unknown-linux-musl",
        _ => panic!("no bridge fixture target triple for this host"),
    };
    sign_image(&destination, TEST_SIGNER, role.parse().unwrap(), target).unwrap();
    destination
}

/// Put a copy of this program into a new folder, under the host's fixed name.
fn copy_into(unsigned: &Path, folder: &str) -> PathBuf {
    let folder = unsigned.ancestors().nth(2).unwrap().join(folder);
    fs::DirBuilder::new().mode(0o700).create(&folder).unwrap();
    let destination = folder.join(HOST_NAME);
    fs::copy(unsigned, &destination).unwrap();
    destination
}

#[tokio::test]
#[ignore = "manual: starts signed copies of this program, which must not inherit LD_* variables"]
async fn linux_listener_refuses_exited_peer_while_its_passed_socket_stays_open() {
    let fixture = Fixture::new();
    let _listener = fixture.bind(&fixture.host);

    // These tests use a current-thread runtime; the synchronous fixture waits
    // for both subprocesses to exit before letting the listener accept.
    let mut exited = fixture.connect(&fixture.host, false);
    exited.refused("unsigned_peer").await;
    exited.finish();

    let mut live = fixture.connect(&fixture.host, true);
    live.send(live.hello()).await;
    assert!(matches!(
        live.reply().await,
        Frame::HostAccepted {
            protocol: PROTOCOL_VERSION,
            ..
        }
    ));
    live.finish();
}

#[tokio::test]
#[ignore = "manual: starts signed copies of this program, which must not inherit LD_* variables"]
async fn linux_listener_accepts_only_the_host_file_that_is_installed_now() {
    let fixture = Fixture::new();
    let _listener = fixture.bind(&fixture.host);
    let copy = copy_into(&fixture.host, "elsewhere");
    let mut elsewhere = fixture.connect(&copy, true);
    elsewhere.refused("unsigned_peer").await;
    elsewhere.finish();

    // An update replaces the file while the old host runs. The listener doesn't
    // look at the peer before this test waits for its reply.
    let mut old = fixture.connect(&fixture.host, true);
    fs::rename(copy, &fixture.host).unwrap();
    old.refused("unsigned_peer").await;
    old.finish();

    // Chrome then starts the new file.
    let mut new = fixture.connect(&fixture.host, true);
    new.send(new.hello()).await;
    assert!(matches!(new.reply().await, Frame::HostAccepted { .. }));
    new.finish();
}

#[tokio::test]
#[ignore = "manual: starts signed copies of this program, which must not inherit LD_* variables"]
async fn linux_listener_closes_every_connected_host_of_a_compromised_signer() {
    let fixture = Fixture::new();
    let bridge = UserBrowserBridge::new();
    let _listener = fixture.bind_bridge(bridge.clone(), &fixture.host);
    let mut session = fixture.connect(&fixture.host, true);
    session.send(session.hello()).await;
    let Frame::HostAccepted { epoch, .. } = session.reply().await else {
        panic!("the verified host was not accepted");
    };
    read_contract(&mut session.stream, epoch).await;
    // This host has been verified too, and the listener waits for its hello.
    let mut waiting = fixture.connect(&fixture.host, true);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(bridge.connected_epoch().is_some());

    fixture.list(2, KeyState::Compromised);
    for peer in [&mut session, &mut waiting] {
        let mut byte = [0];
        let read = tokio::time::timeout(LIMIT, peer.stream.read(&mut byte)).await;
        assert_eq!(read.expect("the connection stayed open").unwrap(), 0);
    }
    assert_eq!(bridge.connected_epoch(), None);
    session.finish();
    waiting.finish();

    let mut later = fixture.connect(&fixture.host, true);
    later.refused("unsigned_peer").await;
    later.finish();
}

struct Fixture {
    root: Scratch,
    parent: PathBuf,
    host: PathBuf,
    unsigned: PathBuf,
    invalid: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = Scratch::new();
        let folder = root.0.join("unsigned");
        fs::DirBuilder::new().mode(0o700).create(&folder).unwrap();
        let unsigned = folder.join(HOST_NAME);
        fs::copy(std::env::current_exe().unwrap(), &unsigned).unwrap();
        let parent = copy_and_sign(&unsigned, "test-parent", "parent");
        let host = copy_and_sign(&unsigned, "host", "host");
        let invalid = copy_into(&host, "invalid");
        let mut image = fs::File::options()
            .read(true)
            .write(true)
            .open(&invalid)
            .unwrap();
        image.seek(SeekFrom::End(-13)).unwrap(); // last signature byte, before length and magic
        let mut byte = [0];
        image.read_exact(&mut byte).unwrap();
        image.seek(SeekFrom::Current(-1)).unwrap();
        image.write_all(&[byte[0] ^ 1]).unwrap();
        let fixture = Self {
            root,
            parent,
            host,
            unsigned,
            invalid,
        };
        fixture.list(1, KeyState::Active);
        fixture
    }

    fn list(&self, seq: u64, state: KeyState) {
        install_key_list(&self.root.0.join("data"), seq, &[(TEST_SIGNER, state)]).unwrap();
    }

    /// Listen for hosts that run from the folder of `installed`.
    fn bind(&self, installed: &Path) -> SocketListener {
        self.bind_bridge(UserBrowserBridge::new(), installed)
    }

    fn bind_bridge(&self, bridge: UserBrowserBridge, installed: &Path) -> SocketListener {
        let trust = PeerTrust::for_test(
            self.root.0.join("data"),
            installed.parent().unwrap().to_owned(),
            Duration::from_millis(100),
        );
        bind_with(
            bridge,
            Some(OPEN_REVISION),
            trust,
            linux::probe_kernel,
            || Ok((self.root.socket(), SocketPermissions::Private)),
        )
        .unwrap()
    }

    fn connect(&self, image: &Path, live: bool) -> ObservedPeer {
        let control_path = self.root.0.join("observer.sock");
        let listener = UnixListener::bind(&control_path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut processes = ChildGuard(
            fixture_command(&self.parent)
                .env("CK_FIXTURE_ROLE", "parent")
                .env("CK_FIXTURE_CLIENT", image)
                .env("CK_FIXTURE_BRIDGE", self.root.socket())
                .env("CK_FIXTURE_OBSERVER", &control_path)
                .env("CK_FIXTURE_LIFETIME", if live { "live" } else { "exited" })
                .spawn()
                .unwrap(),
        );

        let mut control = until(|| match listener.accept() {
            Ok((stream, _)) => Some(stream),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                assert!(
                    processes.0.try_wait().unwrap().is_none(),
                    "fixture exited before passing its fd"
                );
                None
            }
            Err(error) => panic!("fixture control connection failed: {error}"),
        });
        fs::remove_file(control_path).unwrap();
        control.set_read_timeout(Some(LIMIT)).unwrap();
        let mut bytes = [0];
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut ancillary = RecvAncillaryBuffer::new(&mut space);
        let result = recvmsg(
            &control,
            &mut [IoSliceMut::new(&mut bytes)],
            &mut ancillary,
            RecvFlags::CMSG_CLOEXEC,
        )
        .unwrap();
        assert_eq!(result.bytes, 1);
        assert_eq!(&bytes, b"!");
        let mut messages = ancillary.drain();
        let Some(RecvAncillaryMessage::ScmRights(mut fds)) = messages.next() else {
            panic!("fixture did not pass a bridge socket");
        };
        let socket = UnixStream::from(fds.next().unwrap());
        assert!(fds.next().is_none());
        let mut pid = [0; 4];
        let mut ticks = [0; 8];
        control.read_exact(&mut pid).unwrap();
        control.read_exact(&mut ticks).unwrap();
        socket.set_nonblocking(true).unwrap();
        if !live {
            assert!(processes.wait().success());
        }
        ObservedPeer {
            stream: tokio::net::UnixStream::from_std(socket).unwrap(),
            control,
            processes,
            attestation: json!({"platform":"linux-test", "v":1, "pid":u32::from_le_bytes(pid), "start_ticks":u64::from_le_bytes(ticks)}),
        }
    }
}
