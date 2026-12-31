use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use cerebellum_bridge_protocol::NATIVE_HOST_NAME;
use cerebellum_core::launch_nonce::without_launch_nonce;
use tokio::sync::Notify;
use tokio::time::{sleep_until, timeout, Instant};

use super::UserBrowserBridge;

const RETRY_DELAY: Duration = Duration::from_secs(30);
const STARTUP_WINDOW: Duration = Duration::from_secs(60 * 60);
const CHILD_LIMIT: Duration = Duration::from_secs(10);

pub(super) struct RegistrationTask(tokio::task::JoinHandle<()>);

impl RegistrationTask {
    pub(super) fn start(
        bridge: &UserBrowserBridge,
        home: PathBuf,
        host: PathBuf,
        now: fn() -> Instant,
    ) -> Self {
        let request = Arc::new(Notify::new());
        *bridge.0.registration_request.lock().unwrap() = Arc::downgrade(&request);
        let started = now();
        Self(tokio::spawn(
            Registration::new(home, host, now).run(request, started),
        ))
    }
}

impl Drop for RegistrationTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Registration {
    home: PathBuf,
    host: PathBuf,
    chrome: PathBuf,
    manifest: PathBuf,
    now: fn() -> Instant,
    last_attempt: Option<Instant>,
}

impl Registration {
    fn new(home: PathBuf, host: PathBuf, now: fn() -> Instant) -> Self {
        let chrome = home.join("Library/Application Support/Google/Chrome");
        let manifest = chrome.join(format!("NativeMessagingHosts/{NATIVE_HOST_NAME}.json"));
        Self {
            home,
            host,
            chrome,
            manifest,
            now,
            last_attempt: None,
        }
    }

    async fn run(mut self, request: Arc<Notify>, started: Instant) {
        self.catch_up(&request, started).await;
        loop {
            request.notified().await;
            self.check().await;
        }
    }

    async fn catch_up(&mut self, request: &Notify, started: Instant) {
        // Chrome may first create its protected folder after the bridge starts,
        // even if nobody calls the browser tools. Poll for this first-launch case
        // only, stopping permanently once a manifest is present or an hour has passed.
        let deadline = started + STARTUP_WINDOW;
        let mut next = started + RETRY_DELAY;
        while !self.check().await && (self.now)() < deadline {
            tokio::select! {
                _ = request.notified() => {},
                _ = sleep_until(next.min(deadline)) => {
                    let now = (self.now)();
                    if now >= deadline {
                        break;
                    }
                    next += RETRY_DELAY;
                    if next <= now {
                        next = now + RETRY_DELAY;
                    }
                }
            }
        }
    }

    // Returns whether any manifest is already present, without reading its contents.
    async fn check(&mut self) -> bool {
        if !self.chrome.is_dir() {
            return false;
        }
        match fs::symlink_metadata(&self.manifest) {
            Ok(_) => return true,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return false,
        }
        let now = (self.now)();
        if self
            .last_attempt
            .is_some_and(|last| now - last < RETRY_DELAY)
            || !self.host.is_file()
        {
            return false;
        }
        self.last_attempt = Some(now);
        self.register().await;
        fs::symlink_metadata(&self.manifest).is_ok()
    }

    async fn register(&self) {
        let mut command = Command::new(&self.host);
        without_launch_nonce(&mut command)
            .arg("--register")
            .env_clear()
            .env("HOME", &self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()
        else {
            return;
        };
        if !matches!(timeout(CHILD_LIMIT, child.wait()).await, Ok(Ok(_))) {
            // Tokio's kill waits for the child too, so no attempt overlaps it.
            let _ = child.kill().await;
        }
    }
}

#[cfg(test)]
mod tests;
