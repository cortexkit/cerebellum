use super::*;
use crate::browser_launch::{ExecutableIdentityClaim, ExecutableIdentityRecord};
use cerebellum_core::journal::InMemoryJournalStorage;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod boundaries;
pub use boundaries::{Cleanup, ServiceFixture};

const SHORT_LAUNCH_BUDGET_MS: u64 = 10_000;

pub type EnvironmentAndArguments = (Vec<(OsString, OsString)>, Vec<OsString>);

#[derive(Default)]
pub struct Effects {
    pub resolves: AtomicUsize,
    pub spawns: AtomicUsize,
    pub releases: AtomicUsize,
    pub acquisitions: Mutex<Vec<Acquisition>>,
    pub requests: Mutex<Vec<EnvironmentAndArguments>>,
}

pub struct Acquisition {
    pub fresh: bool,
    pub root: PathBuf,
    pub profile: PathBuf,
    pub holder: String,
}

impl Effects {
    pub fn assert_no_custody_or_child(&self) {
        assert!(self.acquisitions.lock().unwrap().is_empty());
        assert_eq!(self.spawns.load(SeqCst), 0);
        assert_eq!(self.releases.load(SeqCst), 0);
    }
}

pub struct FixtureExecutable {
    effects: Arc<Effects>,
    identity: VerifiedExecutableIdentity,
    pub expire_on_release: Option<Arc<AtomicU64>>,
    pub dropped: Option<tokio::sync::oneshot::Sender<()>>,
    pub fixture_with_navigation: bool,
    /// What the shell runs instead of answering the DevTools handshake.
    pub script: Option<&'static str>,
}

impl FixtureExecutable {
    pub fn new(effects: Arc<Effects>) -> Self {
        #[cfg(target_os = "linux")]
        let identity = VerifiedExecutableIdentity::ImageDigest {
            sha256: "12".repeat(32),
        };
        #[cfg(target_os = "macos")]
        let identity = VerifiedExecutableIdentity::CodeSignedFile {
            signing_identifier: "test.barred.fixture".into(),
            slice_code_hashes: ["12".repeat(20)].into(),
        };
        Self {
            effects,
            identity,
            expire_on_release: None,
            dropped: None,
            fixture_with_navigation: false,
            script: None,
        }
    }
}

impl Drop for FixtureExecutable {
    fn drop(&mut self) {
        if let Some(dropped) = self.dropped.take() {
            let _ = dropped.send(());
        }
    }
}

#[cfg(target_os = "linux")]
type FixtureChild = cerebellum_linux::BarredChild;
#[cfg(target_os = "macos")]
type FixtureChild = cerebellum_macos::BarredChild;

impl VerifiedLauncher for FixtureExecutable {
    fn path(&self) -> &Path {
        Path::new(if self.fixture_with_navigation {
            crate::test_browser::CDP_FIXTURE_PATH
        } else {
            "/bin/sh"
        })
    }

    fn identity(&self) -> &VerifiedExecutableIdentity {
        &self.identity
    }

    fn verify_install(&self, _: ResolutionBudget) -> Result<(), ()> {
        Ok(())
    }

    fn spawn_barred(
        &self,
        request: &AttestedLaunchRequest,
        fds: ChildFds,
        _: ResolutionBudget,
    ) -> Result<Box<dyn VerifiedChild + '_>, AttestedLaunchError> {
        assert_eq!(request.executable, self.path());
        assert_eq!(&request.verified_executable_identity, self.identity());
        assert_eq!(
            request.pre_spawn_identity_verification,
            crate::browser_launch::PreSpawnIdentityVerification::Established
        );
        self.effects.spawns.fetch_add(1, SeqCst);
        self.effects
            .requests
            .lock()
            .unwrap()
            .push((request.environment.clone(), request.arguments.clone()));
        let args = [
            OsString::from("-c"),
            OsString::from(self.script.unwrap_or(concat!(
                r#"printf '%s\000' '{"id":1,"result":{"product":"Chrome/151.0.0.0","protocolVersion":"1.3"}}' >&4; "#,
                "read -r ignored <&3",
            ))),
        ];
        // A shell with only builtins answers the DevTools handshake. Keep the
        // platform's suspended spawn, generation, release and reap unchanged.
        let child = if self.fixture_with_navigation {
            crate::test_browser::spawn_cdp_fixture(fds.command, fds.response)
        } else {
            #[cfg(target_os = "linux")]
            let child = cerebellum_linux::spawn_barred(
                Path::new("/bin/sh"),
                &args,
                &[],
                fds.command,
                fds.response,
            );
            #[cfg(target_os = "macos")]
            let child = crate::test_browser::spawn_for_test(
                Path::new("/bin/sh"),
                &args,
                &[],
                fds.command,
                fds.response,
            );
            child
        };
        let child =
            child.unwrap_or_else(|error| panic!("start suspended shell fixture: {error:?}"));
        Ok(Box::new(FixtureBarred {
            child,
            fixture: self,
        }))
    }
}

