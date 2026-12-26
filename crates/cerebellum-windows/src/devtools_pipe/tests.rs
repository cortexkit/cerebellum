use super::*;
use std::io::{Read, Write};
use std::os::windows::{ffi::OsStringExt, process::CommandExt};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

fn descriptor() -> PipeDescriptor {
    PipeDescriptor::new(&[
        &crate::current_process_token_user_sid().unwrap(),
        "S-1-5-18",
    ])
    .unwrap()
}

#[test]
fn windows_devtools_pipe_first_instance_rejects_a_preexisting_name() {
    let name = fresh_name().unwrap();
    let descriptor = descriptor();
    // Two available instance slots isolate FIRST_PIPE_INSTANCE from the
    // one-instance cap. The same name would otherwise accept another server.
    let _occupied = create_server(&name, &descriptor, Direction::Command, 2).unwrap();
    let error = create_server(&name, &descriptor, Direction::Command, 2).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));
}

#[test]
fn windows_devtools_pipe_rejects_a_second_client() {
    let name = fresh_name().unwrap();
    let _server = create_server(&name, &descriptor(), Direction::Response, 1).unwrap();
    let _client = open_client(&name, Direction::Response).unwrap();
    let error = open_client(&name, Direction::Response).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(ERROR_PIPE_BUSY as i32));
}

const PEER_NAME_ENV: &str = "CK_TEST_DEVTOOLS_PEER_NAME";

#[test]
#[ignore = "helper: subprocess entry point for the foreign DevTools pipe client test"]
fn foreign_client_fixture() {
    let name: Vec<_> = std::env::var_os(PEER_NAME_ENV)
        .unwrap()
        .encode_wide()
        .chain([0])
        .collect();
    let mut client = std::fs::File::from(open_client(&name, Direction::Response).unwrap());
    client.write_all(b"x").unwrap();
    // Keep the connection live until the parent has read the client PID.
    assert_eq!(std::io::stdin().read(&mut [0]).unwrap(), 0);
}

#[test]
fn windows_devtools_pipe_rejects_a_foreign_client() {
    let name = fresh_name().unwrap();
    let server = create_server(&name, &descriptor(), Direction::Response, 1).unwrap();
    let pipe = OverlappedPipe::new(server);
    let root = std::env::temp_dir().join(OsString::from_wide(&name[9..name.len() - 1]));
    std::fs::create_dir(&root).unwrap();
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let root = Scratch(root);
    let image = root.0.join("peer.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &image).unwrap();
    let mut command = Command::new(image);
    command
        .args([
            "--ignored",
            "--exact",
            "devtools_pipe::tests::foreign_client_fixture",
        ])
        .env(PEER_NAME_ENV, OsString::from_wide(&name[..name.len() - 1]))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = Child(crate::spawn::spawn_command(&mut command).unwrap());
    let server = pipe.handle().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    // A read before the first client connects returns PIPE_LISTENING. Wait
    // for the PID instead, then check the actual connected process.
    while named_pipe_client_pid(server.as_handle()).ok() != Some(child.0.id()) {
        assert!(Instant::now() < deadline, "fixture never connected");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(pipe.read(&mut [0], Some(deadline)).unwrap(), 1);
    assert_eq!(
        require_client_process(&server, std::process::id())
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    drop(child.0.stdin.take());
    assert!(child.0.wait().unwrap().success());
}
