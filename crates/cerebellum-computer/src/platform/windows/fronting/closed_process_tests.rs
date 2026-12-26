use super::*;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};

const CLOSED_CHILD: &str = "CEREBELLUM_TEST_CLOSED_CHILD";

struct Stopped(Child);

impl Drop for Stopped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Alfonso's desktop app closes its process to the other programs of the same
/// person in exactly this way. It must still be known when it is in front.
#[test]
fn windows_a_program_closed_to_others_can_be_the_window_in_front() {
    if std::env::var_os(CLOSED_CHILD).is_some() {
        subc_os::windows_acl::restrict_current_process().unwrap();
        println!("\nclosed");
        // Ends when the parent closes the pipe.
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        return;
    }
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
        .env(CLOSED_CHILD, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = Stopped(cerebellum_windows::spawn::spawn_command(&mut command).unwrap());
    let output = BufReader::new(child.0.stdout.take().unwrap());
    assert!(
        output
            .lines()
            .map_while(Result::ok)
            .any(|line| line == "closed"),
        "the child ended before it closed its process"
    );
    let pid = child.0.id();
    assert!(
        cerebellum_windows::retain_image_process(pid).is_err(),
        "the child isn't closed, so this test shows nothing"
    );
    let process = window_process(pid).expect("the few rights that stay open");
    assert_eq!(process.pid(), pid);
    assert!(generation(&process).is_some());
    assert!(token_integrity(process.token_facts()) != TokenIntegrity::Unreadable);
}