struct FixtureBarred<'a> {
    child: FixtureChild,
    fixture: &'a FixtureExecutable,
}

impl VerifiedChild for FixtureBarred<'_> {
    fn generation(&self) -> BrowserProcessGeneration {
        self.child.generation().into()
    }

    fn verify_first_image(&self, _: ResolutionBudget) -> Result<ExecutableIdentityChain, ()> {
        let claim = match self.fixture.identity() {
            VerifiedExecutableIdentity::ImageDigest { sha256 } => {
                ExecutableIdentityClaim::ImageDigest {
                    sha256: sha256.clone(),
                }
            }
            VerifiedExecutableIdentity::CodeSignedFile {
                signing_identifier,
                slice_code_hashes,
            } => ExecutableIdentityClaim::CodeSigned {
                signing_identifier: signing_identifier.clone(),
                unique_code_hash: slice_code_hashes.first().unwrap().clone(),
            },
        };
        Ok(ExecutableIdentityChain::NoWalkPerformed {
            attestation: ExecutableIdentityRecord {
                claim,
                path: Some(self.fixture.path().into()),
            },
        })
    }

    fn terminate_and_reap(self: Box<Self>) -> Result<(), PlatformLaunchError> {
        self.child
            .terminate_and_reap()
            .map_err(|_| PlatformLaunchError::ProcessControl)
    }

    fn release(self: Box<Self>) -> Result<PlatformReleasedChild, PlatformLaunchError> {
        let process = self
            .child
            .release()
            .map_err(|_| PlatformLaunchError::ProcessControl)?;
        self.fixture.effects.releases.fetch_add(1, SeqCst);
        if let Some(time) = &self.fixture.expire_on_release {
            time.store(SHORT_LAUNCH_BUDGET_MS, SeqCst);
        }
        Ok(process)
    }
}

pub fn fake_hooks(
    effects: &Arc<Effects>,
    resolver: impl Fn() -> Result<FixtureExecutable, ResolutionFailure> + Send + Sync + 'static,
) -> Hooks {
    let hooks = hooks_with_budget(effects, move |_| {
        resolver().map(|fixture| Box::new(fixture) as Box<dyn VerifiedLauncher>)
    });
    // The fake executable does not need a Time Machine reading. Tests of real
    // executable boundaries use hooks_with_budget directly, keeping that check.
    #[cfg(target_os = "macos")]
    let hooks = Hooks {
        backup_query: Some(Arc::new(ScriptedQuery::excluded())),
        ..hooks
    };
    hooks
}

pub(super) fn hooks_with_budget(
    effects: &Arc<Effects>,
    resolver: impl Fn(ResolutionBudget) -> Result<Box<dyn VerifiedLauncher>, ResolutionFailure>
        + Send
        + Sync
        + 'static,
) -> Hooks {
    let resolve_effects = effects.clone();
    let acquired_effects = effects.clone();
    Hooks {
        resolve: Some(Arc::new(move |product, budget| {
            assert_eq!(product, BrowserProduct::ChromeStable);
            resolve_effects.resolves.fetch_add(1, SeqCst);
            resolver(budget)
        })),
        acquired: Some(Arc::new(move |fresh, root, profile, holder| {
            assert!(crate::profile_custody::lease_refusal(holder).is_some());
            acquired_effects
                .acquisitions
                .lock()
                .unwrap()
                .push(Acquisition {
                    fresh,
                    root: root.into(),
                    profile: profile.into(),
                    holder: holder.into(),
                });
        })),
        journal: Some(InMemoryJournalStorage::new()),
        // These tests start no real browser, so they need no real screen.
        #[cfg(target_os = "linux")]
        screen: Some(Some(super::super::BrowserScreen::for_test())),
        ..Hooks::default()
    }
}

pub fn clock(hooks: &mut Hooks) -> Arc<AtomicU64> {
    let start = Instant::now();
    let time = Arc::new(AtomicU64::new(0));
    let reading = time.clone();
    hooks.now = Some(Arc::new(move || {
        start + Duration::from_millis(reading.load(SeqCst))
    }));
    time
}

