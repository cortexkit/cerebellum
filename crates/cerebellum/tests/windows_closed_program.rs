// Its own binary: it starts itself again as another program of the person, one
// without the debug privilege that an administrator's test run has.
#![cfg(windows)]

use cerebellum_windows::process_rights_fixture::{
    as_windows_writes, give_up_debug_privilege, open_process_error, process_access_list,
};
use cerebellum_windows::{lock_image_file, retain_image_process, ImageMappingReading};
use std::io::Read;
use std::process::{Child, Command, Stdio};

const LOOK_AT: &str = "CEREBELLUM_TEST_LOOK_AT_PROCESS";
const ACCESS_DENIED: Option<i32> = Some(5);

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The real program, held in the middle of its work: its manifest is longer than
/// this small pipe takes, and nobody reads on after the first byte. By then the
/// program has closed itself to others.
fn running_program() -> (Running, std::io::PipeReader) {
    let (mut manifest, output) = std::io::pipe().unwrap();
    let binary = cortexkit_test_support::ckdev_binary(env!("CARGO_BIN_EXE_ck-cerebellum"));
    let mut command = Command::new(&binary);
    command
        .arg("--manifest")
        .stdin(Stdio::null())
        .stdout(output);
    let program = Running(cerebellum_windows::spawn::spawn_command(&mut command).unwrap());
    drop(command);
    manifest.read_exact(&mut [0]).unwrap();
    (program, manifest)
}

#[test]
fn windows_the_program_leaves_others_exactly_the_rights_to_recognize_it() {
    if let Ok(pid) = std::env::var(LOOK_AT) {
        return look_at(pid.parse().unwrap());
    }
    let (mut program, _manifest) = running_program();
    let person = cerebellum_windows::current_process_token_user_sid().unwrap();
    assert_eq!(
        process_access_list(&program.0).unwrap(),
        as_windows_writes(&format!(
            "D:P(A;;0x101401;;;{person})(A;;0x101001;;;S-1-3-4)"
        ))
        .unwrap()
    );

    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "windows_the_program_leaves_others_exactly_the_rights_to_recognize_it",
            "--nocapture",
        ])
        .env(LOOK_AT, program.0.id().to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let look = cerebellum_windows::spawn::spawn_command(&mut command)
        .and_then(Child::wait_with_output)
        .unwrap();
    assert!(
        look.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&look.stdout),
        String::from_utf8_lossy(&look.stderr)
    );
    assert!(
        program.0.try_wait().unwrap().is_none(),
        "the program had ended, so the look showed nothing"
    );
}

/// What the program that Chrome starts does before it trusts Browser and Computer
/// Use, and what no program may do.
fn look_at(pid: u32) {
    give_up_debug_privilege().unwrap();
    for (right, access) in [
        ("PROCESS_CREATE_THREAD", 0x0002),
        ("PROCESS_VM_OPERATION", 0x0008),
        ("PROCESS_VM_READ", 0x0010),
        ("PROCESS_VM_WRITE", 0x0020),
        ("PROCESS_DUP_HANDLE", 0x0040),
        ("PROCESS_SET_INFORMATION", 0x0200),
        ("PROCESS_SUSPEND_RESUME", 0x0800),
        ("WRITE_DAC", 0x0004_0000),
    ] {
        assert_eq!(open_process_error(pid, access), ACCESS_DENIED, "{right}");
    }

    let process = retain_image_process(pid).expect("the program can be recognized");
    assert!(process.token_facts().is_some());
    let own = lock_image_file(&process.image_path().unwrap()).unwrap();
    let own = process.image_mapping(&own).unwrap();
    assert!(matches!(own, ImageMappingReading::SameFile(_)), "{own:x?}");
    let other = lock_image_file(&std::env::current_exe().unwrap()).unwrap();
    let other = process.image_mapping(&other).unwrap();
    assert!(
        matches!(other, ImageMappingReading::NtStatus(_)),
        "{other:x?}"
    );
}
