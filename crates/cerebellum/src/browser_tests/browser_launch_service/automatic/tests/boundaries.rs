use super::*;
use std::fs;
use std::os::unix::fs::DirBuilderExt;

const MISMATCH: &str = "final_image_mismatch_undisclosed";

struct Install {
    root: PathBuf,
    selected: PathBuf,
    staging: PathBuf,
    ran: PathBuf,
}

impl Install {
    fn new(replacement_is_byte_identical: bool) -> Self {
        static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = Path::new("/tmp").join(format!(
            "ckdev-barred-fixture-{}-{nonce}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, SeqCst),
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let path = root.canonicalize().unwrap();
        #[cfg(target_os = "linux")]
        let (selected, staging) = {
            let selected = path.join("fixture");
            let staging = path.join("replacement");
            fs::copy("/bin/bash", &selected).unwrap();
            fs::copy(
                if replacement_is_byte_identical {
                    "/bin/bash"
                } else {
                    "/bin/sh"
                },
                &staging,
            )
            .unwrap();
            (selected, staging)
        };
        #[cfg(target_os = "macos")]
        let (selected, staging) = {
            assert!(!replacement_is_byte_identical);
            prepare_macos_install(&path)
        };
        let ran = path.join("user-code-ran");
        Self {
            root,
            selected,
            staging,
            ran,
        }
    }

    fn swap(&self) {
        fs::rename(&self.staging, &self.selected).unwrap();
    }
}

#[cfg(target_os = "macos")]
fn prime_backup_service() {
    use crate::browser_crash_reports::{CrashReportDirectory, Tmutil};

    // On a fresh test VM, the first Time Machine query can outlast the
    // launch check and stop the test before it reaches the suspended child.
    // Prime the service on a throwaway directory, never the launch directory.
    // Each launch still needs its own real answer within five seconds.
    static BACKUP_READY: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    BACKUP_READY.get_or_init(|| {
        CrashReportDirectory::create_with(&Tmutil, Duration::from_secs(30))
            .expect("Time Machine must confirm the fixture directory is excluded")
            .remove()
            .expect("remove the backup check fixture");
    });
}

/// Arguments: `-c`, a script that this ignores, a name, and the file to write.
#[cfg(target_os = "macos")]
const STAND_IN: &str = r#"
#include <fcntl.h>
#include <string.h>
#include <unistd.h>
__attribute__((used)) static const int number = NUMBER;
static const char answer[] =
    "{\"id\":1,\"result\":{\"product\":\"Chrome/151.0.0.0\",\"protocolVersion\":\"1.3\"}}";
int main(int count, char **arguments) {
    if (count != 5) return 2;
    int ran = open(arguments[4], O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (ran < 0 || write(ran, "started", 7) != 7) return 3;
    close(ran);
    if (write(4, answer, sizeof answer) != sizeof answer) return 4;
    char byte;
    while (read(3, &byte, 1) == 1 && byte != '\n') {}
    return 0;
}
"#;

#[cfg(target_os = "macos")]
fn prepare_macos_install(path: &Path) -> (PathBuf, PathBuf) {
    use sha2::{Digest, Sha256};
    use std::process::Stdio;

    let bundle = path.join("Fixture.app/Contents");
    fs::create_dir_all(bundle.join("MacOS")).unwrap();
    fs::write(bundle.join("Info.plist"), "disposable command-line fixture").unwrap();
    let selected = bundle.join("MacOS/Google Chrome");
    let staging = path.join("replacement");
    // Two small programs of our own, which do what `spawn_barred` below asks a
    // shell for. A copy of a system shell won't do: it is an arm64e program, and
    // macOS 15 ends such a program at once unless Apple signed it.
    let source = path.join("fixture.c");
    fs::write(&source, STAND_IN).unwrap();
    for (number, fixture) in [(1, &selected), (2, &staging)] {
        let built = std::process::Command::new("/usr/bin/cc")
            .arg(format!("-DNUMBER={number}"))
            .arg("-o")
            .arg(fixture)
            .arg(&source)
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(built.success(), "the fixture didn't compile: {built}");
        // Keep the identifier the same, so that only the code hash tells them apart.
        let mut signer = std::process::Command::new("/usr/bin/codesign")
            .args([
                "--force",
                "--sign",
                "-",
                "--identifier",
                "ckdev.barred-shell",
            ])
            .arg(fixture)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match signer.try_wait() {
                Ok(Some(status)) => {
                    assert!(status.success(), "ad-hoc fixture signing failed: {status}");
                    break;
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                result => {
                    let _ = signer.kill();
                    let _ = signer.wait();
                    panic!("could not finish fixture signing: {result:?}");
                }
            }
        }
    }
    assert_ne!(
        Sha256::digest(fs::read(&selected).unwrap()),
        Sha256::digest(fs::read(&staging).unwrap())
    );
    (selected, staging)
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Clone, Copy)]
enum Cleanup {
    Normal,
    UnprovenReap,
    UnprovenSpawn,
}

#[derive(Default)]
struct Stopped {
    first_images: Mutex<Vec<bool>>,
    reaps: AtomicUsize,
    generations: Mutex<Vec<BrowserProcessGeneration>>,
}

struct Observe {
    executable: Box<dyn VerifiedLauncher>,
    install: Arc<Install>,
    effects: Arc<Effects>,
    stopped: Arc<Stopped>,
    after_first: Option<Arc<dyn Fn() + Send + Sync>>,
    cleanup: Cleanup,
}

impl VerifiedLauncher for Observe {
    fn path(&self) -> &Path {
        self.executable.path()
    }

    fn identity(&self) -> &VerifiedExecutableIdentity {
        self.executable.identity()
    }

    fn verify_install(&self, budget: ResolutionBudget) -> Result<(), ()> {
        self.executable.verify_install(budget)
    }

    fn spawn_barred(
        &self,
        request: &AttestedLaunchRequest,
        fds: ChildFds,
        budget: ResolutionBudget,
    ) -> Result<Box<dyn VerifiedChild + '_>, AttestedLaunchError> {
        let mut request = request.clone();
        request.arguments = vec!["-c".into(), concat!(
                r#"printf 'started' > "$1"; "#,
                r#"printf '%s\000' '{"id":1,"result":{"product":"Chrome/151.0.0.0","protocolVersion":"1.3"}}' >&4; "#,
                "read -r ignored <&3",
        ).into(), "fixture".into(), self.install.ran.clone().into_os_string()];
        let child = self.executable.spawn_barred(&request, fds, budget)?;
        self.effects.spawns.fetch_add(1, SeqCst);
        self.stopped
            .generations
            .lock()
            .unwrap()
            .push(child.generation());
        if matches!(self.cleanup, Cleanup::UnprovenSpawn) {
            // Reap the actual fixture for test hygiene, but withhold that
            // proof from the service as a native spawn failure would.
            child.terminate_and_reap().unwrap();
            if let Some(after_first) = &self.after_first {
                after_first();
            }
            return Err(AttestedLaunchError::TerminationOrReapFailed);
        }
        Ok(Box::new(ObserveChild {
            child,
            parent: self,
        }))
    }
}

struct ObserveChild<'a> {
    child: Box<dyn VerifiedChild + 'a>,
    parent: &'a Observe,
}