pub fn journal(hooks: &Hooks) -> InMemoryJournalStorage {
    hooks.journal.clone().unwrap()
}

pub fn lease_is_held(holder: &str) -> bool {
    crate::profile_custody::lease_refusal(holder).is_some()
}

pub fn use_fixture_version(executable: &mut FixtureExecutable, version: &str) {
    match &mut executable.identity {
        VerifiedExecutableIdentity::ImageDigest { sha256 } => *sha256 = version.repeat(32),
        VerifiedExecutableIdentity::CodeSignedFile {
            slice_code_hashes, ..
        } => {
            *slice_code_hashes = [version.repeat(20)].into();
        }
    }
}

struct RecordedCustody(Option<String>);

impl crate::browser_launch::OrphanProfileCustody for RecordedCustody {
    fn release(
        &mut self,
        intent: &crate::browser_launch::AuthorizedLaunchIntent,
    ) -> Result<(), crate::browser_launch::OrphanProfileCustodyFailure> {
        assert_eq!(self.0.take().as_deref(), Some(intent.holder_id.as_str()));
        Ok(())
    }

    fn retain(
        &mut self,
        _: &crate::browser_launch::AuthorizedLaunchIntent,
    ) -> Result<(), crate::browser_launch::OrphanProfileCustodyFailure> {
        panic!("the shell's exact generation should be reaped by restart recovery");
    }
}

pub struct ShellRecovery {
    pub outcomes: usize,
    pub journal_action: bool,
    pub released: bool,
}

pub fn recover_released_shell(
    after_restart: &mut ProductionLaunchJournal,
    holder: String,
) -> ShellRecovery {
    let mut process = super::super::ProductionOrphanProcessControl {
        reap_deadline: Duration::from_secs(2),
    };
    let mut custody = RecordedCustody(Some(holder));
    let outcomes =
        super::super::recover_browser_launches(after_restart, &mut process, &mut custody).unwrap();
    ShellRecovery {
        outcomes: outcomes.len(),
        journal_action: outcomes
            .first()
            .is_some_and(|outcome| outcome.journal_action.is_some()),
        released: custody.0.is_none(),
    }
}

pub fn reopened(storage: &InMemoryJournalStorage) -> ProductionLaunchJournal {
    use cerebellum_core::journal::JournalStorage;
    let copy = InMemoryJournalStorage::from_snapshot(storage.load().unwrap());
    ProductionLaunchJournal::open(
        super::super::launch_journal_config(),
        cerebellum_core::journal::PlaneJournalStorage::InMemory(copy),
    )
    .unwrap()
}

pub fn expire_before_creation(hooks: &mut Hooks, time: Arc<AtomicU64>) {
    let gate_storage = journal(hooks);
    hooks.before_creation = Some(Arc::new(move || {
        let intent = reopened(&gate_storage)
            .active_launch_record(1)
            .unwrap()
            .unwrap();
        assert!(
            !intent.dispatched,
            "the final check happens after durable intent but before spawning"
        );
        time.store(SHORT_LAUNCH_BUDGET_MS, SeqCst);
    }));
}

pub fn cancel_before_creation(
    hooks: &mut Hooks,
    cancelled: &cerebellum_permissions::cancel_handle::CancelHandle,
) -> Arc<AtomicUsize> {
    let set = cancelled.clone();
    let gate_calls = Arc::new(AtomicUsize::new(0));
    let called = gate_calls.clone();
    hooks.before_creation = Some(Arc::new(move || {
        called.fetch_add(1, SeqCst);
        set.cancel();
    }));
    gate_calls
}

pub fn read_clock(hooks: &mut Hooks, clock: impl Fn() -> Instant + Send + Sync + 'static) {
    hooks.now = Some(Arc::new(clock));
}

#[cfg(target_os = "macos")]
pub fn backup_query(hooks: &Hooks) -> Arc<ScriptedQuery> {
    hooks.backup_query.clone().unwrap()
}

#[cfg(target_os = "macos")]
pub fn use_backup_query(hooks: &mut Hooks, query: Arc<ScriptedQuery>) {
    hooks.backup_query = Some(query);
}

#[cfg(target_os = "macos")]
pub fn expire_before_backup_query(hooks: &mut Hooks) {
    let time = clock(hooks);
    hooks.before_backup_query = Some(Arc::new(move || time.store(SHORT_LAUNCH_BUDGET_MS, SeqCst)));
}

#[cfg(target_os = "linux")]
pub fn no_screen(hooks: &mut Hooks) {
    hooks.screen = Some(None);
}
