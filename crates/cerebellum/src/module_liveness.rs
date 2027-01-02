//! Process-lifetime exclusion between module instances sharing a data home.
//!
//! The file contains no state. The operating system releases the lock when no
//! handle to the locked file remains, including after a crash.

use std::fs::File;
use std::path::{Path, PathBuf};

use crate::ModuleError;

pub(crate) const LOCK_FILE: &str = ".ck-cerebellum-module.flock";

pub(crate) fn lock_path(data_home: &Path) -> PathBuf {
    cerebellum_core::format_floor::module_directory(data_home)
        .join("browser")
        .join(LOCK_FILE)
}

struct ModuleLivenessGuard {
    _file: File,
}

/// Take the module's process-lifetime lock without waiting, and keep it until
/// the process exits.
///
/// This runs before the runtime opens a durable store, so a second instance
/// can't open the same stores.
///
/// The lock keeps this user's own module processes apart. It doesn't keep other
/// accounts out: on Windows it's used even when the file or its folder can't be
/// made private. An account that can open the file can then hold the lock, so
/// that the module doesn't start, and one that can replace the file can let two
/// modules run. No store relies on this lock for its privacy. Each one checks
/// its own folder and files, and takes its own lock where it needs one.
///
/// The lock must not end with the caller. When the daemon connection is lost,
/// the module returns first and `main` gives the runtime a bounded shutdown.
/// `main` then closes admission for new mutating Apple Events and waits for
/// the handoffs already in progress. Only this process knows about them. If
/// the lock ended first, a replacement could confirm that permission to send
/// mail was turned off while the old process was still handing a message to Mail.
pub(crate) fn hold_until_exit(data_home: &Path) -> Result<(), ModuleError> {
    std::mem::forget(acquire(data_home)?);
    Ok(())
}

