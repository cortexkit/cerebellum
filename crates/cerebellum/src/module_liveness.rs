//! Process-lifetime exclusion between the running module and offline profile fixes.
//!
//! The file contains no state. An operating-system lock proves that a process is
//! alive and disappears on every exit path, including a crash.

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
/// This runs before the runtime opens a durable store. A doctor fix takes the
/// same lock for its whole apply, so startup and a fix can never overlap.
///
/// The lock must not end with the caller. When the daemon connection is lost,
/// the module returns first and the runtime is dropped afterwards, which waits
/// for blocking work already running. An Apple Event being handed to Mail is
/// such work, and only this process knows about it. If the lock ended first, a
/// replacement could start with no record of that event and confirm a
/// withdrawal while it was still going out.
pub(crate) fn hold_until_exit(data_home: &Path) -> Result<(), ModuleError> {
    std::mem::forget(acquire(data_home)?);
    Ok(())
}

fn acquire(data_home: &Path) -> Result<ModuleLivenessGuard, ModuleError> {
    let path = lock_path(data_home);
    let root = path.parent().expect("the module lock has a parent");
    cerebellum_core::private_fs::create_dir_all(root).map_err(|error| {
        ModuleError::Message(format!("create the module liveness directory: {error}"))
    })?;
    let file = cerebellum_core::private_fs::open_lock(&path)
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
    #[cfg(unix)]
    use std::io::{BufRead, Write};
    #[cfg(unix)]
    use std::process::{Command, Stdio};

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
                "cerebellum-module-liveness-{:032x}",
                u128::from_ne_bytes(nonce)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    use std::fs;

    #[test]
    fn startup_refuses_while_the_profile_fix_lock_is_held() {
        let fixture = Fixture::new();
        let path = lock_path(&fixture.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = cerebellum_core::private_fs::open_lock(&path).unwrap();
        file.try_lock().unwrap();
        assert!(acquire(&fixture.0).is_err());
        drop(file);
        acquire(&fixture.0).unwrap();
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
    fn process_exit_releases_the_startup_lock() {
        const CHILD: &str = "CEREBELLUM_MODULE_LIVENESS_CHILD";
        let fixture = if std::env::var_os(CHILD).is_some() {
            Fixture(PathBuf::from(
                std::env::var_os("CEREBELLUM_TEST_DATA_HOME").expect("child data home"),
            ))
        } else {
            Fixture::new()
        };
        if std::env::var_os(CHILD).is_some() {
            hold_until_exit(&fixture.0).unwrap();
            println!("LOCK_READY");
            std::io::stdout().flush().unwrap();
            let mut byte = [0];
            std::io::Read::read_exact(&mut std::io::stdin(), &mut byte).unwrap();
            std::mem::forget(fixture);
            return;
        }

        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "module_liveness::tests::process_exit_releases_the_startup_lock",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("CEREBELLUM_TEST_DATA_HOME", &fixture.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // The child gets the path through its own inherited environment rather
        // than sharing a descriptor, so its exit exercises the kernel release.
        let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            assert!(
                stdout.read_line(&mut line).unwrap() > 0,
                "child exited before locking"
            );
            if line.contains("LOCK_READY") {
                break;
            }
        }
        assert!(acquire(&fixture.0).is_err());
        child.stdin.take().unwrap().write_all(b"x").unwrap();
        assert!(child.wait().unwrap().success());
        acquire(&fixture.0).unwrap();
    }
}
