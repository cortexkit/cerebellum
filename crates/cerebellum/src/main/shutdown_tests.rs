use super::finish_shutdown;
use cerebellum_core::must_finish::MustFinishCounter;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::{sleep, timeout};

const LIMIT: Duration = Duration::from_millis(20);
const HANG_GUARD: Duration = Duration::from_secs(5);
const READY: &str = "BLOCKING_WORK_READY";
const CHILD_EXE: &str = if cfg!(windows) {
    "ckdev-shutdown-child.exe"
} else {
    "ckdev-shutdown-child"
};
const WITH_HOLD: &str = "CEREBELLUM_TEST_SHUTDOWN_HOLD";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        #[cfg(windows)]
        let temporary = std::env::temp_dir();
        #[cfg(not(windows))]
        let temporary = PathBuf::from("/tmp");
        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce).unwrap();
        let path = temporary.join(format!(
            "cerebellum-shutdown-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        cerebellum_core::private_fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "helper: fixture process for the runtime shutdown tests"]
fn shutdown_child() {
    if std::env::current_exe().unwrap().file_name() != Some(CHILD_EXE.as_ref()) {
        return;
    }
    // The test process itself has to exit with this worker still alive.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (started, running) = std::sync::mpsc::channel();
    runtime.spawn_blocking(move || {
        started.send(()).unwrap();
        loop {
            std::thread::park();
        }
    });
    running.recv_timeout(HANG_GUARD).unwrap();

    let work = std::sync::Arc::new(MustFinishCounter::new());
    let held = std::env::var_os(WITH_HOLD).is_some();
    let (finished, complete) = std::sync::mpsc::channel();
    if held {
        let work = work.clone();
        let (started, running) = std::sync::mpsc::channel();
        runtime.spawn_blocking(move || {
            let _guard = work.try_hold().unwrap();
            started.send(()).unwrap();
            assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0, "expected EOF");
            finished.send(()).unwrap();
        });
        running.recv_timeout(HANG_GUARD).unwrap();
    }
    println!("\n{READY}");
    io::stdout().flush().unwrap();
    finish_shutdown(runtime, LIMIT, &work);
    if held {
        complete.try_recv().expect("held work had not finished");
    }
}

async fn run_child(held: bool) {
    let fixture = Fixture::new();
    let image = fixture.0.join(CHILD_EXE);
    std::fs::copy(std::env::current_exe().unwrap(), &image).unwrap();
    let mut command = Command::new(image);
    command
        .args([
            "--exact",
            "shutdown_tests::shutdown_child",
            "--ignored",
            "--nocapture",
        ])
        .env("RUST_TEST_THREADS", "1")
        .env_remove(WITH_HOLD)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if held {
        command.env(WITH_HOLD, "1");
    }
    #[cfg(windows)]
    let mut child = cerebellum_windows::spawn::spawn_tokio_command(&mut command).unwrap();
    #[cfg(not(windows))]
    let mut child = command.spawn().unwrap();

    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = timeout(HANG_GUARD, async {
        while let Some(line) = lines.next_line().await? {
            if line == READY {
                return Ok(true);
            }
        }
        Ok::<_, io::Error>(false)
    })
    .await;
    let before_release = if held && matches!(ready, Ok(Ok(true))) {
        sleep(10 * LIMIT).await;
        child.try_wait().unwrap()
    } else {
        None
    };
    drop(child.stdin.take());
    let status = match timeout(HANG_GUARD, child.wait()).await {
        Ok(status) => status.unwrap(),
        Err(_) => {
            let _ = timeout(HANG_GUARD, child.kill()).await;
            panic!("shutdown child did not exit after blocking shutdown should have ended");
        }
    };
    assert!(matches!(ready, Ok(Ok(true))), "child readiness: {ready:?}");
    assert_eq!(before_release, None, "exited before releasing held work");
    assert!(status.success(), "shutdown child exited with {status}");
}

#[tokio::test]
async fn shutdown_leaves_stalled_blocking_work_behind() {
    run_child(false).await;
}

#[tokio::test]
async fn shutdown_waits_for_held_work_past_the_runtime_limit() {
    run_child(true).await;
}
