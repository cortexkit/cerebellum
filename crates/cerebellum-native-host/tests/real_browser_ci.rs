#![cfg(all(feature = "bridge-test-identities", any(target_os = "linux", windows)))]

use cerebellum_bridge_protocol::peer_trust::PeerTrust;
use cerebellum_bridge_protocol::test_identities::{sign_image, TEST_SIGNER};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
#[path = "real_browser_ci/linux.rs"]
mod linux;
#[path = "real_browser_ci/release_sessions.rs"]
mod release_sessions;
#[cfg(windows)]
#[path = "real_browser_ci/windows.rs"]
mod windows;

const READY_LIMIT: Duration = Duration::from_secs(15);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = if cfg!(windows) {
            std::env::temp_dir()
        } else {
            PathBuf::from("/tmp")
        };
        let path = base.join(format!("ck-browser-{}-{nonce:x}", std::process::id()));
        cerebellum_core::private_fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("could not clean scratch directory {:?}: {error}", self.0);
        }
    }
}

struct Running(Child);

impl Running {
    fn wait(&mut self, context: &str) -> ExitStatus {
        wait_for(context, || self.0.try_wait().unwrap())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for<T>(context: &str, try_read: impl FnMut() -> Option<T>) -> T {
    poll_until_ready(try_read).unwrap_or_else(|| panic!("timed out waiting for {context}"))
}

fn poll_until_ready<T>(try_read: impl FnMut() -> Option<T>) -> Option<T> {
    poll_until(Instant::now() + READY_LIMIT, try_read)
}

fn poll_until<T>(deadline: Instant, mut try_read: impl FnMut() -> Option<T>) -> Option<T> {
    loop {
        if let Some(value) = try_read() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn sign_copy(source: &Path, destination: &Path, role: &str) {
    let target = if cfg!(windows) {
        "x86_64-pc-windows-msvc"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    fs::copy(source, destination).unwrap();
    sign_image(destination, TEST_SIGNER, role.parse().unwrap(), target).unwrap();
}
