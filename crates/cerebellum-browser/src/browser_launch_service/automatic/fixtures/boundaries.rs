use super::*;
use std::fs;
use std::os::unix::fs::DirBuilderExt;

pub struct Install {
    root: PathBuf,
    selected: PathBuf,
    staging: PathBuf,
    pub ran: PathBuf,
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
pub enum Cleanup {
    Normal,
    UnprovenReap,
    UnprovenSpawn,
}

#[derive(Default)]
pub struct Stopped {
    pub first_images: Mutex<Vec<bool>>,
    pub reaps: AtomicUsize,
    generations: Mutex<Vec<BrowserProcessGeneration>>,
}

struct Observe {
    executable: Box<dyn VerifiedLauncher>,
    pub install: Arc<Install>,
    pub effects: Arc<Effects>,
    pub stopped: Arc<Stopped>,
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

pub struct ServiceFixture {
    pub install: Arc<Install>,
    pub effects: Arc<Effects>,
    pub stopped: Arc<Stopped>,
}

impl ServiceFixture {
    pub fn new(replacement_is_byte_identical: bool) -> Self {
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

    pub fn assert_barred_and_gone(&self) {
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

    pub fn with_install_swap(&self, after_first_image: bool) -> Hooks {
        let swap: Arc<dyn Fn() + Send + Sync> = {
            let install = self.install.clone();
            let pending = std::sync::atomic::AtomicBool::new(true);
            Arc::new(move || {
                if pending.swap(false, SeqCst) {
                    install.swap();
                }
            })
        };
        let mut hooks = self.hooks(Cleanup::Normal, after_first_image.then(|| swap.clone()));
        if !after_first_image {
            hooks.before_creation = Some(swap);
        }
        hooks
    }

    #[cfg(target_os = "linux")]
    pub fn with_package_record_change(&self) -> Hooks {
        let changed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let modify = changed.clone();
        self.hooks_for(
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
        )
    }

    pub fn with_cancellation(
        &self,
        cleanup: Cleanup,
        cancelled: &cerebellum_permissions::cancel_handle::CancelHandle,
    ) -> (Hooks, Arc<AtomicUsize>) {
        let cancel = cancelled.clone();
        let cancellations = Arc::new(AtomicUsize::new(0));
        let observed = cancellations.clone();
        let hooks = self.hooks(
            cleanup,
            Some(Arc::new(move || {
                observed.fetch_add(1, SeqCst);
                cancel.cancel();
            })),
        );
        (hooks, cancellations)
    }

    pub fn with_expiry(&self) -> Hooks {
        let now = Arc::new(AtomicU64::new(0));
        let expires = now.clone();
        let mut hooks = self.hooks(
            Cleanup::Normal,
            Some(Arc::new(move || {
                expires.store(SHORT_LAUNCH_BUDGET_MS, SeqCst)
            })),
        );
        let start = Instant::now();
        hooks.now = Some(Arc::new(move || {
            start + Duration::from_millis(now.load(SeqCst))
        }));
        hooks
    }
}