impl VerifiedChild for ObserveChild<'_> {
    fn generation(&self) -> BrowserProcessGeneration {
        self.child.generation()
    }

    fn verify_first_image(&self, budget: ResolutionBudget) -> Result<ExecutableIdentityChain, ()> {
        let verified = self.child.verify_first_image(budget);
        self.parent
            .stopped
            .first_images
            .lock()
            .unwrap()
            .push(verified.is_ok());
        if let Some(after_first) = &self.parent.after_first {
            after_first();
        }
        verified
    }

    fn terminate_and_reap(self: Box<Self>) -> Result<(), PlatformLaunchError> {
        self.child.terminate_and_reap()?;
        self.parent.stopped.reaps.fetch_add(1, SeqCst);
        match self.parent.cleanup {
            Cleanup::UnprovenReap => Err(PlatformLaunchError::ProcessControl),
            _ => Ok(()),
        }
    }

    fn release(self: Box<Self>) -> Result<PlatformReleasedChild, PlatformLaunchError> {
        self.parent.effects.releases.fetch_add(1, SeqCst);
        self.child.release()
    }
}

struct ServiceFixture {
    install: Arc<Install>,
    effects: Arc<Effects>,
    stopped: Arc<Stopped>,
}

impl ServiceFixture {
    fn new(replacement_is_byte_identical: bool) -> Self {
        #[cfg(target_os = "macos")]
        prime_backup_service();
        Self {
            install: Arc::new(Install::new(replacement_is_byte_identical)),
            effects: Arc::new(Effects::default()),
            stopped: Arc::new(Stopped::default()),
        }
    }

    fn hooks(&self, cleanup: Cleanup, after_first: Option<Arc<dyn Fn() + Send + Sync>>) -> Hooks {
        self.hooks_for(cleanup, after_first, native::fixture)
    }