fn acquire(data_home: &Path) -> Result<ModuleLivenessGuard, ModuleError> {
    let path = lock_path(data_home);
    let root = path.parent().expect("the module lock has a parent");
    // The lock file is empty. A file or folder that can't be made private must
    // not stop the start: only a running module can report it on health.
    cerebellum_core::private_fs::create_dir_all_unverified(root).map_err(|error| {
        ModuleError::Message(format!("create the module liveness directory: {error}"))
    })?;
    let file = cerebellum_core::private_fs::open_lock_unverified(&path)
        .map_err(|error| ModuleError::Message(format!("open the module liveness lock: {error}")))?;
    file.try_lock().map_err(|error| {
        ModuleError::Message(format!(
            "another Browser and Computer Use module or profile-folder fix is running: {error}"
        ))
    })?;
    Ok(ModuleLivenessGuard { _file: file })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::HANG_GUARD;
    use std::fs;
    use std::io::{self, Read, Write};
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::process::Command;
    use tokio::time::timeout;

    const LOCK_READY: &str = "LOCK_READY";
    const FIXTURE_PREFIX: &str = "cerebellum-module-liveness-";
    const HOLDER_EXE: &str = if cfg!(windows) {
        "ckdev-module-lock-holder.exe"
    } else {
        "ckdev-module-lock-holder"
    };

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let mut nonce = [0; 16];
            getrandom::getrandom(&mut nonce).unwrap();
            // Unix uses `/tmp`; on Windows `/tmp` names a folder on the
            // current drive that usually does not exist, so use the system
            // temporary folder there.
            #[cfg(windows)]
            let temporary = std::env::temp_dir();
            #[cfg(not(windows))]
            let temporary = PathBuf::from("/tmp");
            let path = temporary.join(format!(
                "{FIXTURE_PREFIX}{:032x}",
                u128::from_ne_bytes(nonce)
            ));
            cerebellum_core::private_fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn assert_contended(result: Result<ModuleLivenessGuard, ModuleError>) {
        match result {
            Err(ModuleError::Message(message)) => assert_eq!(
                message,
                format!(
                    "another Browser and Computer Use module or profile-folder fix is running: {}",
                    fs::TryLockError::WouldBlock
                ),
                "the second module must fail because the lock is held"
            ),
            Err(error) => panic!("expected lock contention, got {error}"),
            Ok(_) => panic!("a second module acquired the held startup lock"),
        }
    }

    #[test]
    #[ignore = "helper: fixture process for the module startup lock test"]
    fn module_startup_lock_holder() {
        // The parent places this copy beside the data home. Never take a path
        // from the environment or construct a cleanup owner in the child.
        let exe = std::env::current_exe().unwrap();
        if exe.file_name() != Some(HOLDER_EXE.as_ref()) {
            return;
        }
        let root = exe.parent().unwrap();
        assert!(root
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(FIXTURE_PREFIX));
        let data_home = root.join("data");
        assert!(fs::symlink_metadata(&data_home).unwrap().is_dir());
        hold_until_exit(&data_home).unwrap();
        // Serial libtest leaves its test-name prefix on an unfinished line.
        println!("\n{LOCK_READY}");
        io::stdout().flush().unwrap();
        assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0, "expected EOF");
        // The lock was never released, so it is the process exit that ends it.
        std::process::exit(0);
    }

    #[tokio::test]
    async fn startup_lock_excludes_a_second_module_until_the_holder_exits() {
        let fixture = Fixture::new();
        let data_home = fixture.0.join("data");
        cerebellum_core::private_fs::create_dir(&data_home).unwrap();
        let image = fixture.0.join(HOLDER_EXE);
        fs::copy(std::env::current_exe().unwrap(), &image).unwrap();

        let mut command = Command::new(image);
        command
            .args([
                "--exact",
                "module_liveness::tests::module_startup_lock_holder",
                "--ignored",
                "--nocapture",
            ])
            .env("RUST_TEST_THREADS", "1")
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        #[cfg(windows)]
        let mut child = cerebellum_windows::spawn::spawn_tokio_command(&mut command).unwrap();
        #[cfg(not(windows))]
        let mut child = command.spawn().unwrap();

        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let ready = timeout(HANG_GUARD, async {
            while let Some(line) = lines.next_line().await? {
                if line == LOCK_READY {
                    return Ok(true);
                }
            }
            Ok::<_, io::Error>(false)
        })
        .await;
        let contender = matches!(ready, Ok(Ok(true))).then(|| acquire(&data_home));
        // Reap the holder before asserting, so a failed assertion does not
        // leave a running child using the parent's disposable directory.
        drop(child.stdin.take());
        let status = match timeout(HANG_GUARD, child.wait()).await {
            Ok(status) => status.expect("wait for the startup lock holder"),
            Err(_) => {
                let _ = timeout(HANG_GUARD, child.kill()).await;
                panic!("startup lock holder did not exit after EOF");
            }
        };
        assert!(status.success(), "startup lock holder exited with {status}");
        assert!(matches!(ready, Ok(Ok(true))), "holder readiness: {ready:?}");
        assert_contended(contender.unwrap());
        acquire(&data_home).expect("the startup lock is available after the holder exited");
    }

    #[test]
    fn the_startup_lock_outlives_the_runtime_and_its_blocking_work() {
        let fixture = Fixture::new();
        let data_home = fixture.0.clone();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (release, paused) = std::sync::mpsc::channel::<()>();
        runtime.block_on(async move {
            hold_until_exit(&data_home).unwrap();
            tokio::task::spawn_blocking(move || {
                paused
                    .recv_timeout(crate::test_support::HANG_GUARD)
                    .unwrap();
            });
        });
        assert!(
            acquire(&fixture.0).is_err(),
            "a replacement could start while the old Mail thread was running"
        );
        release.send(()).unwrap();
        drop(runtime);
        assert!(acquire(&fixture.0).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn startup_lock_stays_held_when_a_descriptor_outlives_the_guard() {
        let fixture = Fixture::new();
        let guard = acquire(&fixture.0).unwrap();
        // A dup shares the locked file description just like a child between
        // fork and exec. Close-on-exec does not prevent this inheritance.
        let inherited = guard._file.try_clone().unwrap();
        drop(guard);
        assert_contended(acquire(&fixture.0));
        drop(inherited);
    }
}
