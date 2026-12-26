//! Runs in a separate process because SDK adoption is a once-per-process startup decision.
#![cfg(windows)]

#[path = "support/registration_handles.rs"]
mod handles;

use cerebellum_windows::{
    clone_daemon_process, daemon_app_handle_facts, file_identity, lock_image_file,
    terminate_daemon_process, wait_for_daemon_process_exit, AppLaunchOutcome, ImageMappingReading,
    LaunchReplies, LaunchSupport, RegistrationHandoff, RegistrationReader, SuspendedApp,
};
use handles::{assert_pair_closed, Target, WAIT_MS};
use std::fs;
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use subc_os::registration_channel::{RegistrationPipe, DAEMON_PID_ENV, REGISTRATION_PIPE_ENV};
use subc_protocol::manifest::ModuleManifest;
use subc_protocol::session::{
    AppLaunchSuspended, AppLaunchSuspendedReply, APP_LAUNCH_SETTLED_OP,
    APP_LAUNCH_SUSPENDED_CAPABILITY, APP_LAUNCH_SUSPENDED_OP,
};
use subc_protocol::{
    Flags, Frame, FrameType, ModuleHelloAckBody, ModuleHelloBody, PROTOCOL_VERSION,
};
use subc_transport::{
    authenticate_server, connection_file, read_frame, write_frame, ConnectionInfo, Endpoint,
};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

const LIMIT: Duration = Duration::from_secs(30);
const DIR_ENV: &str = "CK_TEST_NATIVE_REGISTRATION_DIR";
const CASE_ENV: &str = "CK_TEST_NATIVE_REGISTRATION_CASE";
const HELLO: u64 = 10;
const PREPARED: u64 = 11;
const HANDOFF: u64 = 12;
const WAITER_GONE: u64 = 13;
const FRAGMENT: u64 = 14;
const TICK_HEADER: u64 = 15;
const TICK_BODY: u64 = 16;
const CHECK: u64 = 17;
const REPLAY: u64 = 18;
const RELEASE: u64 = 19;
const FINISH: u64 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Match,
    Early,
    Late,
    StaleTime,
    ForeignThread,
    InheritedProcess,
    InheritedThread,
    WrongImage,
}

