use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};

const PHASE_LOG_ENV: &str = "CEREBELLUM_MANAGED_SETTINGS_FIXTURE_PHASE_LOG";
const PHASE_LOG_LIMIT: u64 = 1024;
pub(super) const DIAGNOSTIC_PREFIX: &str = "fixture diagnostic: ";

/// When this process began running a fenced test as the relaunched child.
static CHILD_STARTED: OnceLock<Instant> = OnceLock::new();

/// How long a wait inside a live test may still take.
///
/// The parent kills a child that runs for the whole `hang_guard`, and with it
/// everything the child knows about the module it was waiting for. All waits of
/// one child therefore share a limit that ends a quarter earlier, so that the
/// child fails first and its failure prints what the module wrote.
#[allow(dead_code)] // Not every test binary that includes this file waits on a module.
pub fn remaining_wait(hang_guard: Duration) -> Duration {
    match CHILD_STARTED.get() {
        Some(started) => (hang_guard * 3 / 4).saturating_sub(started.elapsed()),
        None => hang_guard,
    }
}

/// Relaunch with fenced process directories: the embedded daemon resolves its
/// user config path and trust anchor from its own environment.
pub async fn fenced_home(test: &str, hang_guard: Duration) -> Option<PathBuf> {
    const FIXTURE_HOME: &str = "CEREBELLUM_MANAGED_SETTINGS_FIXTURE_HOME";
    if let Some(home) = std::env::var_os(FIXTURE_HOME) {
        CHILD_STARTED.get_or_init(Instant::now);
        record_phase("entered exact child test");
        return Some(home.into());
    }
    // Concurrent cold daemon launches on the Mac test host can stall before
    // any child publishes its connection file. Serialize the parent launches
    // within this test binary, not the concurrent clients inside each child.
    // The full startup and shutdown of each child still has one hang guard.
    #[cfg(target_os = "macos")]
    let _launch = {
        static LAUNCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        LAUNCH.lock().await
    };
    let home = cortexkit_test_support::ScratchDir::new("cerebellum-managed-settings");
    // Keep parent diagnostics out of the service's home, even on timeout.
    let diagnostics = cortexkit_test_support::ScratchDir::new("cerebellum-settings-phases");
    let phase_log = diagnostics.path().join("phases");
    File::create(&phase_log).expect("create fenced settings phase log");
    let exe = super::support::daemon_binary(
        "ckdev-cerebellum-settings",
        std::env::current_exe().unwrap(),
    );
    let mut command = tokio::process::Command::new(exe);
    command
        // The parent already selected this exact test. An explicitly selected
        // ignored test must not be skipped on the second invocation.
        .args(["--exact", test, "--include-ignored", "--nocapture"])
        .envs(cortexkit_test_support::fenced_subc_daemon_env(home.path()))
        .env(FIXTURE_HOME, home.path())
        .env(PHASE_LOG_ENV, &phase_log)
        // Make the daemon keep the key that signs settings views in the
        // test home instead of the operator's keychain.
        .env("SUBC_TEST_CONFIG_GATE", "1")
        .kill_on_drop(true);
    let child_output = async {
        // On a cold Mac all fenced children can miss the shared fixture at once
        // and each strip and sign the same large image. Publish it once in the
        // parent, inside the existing timeout. Children still verify the copy
        // themselves and keep their own isolated settings and data directories.
        #[cfg(target_os = "macos")]
        {
            static READY: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
            READY
                .get_or_init(|| async {
                    tokio::task::spawn_blocking(|| {
                        let _ = cortexkit_test_support::ckdev_binary(env!(
                            "CARGO_BIN_EXE_ck-cerebellum"
                        ));
                    })
                    .await
                    .expect("prepare the shared development binary");
                })
                .await;
        }
        #[cfg(windows)]
        return cerebellum_windows::spawn::output_tokio_command(&mut command).await;
        #[cfg(not(windows))]
        command.output().await
    };
    let output = tokio::time::timeout(hang_guard, child_output)
        .await
        .unwrap_or_else(|_| {
            panic!(
                "fenced settings test {test} timed out after {hang_guard:?}; last child phase: {}",
                last_phase(&phase_log)
            )
        })
        .expect("run the fenced settings test");
    let phases = std::fs::read_to_string(&phase_log).expect("read child phases");
    for diagnostic in phases
        .lines()
        .filter(|line| line.starts_with(DIAGNOSTIC_PREFIX))
    {
        eprintln!("{diagnostic}");
    }
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // A misspelled --exact filter also exits successfully, with zero tests.
    assert_eq!(
        phases.lines().next(),
        Some("entered exact child test"),
        "the fenced child did not run {test}"
    );
    None
}

/// Record a test checkpoint or a diagnostic with no request contents. When no
/// fenced child is running, do nothing.
pub fn record_phase(phase: &str) {
    let Some(path) = std::env::var_os(PHASE_LOG_ENV) else {
        return;
    };
    // Appending leaves earlier checkpoints readable if the parent kills the
    // child mid-write. Never copy daemon output or request contents here.
    let Ok(mut file) = OpenOptions::new().append(true).open(path) else {
        return;
    };
    if file.metadata().is_ok_and(|metadata| {
        // Leave one byte for the newline that marks a complete checkpoint.
        (phase.len() as u64) < PHASE_LOG_LIMIT.saturating_sub(metadata.len())
    }) {
        let _ = writeln!(file, "{phase}");
    }
}

pub(super) fn last_phase(path: &Path) -> String {
    let mut log = String::new();
    if File::open(path)
        .and_then(|file| file.take(PHASE_LOG_LIMIT).read_to_string(&mut log))
        .is_err()
    {
        return "phase log unavailable".into();
    }
    log.rsplit_once('\n')
        .and_then(|(complete, _)| complete.lines().next_back())
        .unwrap_or("child did not record entry into the exact test")
        .into()
}