    fn hooks_for(
        &self,
        cleanup: Cleanup,
        after_first: Option<Arc<dyn Fn() + Send + Sync>>,
        fixture: impl Fn(&Path, ResolutionBudget) -> Box<dyn VerifiedLauncher> + Send + Sync + 'static,
    ) -> Hooks {
        let install = self.install.clone();
        let effects = self.effects.clone();
        let stopped = self.stopped.clone();
        hooks_with_budget(&self.effects, move |budget| {
            Ok(Box::new(Observe {
                executable: fixture(&install.selected, budget),
                install: install.clone(),
                effects: effects.clone(),
                stopped: stopped.clone(),
                after_first: after_first.clone(),
                cleanup,
            }))
        })
    }

    fn assert_barred_and_gone(&self) {
        assert_eq!(self.effects.spawns.load(SeqCst), 1);
        assert_eq!(self.effects.releases.load(SeqCst), 0);
        assert!(
            !self.install.ran.exists(),
            "even the first instruction stream must stay barred"
        );
        let spawned = self.stopped.generations.lock().unwrap();
        assert_eq!(spawned.len(), 1);
        let generation = &spawned[0];
        #[cfg(target_os = "linux")]
        assert!(matches!(
            cerebellum_linux::process_generation(generation.pid),
            cerebellum_linux::ProcessGenerationReading::NoSuchProcess
        ));
        #[cfg(target_os = "macos")]
        assert_ne!(
            cerebellum_macos::process_start_time_micros(generation.pid),
            Some(generation.start_time_micros)
        );
    }
}

async fn update_during_launch(after_first_image: bool, byte_identical: bool) {
    let fixture = ServiceFixture::new(byte_identical);
    let swap: Arc<dyn Fn() + Send + Sync> = {
        let install = fixture.install.clone();
        let pending = std::sync::atomic::AtomicBool::new(true);
        Arc::new(move || {
            if pending.swap(false, SeqCst) {
                install.swap();
            }
        })
    };
    let mut hooks = fixture.hooks(Cleanup::Normal, after_first_image.then(|| swap.clone()));
    if !after_first_image {
        hooks.before_creation = Some(swap);
    }
    let storage = hooks.journal.clone().unwrap();
    let plane = plane(hooks);

    assert_eq!(
        launch(&plane).await,
        json!({"outcome": "identity_unverifiable", "reason_code": MISMATCH,
            "stage": if after_first_image { "verify_install" } else { "verify_image" }})
    );
    assert_eq!(
        *fixture.stopped.first_images.lock().unwrap(),
        [after_first_image]
    );
    assert_eq!(fixture.stopped.reaps.load(SeqCst), 1);
    assert_eq!(
        fixture.effects.resolves.load(SeqCst),
        1,
        "never adopt the replacement during the attempt"
    );
    fixture.assert_barred_and_gone();
    assert_rolled_back(&fixture.effects);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());

    let reply = launch(&plane).await;
    assert_eq!(
        reply["outcome"], "launched",
        "a separate attempt may verify B: {reply}"
    );
    assert_eq!(fixture.effects.resolves.load(SeqCst), 2);
    assert_eq!(fixture.effects.releases.load(SeqCst), 1);
    assert!(fixture.install.ran.exists());
    let _ = handle_browser_control(
        BROWSER_CLOSE,
        &json!({"browser_session_id": reply["browser_session_id"]}),
        &accepted(),
        &plane,
    )
    .await;
}

