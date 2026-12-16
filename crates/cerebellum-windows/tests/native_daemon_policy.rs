//! Owns the suspended child and starts a fresh consumer process so the SDK can take its inherited pipe once.
#![cfg(windows)]

#[path = "support/registration_handles.rs"]
#[allow(
    dead_code,
    reason = "the transfer tests also use explicit fixture reaping"
)]
mod handles;
#[path = "support/daemon_policy_wire.rs"]
mod wire;

use handles::{assert_pair_closed, Target, WAIT_MS};
use std::io::Read;
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Instant;
use std::{env, fs};
use subc_os::registration_channel::{RegistrationPipe, DAEMON_PID_ENV, REGISTRATION_PIPE_ENV};
use subc_protocol::session::{
    APP_LAUNCH_SETTLED_OP, APP_LAUNCH_SUSPENDED_CAPABILITY, APP_LAUNCH_SUSPENDED_OP,
};
use subc_protocol::{Frame, FrameType, ModuleHelloAckBody, ModuleHelloBody, PROTOCOL_VERSION};
use subc_transport::{authenticate_server, connection_file, read_frame, ConnectionInfo, Endpoint};
use tokio::io::{AsyncRead, AsyncWrite};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::WaitForSingleObject;
use wire::{
    envelope, frame, launch_request, marker, send, CHECKED, FINISH, HELLO_CORR, LIMIT, MODULE_ID,
    PAIR_READY,
};

const CONSUMER_EXE_ENV: &str = "CK_TEST_DAEMON_POLICY_CONSUMER_EXE";
const CONSUMER_CASE: &str = "platform::windows::launch::daemon::native_policy::windows_daemon_policy_refuses_mapped_image_before_resume";
const ACTUAL_IMAGE: &str = "loaded.exe";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        // Keep the copied test executable outside the build tree and do not
        // consult the operator's settings or use their temporary directory.
        let system = cerebellum_windows::windows_system_directory().unwrap();
        let parent = system.ancestors().last().unwrap().join("tmp");
        fs::create_dir_all(&parent).unwrap();
        let unique = u128::from_le_bytes(connection_file::generate_daemon_id().unwrap());
        let path = parent.join(format!("ck-native-daemon-policy-{unique:032x}"));
        assert!(!path.exists(), "require a fresh fixture directory");
        cortexkit_lease::create_private_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Consumer(Child);

impl Consumer {
    fn assert_exact_pass(&mut self) {
        // SAFETY: The consumer's process handle is live and owned by Child.
        assert_eq!(
            unsafe { WaitForSingleObject(self.0.as_raw_handle(), WAIT_MS) },
            WAIT_OBJECT_0
        );
        let status = self.0.wait().unwrap();
        let mut output = String::new();
        self.0
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut output)
            .unwrap();
        assert!(
            status.success(),
            "the consumer libtest exited unsuccessfully"
        );
        let passes: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("test ") && line.ends_with(" ... ok"))
            .collect();
        assert_eq!(passes, [format!("test {CONSUMER_CASE} ... ok")]);
        assert!(output
            .lines()
            .any(|line| line.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored;")));
    }
}