impl Case {
    const ALL: [Self; 8] = [
        Self::Match,
        Self::Early,
        Self::Late,
        Self::StaleTime,
        Self::ForeignThread,
        Self::InheritedProcess,
        Self::InheritedThread,
        Self::WrongImage,
    ];
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let parent = fs::canonicalize(std::env::temp_dir()).unwrap();
        let path = parent.join(format!(
            "ck-native-registration-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn images(&self) {
        let source = cerebellum_windows::windows_system_directory()
            .unwrap()
            .join("where.exe");
        fs::copy(&source, self.0.join("fixture.exe")).unwrap();
        fs::copy(&source, self.0.join("same-bytes-other-file.exe")).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Client(Child);

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn frame(ty: FrameType, corr: u64, body: Vec<u8>) -> Frame {
    Frame::build(ty, Flags(0), 0, 0, corr, body).unwrap()
}

fn marker(corr: u64) -> Frame {
    frame(FrameType::Request, corr, b"{}".to_vec())
}

fn assert_marker(frame: &Frame, corr: u64) {
    assert_eq!(
        (frame.header.ty, frame.header.corr),
        (FrameType::Request, corr)
    );
}

async fn put(pipe: &mut (impl AsyncWrite + Unpin), frame: Frame) {
    write_frame(pipe, &frame)
        .await
        .expect("write fixture frame");
}

async fn get(pipe: &mut (impl AsyncRead + Unpin)) -> Frame {
    read_frame(pipe)
        .await
        .expect("read fixture frame")
        .expect("fixture pipe still open")
}

async fn read(reader: RegistrationReader) -> (Frame, RegistrationReader) {
    let (frame, reader) = reader.read_one().await;
    (
        frame
            .expect("private reader accepted the framing")
            .expect("registration still open"),
        reader,
    )
}

fn launch_request(dir: &Path) -> AppLaunchSuspended {
    AppLaunchSuspended {
        image: dir
            .join("fixture.exe")
            .into_os_string()
            .into_string()
            .unwrap(),
        arguments: vec![],
        working_directory: dir.to_str().unwrap().into(),
    }
}

fn create_reply(corr: u64, reply: &AppLaunchSuspendedReply) -> Frame {
    frame(
        FrameType::Response,
        corr,
        serde_json::to_vec(reply).unwrap(),
    )
}

fn run(case: Case) {
    let scratch = Scratch::new();
    scratch.images();
    let connection = ConnectionInfo {
        schema: connection_file::SCHEMA_VERSION,
        wire_version: None,
        endpoints: vec![Endpoint {
            host: "127.0.0.1".into(),
            port: 1,
        }],
        key: connection_file::generate_key().unwrap(),
        daemon_id: connection_file::generate_daemon_id().unwrap(),
        pid: std::process::id(),
        daemon_ver: "native-registration-fixture".into(),
    };
    // A scratch directory can inherit group access on hosted Windows. Create
    // the connection file's parent with private permissions from the start.
    let private = scratch.0.join("private");
    cortexkit_lease::create_private_dir(&private).unwrap();
    connection_file::write_atomic(private.join("connection.json"), &connection).unwrap();

    let pipe = RegistrationPipe::new().unwrap();
    let exe = scratch.0.join("registration-client.exe");
    fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    let mut command = Command::new(exe);
    command
        .args(["--exact", "registration_client", "--ignored", "--nocapture"])
        .env(REGISTRATION_PIPE_ENV, pipe.name())
        .env(DAEMON_PID_ENV, std::process::id().to_string())
        .env(DIR_ENV, &scratch.0)
        .env(CASE_ENV, format!("{case:?}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    let mut client = Client(cerebellum_windows::spawn::spawn_command(&mut command).unwrap());
    let rt = runtime();
    let mut pipe = {
        let _entered = rt.enter();
        pipe.accept_tokio_pipe_server(client.0.id(), Instant::now() + LIMIT)
            .expect("accept only the fixture client PID")
    };
    rt.block_on(async {
        timeout(LIMIT, async {
            authenticate_server(
                &mut pipe,
                &connection.key,
                &connection.daemon_id,
                &connection.daemon_ver,
                LIMIT,
            )
            .await
            .expect("authenticate the inherited registration");
            let hello = get(&mut pipe).await;
            assert_eq!(
                (hello.header.ty, hello.header.corr),
                (FrameType::Hello, HELLO)
            );
            let hello: ModuleHelloBody = serde_json::from_slice(&hello.body).unwrap();
            assert_eq!(hello.manifest.module_id, "native-registration-fixture");
            let ack = ModuleHelloAckBody {
                negotiated_ver: PROTOCOL_VERSION,
                subc_ops: vec![APP_LAUNCH_SUSPENDED_OP.into(), APP_LAUNCH_SETTLED_OP.into()],
                subc_capabilities: vec![APP_LAUNCH_SUSPENDED_CAPABILITY.into()],
                storage: None,
                machine_id: None,
                resume_token: None,
            };
            put(
                &mut pipe,
                frame(
                    FrameType::HelloAck,
                    HELLO,
                    serde_json::to_vec(&ack).unwrap(),
                ),
            )
            .await;
            supervise(&mut pipe, &client.0, case, &scratch.0).await;
        })
        .await
        .expect("fixture registration finished within the deadline");
    });
    // SAFETY: The child handle remains owned here through the bounded wait.
    assert_eq!(
        unsafe { WaitForSingleObject(client.0.as_raw_handle(), WAIT_MS) },
        WAIT_OBJECT_0
    );
    assert!(
        client.0.wait().unwrap().success(),
        "fixture SDK client passed its assertions"
    );
}

async fn supervise(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    client: &Child,
    case: Case,
    dir: &Path,
) {
    let target = Target::new(&dir.join("fixture.exe"));
    let foreign = (case == Case::ForeignThread).then(|| Target::new(&dir.join("fixture.exe")));
    let thread_owner = foreign.as_ref().unwrap_or(&target);
    target.assert_never_resumed();
    let receiver = client.as_handle();
    let transfer = || {
        let mut reply = target.transfer(
            receiver,
            thread_owner,
            case == Case::InheritedProcess,
            case == Case::InheritedThread,
        );
        if case == Case::StaleTime {
            reply.creation_time -= 1;
        }
        target.assert_remote_pair(receiver, thread_owner, &reply);
        reply
    };
    let early = if case == Case::Early {
        assert_marker(&get(pipe).await, PREPARED);
        let reply = transfer();
        // The supervisor stages the copies, but the client must not own them
        // via the SDK until a response actually answers a sent request.
        let unsent = AppLaunchSuspendedReply {
            launch_id: "reply-before-handoff".into(),
            ..reply.clone()
        };
        put(
            pipe,
            create_reply(LaunchReplies::CORRELATIONS.start, &unsent),
        )
        .await;
        put(pipe, marker(CHECK)).await;
        assert_marker(&get(pipe).await, CHECK);
        target.assert_remote_pair(receiver, thread_owner, &reply);
        put(pipe, marker(HANDOFF)).await;
        Some(reply)
    } else {
        None
    };

    let request = get(pipe).await;
    assert_eq!(
        (
            request.header.ty,
            request.header.channel,
            request.header.epoch,
            request.header.corr
        ),
        (FrameType::Request, 0, 0, LaunchReplies::CORRELATIONS.start)
    );
    let expected = launch_request(dir);
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"op": APP_LAUNCH_SUSPENDED_OP,
        "image": expected.image, "arguments": expected.arguments, "working_directory": expected.working_directory})
    );

    if case == Case::Late {
        assert_marker(&get(pipe).await, WAITER_GONE);
    }
    let reply = early.unwrap_or_else(transfer);
    let corr = request.header.corr;
    if case == Case::Match {
        fragmented_reply(pipe, create_reply(corr, &reply)).await;
    } else {
        put(pipe, create_reply(corr, &reply)).await;
    }
    put(pipe, marker(CHECK)).await;
    assert_marker(&get(pipe).await, CHECK);

    if case == Case::Match {
        // Replay while the first SDK value is still alive. A second conversion
        // that is discarded would close its handles out from under that owner.
        target.assert_remote_pair(receiver, thread_owner, &reply);
        put(pipe, create_reply(corr, &reply)).await;
        put(pipe, marker(REPLAY)).await;
        assert_marker(&get(pipe).await, REPLAY);
        target.assert_remote_pair(receiver, thread_owner, &reply);
    }

    if case != Case::Late {
        target.assert_remote_pair(receiver, thread_owner, &reply);
        target.assert_never_resumed();
        put(pipe, marker(RELEASE)).await;
        if case == Case::WrongImage {
            let settle = get(pipe).await;
            assert_eq!(
                (settle.header.ty, settle.header.corr),
                (FrameType::Request, corr + 1)
            );
            let body: serde_json::Value = serde_json::from_slice(&settle.body).unwrap();
            assert_eq!(
                body,
                serde_json::json!({"op": APP_LAUNCH_SETTLED_OP, "launch_id": reply.launch_id, "outcome": "terminated"})
            );
            put(pipe, frame(FrameType::Response, corr + 1, b"{}".to_vec())).await;
        }
        assert_marker(&get(pipe).await, RELEASE);
    }
    // Do not count client-process teardown as proof that the SDK closed its handles.
    assert_pair_closed(receiver, &reply);
    if case == Case::WrongImage {
        assert!(target.process().wait_for_exit_signal(0).unwrap());
    } else {
        target.assert_never_resumed();
        target.reap();
        if let Some(foreign) = &foreign {
            foreign.assert_never_resumed();
            foreign.reap();
        }
    }
    put(pipe, marker(FINISH)).await;
}

async fn fragmented_reply(pipe: &mut (impl AsyncRead + AsyncWrite + Unpin), reply: Frame) {
    let header = reply.header.encode();
    let before = marker(FRAGMENT);
    let mut first = before.header.encode().to_vec();
    first.extend_from_slice(&before.body);
    first.extend_from_slice(&header[..1]);
    // Write the marker and a byte of the next header together. The client
    // must tick with its read pending before we send the rest of the header.
    pipe.write_all(&first).await.unwrap();
    assert_marker(&get(pipe).await, TICK_HEADER);
    let mut second = header[1..].to_vec();
    second.push(reply.body[0]);
    pipe.write_all(&second).await.unwrap();
    assert_marker(&get(pipe).await, TICK_BODY);
    pipe.write_all(&reply.body[1..]).await.unwrap();
}

#[test]
#[ignore = "helper: re-executed by the registration supervisor with its own authenticated pipe"]
fn registration_client() {
    let dir = PathBuf::from(std::env::var_os(DIR_ENV).unwrap());
    let name = std::env::var(CASE_ENV).unwrap();
    let case = Case::ALL
        .into_iter()
        .find(|case| format!("{case:?}") == name)
        .unwrap();
    let connection = connection_file::read(dir.join("private").join("connection.json")).unwrap();
    assert!(
        subc_os::supervised(),
        "validate the startup pipe before starting Tokio"
    );
    runtime().block_on(async {
        timeout(LIMIT, registration_client_on_pipe(case, &dir, &connection))
            .await
            .expect("client finished within the deadline");
    });
}

async fn registration_client_on_pipe(case: Case, dir: &Path, info: &ConnectionInfo) {
    let handoff = RegistrationHandoff::take_before_any_spawn()
        .unwrap()
        .expect("adopt only the inherited registration");
    let (reader, mut wire) = handoff.authenticate(info, LIMIT, HELLO).await.unwrap();
    let hello = ModuleHelloBody {
        manifest: ModuleManifest::builder("native-registration-fixture", "0.0.0").build(),
        protocol_ver: PROTOCOL_VERSION,
        control_ops: None,
        launch_nonce: None,
        module_capabilities: None,
        resume_token: None,
    };
    put(
        &mut wire,
        frame(FrameType::Hello, HELLO, serde_json::to_vec(&hello).unwrap()),
    )
    .await;
    let replies = reader.launch_replies();
    let (ack, mut reader) = read(reader).await;
    assert_eq!(
        (ack.header.ty, ack.header.corr),
        (FrameType::HelloAck, HELLO)
    );
    assert_eq!(replies.support(), LaunchSupport::Ready);
    let (writer, mut frames) = mpsc::channel(64);
    let prepared = replies
        .reserve_create(&writer, launch_request(dir))
        .unwrap();
    if case == Case::Early {
        assert!(frames.is_empty());
        put(&mut wire, marker(PREPARED)).await;
        let (barrier, next) = read(reader).await;
        reader = next;
        assert_marker(&barrier, CHECK);
        assert!(
            frames.is_empty(),
            "the reserved correlation was still unsent"
        );
        put(&mut wire, marker(CHECK)).await;
        let (barrier, next) = read(reader).await;
        reader = next;
        assert_marker(&barrier, HANDOFF);
    }

    let sent = prepared.handoff(|| Ok::<_, ()>(())).unwrap().unwrap();
    put(&mut wire, frames.try_recv().unwrap()).await;
    if case == Case::Late {
        assert!(matches!(
            sent.receive(Duration::ZERO),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        drop(sent);
        assert_eq!(
            writer.capacity(),
            64,
            "receiver loss retired the unsent settlement"
        );
        put(&mut wire, marker(WAITER_GONE)).await;
        let (barrier, reader) = read(reader).await;
        assert_marker(&barrier, CHECK);
        assert!(
            frames.is_empty(),
            "dropping a late SDK pair sends no settlement"
        );
        put(&mut wire, marker(CHECK)).await;
        assert_marker(&read(reader).await.0, FINISH);
        return;
    }

    let (barrier, mut reader) = if case == Case::Match {
        let (before, reader) = read(reader).await;
        assert_marker(&before, FRAGMENT);
        // The idle branch must not take ownership of or restart the pending read.
        let mut pending = std::pin::pin!(read(reader));
        for tick in [TICK_HEADER, TICK_BODY] {
            tokio::select! {
                biased;
                _ = &mut pending => panic!("a partial response is not a complete frame"),
                () = sleep(Duration::from_millis(40)) => put(&mut wire, marker(tick)).await,
            }
        }
        pending.await
    } else {
        read(reader).await
    };
    assert_marker(&barrier, CHECK);
    let app = sent
        .receive(Duration::ZERO)
        .expect("one SDK conversion before the ordered barrier")
        .unwrap();
    assert_native_facts(&app, case, dir);
    put(&mut wire, marker(CHECK)).await;

    if case == Case::Match {
        let (barrier, next) = read(reader).await;
        reader = next;
        assert_marker(&barrier, REPLAY);
        assert!(matches!(
            sent.receive(Duration::ZERO),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ));
        assert_native_facts(&app, case, dir);
        put(&mut wire, marker(REPLAY)).await;
    }
    let (barrier, reader) = read(reader).await;
    assert_marker(&barrier, RELEASE);
    if case == Case::WrongImage {
        // Exercise termination and settlement after a mapped-image mismatch
        // on a bound pair. The cleanup decision is tested in cerebellum-computer.
        let settle = sent
            .prepare_settlement(&app, AppLaunchOutcome::Terminated)
            .unwrap();
        terminate_daemon_process(&app).unwrap();
        assert!(wait_for_daemon_process_exit(&app, WAIT_MS).unwrap());
        sent.settle(settle);
        app.finish();
        put(&mut wire, frames.try_recv().unwrap()).await;
        // The server sends a settlement acknowledgment before allowing exit.
        // It must be consumed by the registration reader, not the caller.
    } else {
        drop(app);
        drop(sent);
    }
    assert_eq!(writer.capacity(), 64);
    assert!(frames.is_empty());
    put(&mut wire, marker(RELEASE)).await;
    assert_marker(&read(reader).await.0, FINISH);
}

fn assert_native_facts(app: &SuspendedApp, case: Case, dir: &Path) {
    let facts = daemon_app_handle_facts(app).expect("read SDK process and thread handles");
    assert_eq!(app.launch_id(), "owned-fixture");
    assert_eq!(facts.pid, app.pid());
    assert_eq!(
        facts.creation_time == app.creation_time(),
        case != Case::StaleTime
    );
    assert_eq!(facts.thread_pid == app.pid(), case != Case::ForeignThread);
    assert_eq!(facts.process_inheritable, case == Case::InheritedProcess);
    assert_eq!(facts.thread_inheritable, case == Case::InheritedThread);
    if matches!(case, Case::Match | Case::WrongImage) {
        let process = clone_daemon_process(app).unwrap();
        let name = if case == Case::WrongImage {
            "same-bytes-other-file.exe"
        } else {
            "fixture.exe"
        };
        let locked = lock_image_file(&dir.join(name)).unwrap();
        let mapping = process.image_mapping(&locked).unwrap();
        if case == Case::WrongImage {
            assert!(matches!(mapping, ImageMappingReading::NtStatus(_)));
        } else {
            assert_eq!(
                mapping,
                ImageMappingReading::SameFile(file_identity(locked.read_only_handle()).unwrap())
            );
        }
    }
}

#[test]
fn windows_registration_matches_fragmented_reply_once() {
    run(Case::Match);
}

#[test]
fn windows_registration_ignores_reply_before_create_handoff() {
    run(Case::Early);
}

#[test]
fn windows_registration_closes_late_transfer_without_resuming() {
    run(Case::Late);
}

#[test]
fn windows_registration_only_closes_unbound_pairs() {
    for case in [
        Case::StaleTime,
        Case::ForeignThread,
        Case::InheritedProcess,
        Case::InheritedThread,
    ] {
        run(case);
    }
}

#[test]
fn windows_registration_reaps_bound_fixture_after_image_mismatch() {
    run(Case::WrongImage);
}

#[test]
fn windows_in_job_mapping_refusal_keeps_its_own_cleanup() {
    let scratch = Scratch::new();
    scratch.images();
    let mut suspended = None;
    cerebellum_windows::suspended_process(&scratch.0.join("fixture.exe"), &mut suspended).unwrap();
    let suspended = suspended.unwrap();
    let child = suspended.process();
    assert_eq!(
        child.in_job().unwrap(),
        cerebellum_windows::current_process_in_job().unwrap()
    );
    let observer = cerebellum_windows::retain_image_process(child.pid()).unwrap();
    let other = lock_image_file(&scratch.0.join("same-bytes-other-file.exe")).unwrap();
    assert!(matches!(
        child.image_mapping(&other).unwrap(),
        ImageMappingReading::NtStatus(_)
    ));
    assert!(!observer.wait_for_exit_signal(0).unwrap());
    drop(suspended);
    assert!(observer.wait_for_exit_signal(WAIT_MS).unwrap());
}