#[tokio::test]
async fn swap_before_spawn_is_refused_at_the_first_image_then_retry_accepts_b() {
    let _serial = TESTS.lock().await;
    update_during_launch(false, false).await;
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn byte_identical_replacement_is_refused_at_the_first_image() {
    let _serial = TESTS.lock().await;
    update_during_launch(false, true).await;
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn swap_after_first_image_is_refused_by_continuity_then_retry_accepts_b() {
    let _serial = TESTS.lock().await;
    update_during_launch(true, false).await;
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn package_record_change_refuses_even_while_the_verified_image_is_unchanged() {
    let _serial = TESTS.lock().await;
    let fixture = ServiceFixture::new(false);
    let changed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let modify = changed.clone();
    let hooks = fixture.hooks_for(
        Cleanup::Normal,
        Some(Arc::new(move || modify.store(true, SeqCst))),
        move |path, _| {
            let changed = changed.clone();
            native::fixture_with_package_subject(path, move || {
                if changed.load(SeqCst) {
                    "dpkg:new-owner"
                } else {
                    "dpkg:original-owner"
                }
                .into()
            })
        },
    );
    let plane = plane(hooks);
    assert_eq!(
        launch(&plane).await,
        json!({"outcome": "identity_unverifiable", "reason_code": MISMATCH, "stage": "verify_install"})
    );
    assert_eq!(*fixture.stopped.first_images.lock().unwrap(), [true]);
    fixture.assert_barred_and_gone();
    assert_rolled_back(&fixture.effects);
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

async fn cancel_when_native_verifier_returns(cleanup: Cleanup) {
    let fixture = ServiceFixture::new(false);
    let cancelled = crate::CancelHandle::pending();
    let cancel = cancelled.clone();
    let cancellations = Arc::new(AtomicUsize::new(0));
    let observed = cancellations.clone();
    let hooks = fixture.hooks(
        cleanup,
        Some(Arc::new(move || {
            observed.fetch_add(1, SeqCst);
            cancel.cancel();
        })),
    );
    let storage = hooks.journal.clone().unwrap();
    let plane = plane(hooks);
    let guard = invocation_guard(cancelled.clone());
    let started = Instant::now();
    let reply = crate::grant_enforcement::scope(cancelled, async {
        crate::grant_enforcement::track_invocation(&guard);
        launch(&plane).await
    })
    .await;
    // A refusal before the cancellation hook can also leave no child running.
    // Include the launch reply so a failed prerequisite is distinguishable.
    assert_eq!(
        cancellations.load(SeqCst),
        1,
        "expected one cancellation: reply={reply}, elapsed={:?}, resolutions={}, acquisitions={}, spawns={}",
        started.elapsed(),
        fixture.effects.resolves.load(SeqCst),
        fixture.effects.acquisitions.lock().unwrap().len(),
        fixture.effects.spawns.load(SeqCst),
    );
    fixture.assert_barred_and_gone();

    if matches!(cleanup, Cleanup::UnprovenSpawn) {
        assert!(fixture.stopped.first_images.lock().unwrap().is_empty());
    } else {
        assert_eq!(*fixture.stopped.first_images.lock().unwrap(), [true]);
        assert_eq!(fixture.stopped.reaps.load(SeqCst), 1);
    }
    if matches!(cleanup, Cleanup::Normal) {
        assert_eq!(
            reply,
            json!({"outcome": "launch_cancelled", "stage": "verify_image"})
        );
        assert_rolled_back(&fixture.effects);
        assert!(reopened(&storage)
            .active_launch_record(1)
            .unwrap()
            .is_none());
    } else {
        assert_eq!(
            reply,
            json!({"outcome": "cleanup_failure", "stage": "reap"})
        );
        let acquired = fixture.effects.acquisitions.lock().unwrap();
        assert_eq!(acquired.len(), 1);
        assert!(
            acquired[0].profile.exists(),
            "unproven reap cannot delete a profile"
        );
        assert!(crate::profile_custody::lease_refusal(&acquired[0].holder).is_some());
        assert!(reopened(&storage)
            .active_launch_record(1)
            .unwrap()
            .is_some());
    }
}

#[tokio::test]
async fn cancellation_when_the_first_image_verifier_returns_reaps_without_release() {
    let _serial = TESTS.lock().await;
    cancel_when_native_verifier_returns(Cleanup::Normal).await;
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn unproven_reap_retains_custody_even_when_cancellation_is_pending() {
    let _serial = TESTS.lock().await;
    cancel_when_native_verifier_returns(Cleanup::UnprovenReap).await;
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn unproven_spawn_cleanup_retains_custody_even_when_cancellation_is_pending() {
    let _serial = TESTS.lock().await;
    cancel_when_native_verifier_returns(Cleanup::UnprovenSpawn).await;
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn expiry_when_the_first_image_verifier_returns_reaps_without_release() {
    let _serial = TESTS.lock().await;
    let fixture = ServiceFixture::new(false);
    let now = Arc::new(AtomicU64::new(0));
    let expires = now.clone();
    let mut hooks = fixture.hooks(
        Cleanup::Normal,
        Some(Arc::new(move || {
            expires.store(SHORT_LAUNCH_BUDGET_MS, SeqCst)
        })),
    );
    let start = Instant::now();
    hooks.now = Some(Arc::new(move || {
        start + Duration::from_millis(now.load(SeqCst))
    }));
    let storage = hooks.journal.clone().unwrap();
    let plane = plane_with_timing(hooks, short_launch_timing());
    assert_launch_budget_expired(launch(&plane).await, Some("verify_image"));
    assert_eq!(*fixture.stopped.first_images.lock().unwrap(), [true]);
    assert_eq!(fixture.stopped.reaps.load(SeqCst), 1);
    fixture.assert_barred_and_gone();
    assert_rolled_back(&fixture.effects);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}