impl Drop for Consumer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "needs the exact cerebellum-computer test executable built by the native CI step"]
fn windows_daemon_policy_fixture_supervisor() {
    let exe = PathBuf::from(
        env::var_os(CONSUMER_EXE_ENV).expect("exact cargo-built consumer executable"),
    );
    let scratch = Scratch::new();
    let private = scratch.0.join("auth");
    cortexkit_lease::create_private_dir(&private).unwrap();
    let connection_path = private.join("connection.json");
    let info = ConnectionInfo {
        schema: connection_file::SCHEMA_VERSION,
        wire_version: None,
        endpoints: vec![Endpoint {
            host: "127.0.0.1".into(),
            port: 1,
        }],
        key: connection_file::generate_key().unwrap(),
        daemon_id: connection_file::generate_daemon_id().unwrap(),
        pid: std::process::id(),
        daemon_ver: MODULE_ID.into(),
    };
    connection_file::write_atomic(&connection_path, &info)
        .expect("write the private fixture connection file");

    let system = cerebellum_windows::windows_system_directory().unwrap();
    let actual = scratch.0.join(ACTUAL_IMAGE);
    let expected = scratch.0.join(wire::EXPECTED_IMAGE);
    fs::copy(system.join("where.exe"), &actual).unwrap();
    fs::copy(&actual, &expected).unwrap();
    assert!(fs::read(&actual).unwrap() == fs::read(&expected).unwrap());

    let pipe = RegistrationPipe::new().unwrap();
    let isolated_exe = scratch.0.join("policy-consumer.exe");
    fs::copy(exe, &isolated_exe).unwrap();
    let mut command = Command::new(isolated_exe);
    command
        .args([
            CONSUMER_CASE,
            "--exact",
            "--ignored",
            "--test-threads=1",
            "--format=pretty",
        ])
        .env(REGISTRATION_PIPE_ENV, pipe.name())
        .env(DAEMON_PID_ENV, std::process::id().to_string())
        .env(wire::CONNECTION_ENV, connection_path)
        .env(wire::FIXTURE_ENV, &scratch.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    let mut consumer = Consumer(cerebellum_windows::spawn::spawn_command(&mut command).unwrap());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut pipe = {
        let _entered = rt.enter();
        pipe.accept_tokio_pipe_server(consumer.0.id(), Instant::now() + LIMIT)
            .expect("accept only the fixture consumer PID")
    };
    rt.block_on(async {
        tokio::time::timeout(LIMIT, supervise(&mut pipe, &info, &consumer.0, &scratch.0))
            .await
            .expect("finish the isolated native policy exchange");
    });
    consumer.assert_exact_pass();
    println!("verified isolated policy consumer: {CONSUMER_CASE}");
}

async fn get(pipe: &mut (impl AsyncRead + Unpin)) -> Frame {
    read_frame(pipe)
        .await
        .expect("read fixture frame")
        .expect("fixture pipe still open")
}

async fn supervise(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    info: &ConnectionInfo,
    consumer: &Child,
    fixture: &Path,
) {
    authenticate_server(pipe, &info.key, &info.daemon_id, &info.daemon_ver, LIMIT)
        .await
        .unwrap_or_else(|_| panic!("authenticate the isolated fixture consumer"));
    let hello = get(pipe).await;
    assert_eq!(envelope(&hello), (FrameType::Hello, 0, 0, HELLO_CORR));
    let hello: ModuleHelloBody = serde_json::from_slice(&hello.body).unwrap();
    assert_eq!(hello.manifest.module_id, MODULE_ID);
    let ack = ModuleHelloAckBody {
        negotiated_ver: PROTOCOL_VERSION,
        subc_ops: vec![APP_LAUNCH_SUSPENDED_OP.into(), APP_LAUNCH_SETTLED_OP.into()],
        subc_capabilities: vec![APP_LAUNCH_SUSPENDED_CAPABILITY.into()],
        storage: None,
        machine_id: None,
        resume_token: None,
    };
    send(
        pipe,
        frame(
            FrameType::HelloAck,
            HELLO_CORR,
            serde_json::to_vec(&ack).unwrap(),
        ),
    )
    .await;

    let request = get(pipe).await;
    let corr = cerebellum_windows::LaunchReplies::CORRELATIONS.start;
    assert_eq!(envelope(&request), (FrameType::Request, 0, 0, corr));
    let expected = launch_request(fixture);
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"op": APP_LAUNCH_SUSPENDED_OP,
        "image": expected.image, "arguments": [], "working_directory": expected.working_directory})
    );

    // Keep ownership here until after the consumer proves exit and settlement.
    // Dropping Target is emergency cleanup only; it cannot satisfy the wait below.
    let target = Target::new(&fixture.join(ACTUAL_IMAGE));
    let receiver = consumer.as_handle();
    let reply = target.transfer(receiver, &target, false, false);
    assert_eq!(reply.launch_id, wire::LAUNCH_ID);
    target.assert_remote_pair(receiver, &target, &reply);
    target.assert_never_resumed();
    send(
        pipe,
        frame(
            FrameType::Response,
            corr,
            serde_json::to_vec(&reply).unwrap(),
        ),
    )
    .await;
    send(pipe, marker(PAIR_READY)).await;

    let settle = get(pipe).await;
    assert_eq!(envelope(&settle), (FrameType::Request, 0, 0, corr + 1));
    let body: serde_json::Value = serde_json::from_slice(&settle.body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"op": APP_LAUNCH_SETTLED_OP, "launch_id": wire::LAUNCH_ID, "outcome": "terminated"})
    );
    assert!(
        target.process().wait_for_exit_signal(0).unwrap(),
        "consumer guard terminated and waited for the owned child"
    );
    assert_eq!(
        envelope(&get(pipe).await),
        (FrameType::Request, 0, 0, CHECKED)
    );
    assert_pair_closed(receiver, &reply);
    send(pipe, frame(FrameType::Response, corr + 1, b"{}".to_vec())).await;
    send(pipe, marker(FINISH)).await;
}
