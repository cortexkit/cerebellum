use super::*;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};

const ROLE: &str = "CEREBELLUM_TEST_CLOSED_PROCESS_ROLE";

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(role: &str) -> Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            concat!(
                module_path!(),
                "::windows_a_program_closed_to_others_can_be_the_window_in_front"
            )
            .split_once("::")
            .unwrap()
            .1,
            "--nocapture",
        ])
        .env(ROLE, role)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cerebellum_windows::spawn::spawn_command(&mut command).unwrap()
}

/// Alfonso's desktop app closes its process to the other programs of the same
/// person in exactly this way. It must still be known when it is in front.
///
/// The test starts itself twice: as the closed program, and as a program without
/// the debug privilege that an administrator's test run has.
#[test]
fn windows_a_program_closed_to_others_can_be_the_window_in_front() {
    match std::env::var(ROLE).as_deref() {
        Ok("closed") => {
            subc_os::windows_acl::restrict_current_process().unwrap();
            println!("\nclosed");
            // Ends when the test closes the pipe.
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
        }
        Ok(pid) => read_closed_process(pid.parse().unwrap()),
        Err(_) => {
            let mut closed = Running(start("closed"));
            let ready = BufReader::new(closed.0.stdout.take().unwrap())
                .lines()
                .map_while(Result::ok)
                .any(|line| line == "closed");
            assert!(ready, "the program ended before it closed itself");
            let reader = start(&closed.0.id().to_string())
                .wait_with_output()
                .unwrap();
            assert!(
                reader.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&reader.stdout),
                String::from_utf8_lossy(&reader.stderr)
            );
        }
    }
}

fn read_closed_process(pid: u32) {
    cerebellum_windows::process_rights_fixture::give_up_debug_privilege().unwrap();
    assert!(
        cerebellum_windows::retain_image_process(pid).is_err(),
        "the program isn't closed, so this test shows nothing"
    );
    let process = window_process(pid).expect("the few rights that stay open");
    assert_eq!(process.pid(), pid);
    assert!(generation(&process).is_some());
    assert!(token_integrity(process.token_facts()) != TokenIntegrity::Unreadable);
}
