use super::*;
use rustix::process::{test_kill_process, Pid};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use tokio::task::yield_now;
use tokio::time::advance;

struct Fixture {
    home: PathBuf,
    host: PathBuf,
    chrome: PathBuf,
    manifest: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let home = PathBuf::from(format!(
            "/tmp/ck-register-{:016x}",
            u64::from_ne_bytes(nonce)
        ));
        fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let host = home.join("fixture-host");
        let chrome = home.join("Library/Application Support/Google/Chrome");
        let manifest = chrome.join(format!("NativeMessagingHosts/{NATIVE_HOST_NAME}.json"));
        Self {
            home,
            host,
            chrome,
            manifest,
        }
    }

    fn install(&self, script: &str) {
        fs::write(
            &self.host,
            format!(
                "#!/bin/sh\n[ \"$#\" -eq 1 ] && [ \"$1\" = --register ] || exit 2\nprintf '%s\\n' \"$$\" >> \"$HOME/attempts\"\n{script}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&self.host, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn install_registering_host(&self) {
        self.install(&format!(
            r#"directory="$HOME/Library/Application Support/Google/Chrome/NativeMessagingHosts"
/bin/mkdir -p "$directory"
printf registered > "$directory/{NATIVE_HOST_NAME}.json""#
        ));
    }

    fn open_chrome_folder(&self) {
        fs::create_dir_all(&self.chrome).unwrap();
    }

    fn attempts(&self) -> Vec<Pid> {
        fs::read_to_string(self.home.join("attempts"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| Pid::from_raw(line.parse().ok()?))
            .collect()
    }

    fn registration(&self) -> Registration {
        Registration::new(self.home.clone(), self.host.clone(), Instant::now)
    }

    fn start(&self, bridge: &UserBrowserBridge) -> RegistrationTask {
        RegistrationTask::start(bridge, self.home.clone(), self.host.clone(), Instant::now)
    }

    async fn assert_registered(&self) {
        wait_for(|| fs::read(&self.manifest).is_ok_and(|bytes| bytes == b"registered")).await;
        assert_eq!(self.attempts().len(), 1);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

// Let the real subprocess make progress without advancing the paused Tokio clock.
async fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + CHILD_LIMIT;
    while !condition() {
        assert!(
            std::time::Instant::now() < deadline,
            "fixture did not make progress"
        );
        yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn registers_at_start_if_chrome_has_opened() {
    let fixture = Fixture::new();
    fixture.open_chrome_folder();
    fixture.install_registering_host();
    let _task = fixture.start(&UserBrowserBridge::new());

    fixture.assert_registered().await;
}

#[tokio::test(start_paused = true)]
async fn a_disconnected_call_catches_up_without_waiting_for_a_tick() {
    let fixture = Fixture::new();
    fixture.install_registering_host();
    let bridge = UserBrowserBridge::new();
    let started = Instant::now();
    let _task = fixture.start(&bridge);
    yield_now().await;
    assert!(fixture.attempts().is_empty());

    fixture.open_chrome_folder();
    assert_eq!(
        bridge.not_connected_remedy(),
        super::super::NOT_CONNECTED_REMEDY
    );
    fixture.assert_registered().await;
    assert!(
        started.elapsed() < RETRY_DELAY,
        "registration waited for the timer"
    );
}

#[tokio::test(start_paused = true)]
async fn the_timer_catches_up_and_stops_once_the_host_writes_a_manifest() {
    let fixture = Fixture::new();
    fixture.install_registering_host();
    let started = Instant::now();
    let mut registration = fixture.registration();
    let timer = tokio::spawn(async move {
        registration.catch_up(&Notify::new(), started).await;
    });
    yield_now().await;

    fixture.open_chrome_folder();
    advance(RETRY_DELAY + Duration::from_millis(1)).await;
    fixture.assert_registered().await;
    wait_for(|| timer.is_finished()).await;
    timer.await.unwrap();
    assert!(
        started.elapsed() < RETRY_DELAY * 2,
        "the timer kept running"
    );
}

#[tokio::test(start_paused = true)]
async fn the_timer_ends_at_the_hour_without_starting_a_child() {
    let fixture = Fixture::new();
    fixture.install_registering_host();
    let started = Instant::now();
    let mut registration = fixture.registration();
    let timer = tokio::spawn(async move {
        registration.catch_up(&Notify::new(), started).await;
        registration.last_attempt
    });
    yield_now().await;
    advance(STARTUP_WINDOW - RETRY_DELAY).await;
    yield_now().await;
    assert!(!timer.is_finished());

    fixture.open_chrome_folder();
    advance(RETRY_DELAY).await;
    let last_attempt = timeout(Duration::from_millis(10), timer)
        .await
        .unwrap()
        .unwrap();
    assert!(last_attempt.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_foreign_manifest_stops_the_timer_and_is_not_replaced() {
    let fixture = Fixture::new();
    fixture.install_registering_host();
    fs::create_dir_all(fixture.manifest.parent().unwrap()).unwrap();
    let foreign = br#"{"path":"/another-installation/ck-cerebellum-native-host"}"#;
    fs::write(&fixture.manifest, foreign).unwrap();
    let mut registration = fixture.registration();
    let started = Instant::now();

    timeout(
        Duration::from_millis(10),
        registration.catch_up(&Notify::new(), started),
    )
    .await
    .expect("an existing manifest must end the timer immediately");
    assert!(registration.last_attempt.is_none());
    assert_eq!(fs::read(&fixture.manifest).unwrap(), foreign.as_slice());
}

#[tokio::test(start_paused = true)]
async fn a_missing_installed_host_does_not_spend_an_attempt() {
    let fixture = Fixture::new();
    fixture.open_chrome_folder();
    let mut registration = fixture.registration();
    assert!(!registration.check().await);
    assert!(registration.last_attempt.is_none());

    fixture.install_registering_host();
    let bridge = UserBrowserBridge::new();
    let _task = fixture.start(&bridge);
    fixture.assert_registered().await;
}

#[tokio::test(start_paused = true)]
async fn a_tick_and_disconnected_calls_share_one_child_and_reap_it_at_the_limit() {
    let fixture = Fixture::new();
    // Replace the fixture's shell with the sleeping process so the PID in the
    // log is the child the registration task must kill and reap.
    fixture.install("exec /bin/sleep 600");
    let bridge = UserBrowserBridge::new();
    let _task = fixture.start(&bridge);
    yield_now().await;

    fixture.open_chrome_folder();
    advance(RETRY_DELAY + Duration::from_millis(1)).await;
    bridge.not_connected_remedy();
    wait_for(|| !fixture.attempts().is_empty()).await;
    let pid = fixture.attempts()[0];
    assert_eq!(test_kill_process(pid), Ok(()));

    let before_call = Instant::now();
    assert_eq!(
        bridge.not_connected_remedy(),
        super::super::NOT_CONNECTED_REMEDY
    );
    assert_eq!(Instant::now(), before_call);
    assert_eq!(test_kill_process(pid), Ok(()));

    advance(CHILD_LIMIT + Duration::from_millis(1)).await;
    wait_for(|| test_kill_process(pid) == Err(rustix::io::Errno::SRCH)).await;
    bridge.not_connected_remedy();
    yield_now().await;
    assert_eq!(
        fixture.attempts(),
        [pid],
        "a second child slipped past the retry limit"
    );

    fixture.install("exit 1");
    advance(RETRY_DELAY).await;
    wait_for(|| fixture.attempts().len() >= 2).await;
    assert_eq!(fixture.attempts().len(), 2);
}
