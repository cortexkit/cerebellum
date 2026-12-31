use super::*;
use crate::browser_choice::{BrowserChoice, BrowserTiming, ConstructionHooks, PlaneInputs};
use crate::browser_launch::{ExecutableIdentityClaim, ExecutableIdentityRecord};
use crate::browser_session::{BROWSER_CLOSE, BROWSER_LAUNCH};
use crate::tool_dispatch::handle_browser_control;
use crate::{HealthState, JournalPersistence, Planes};
use cerebellum_core::identity::{AcceptedBindFacts, ProfileDisposition, SessionKind};
use cerebellum_core::journal::{InMemoryJournalStorage, JournalStorage};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

mod boundaries;
mod capture_and_navigate;
mod startup;

// Resolution permits are process-wide. These tests deliberately leave one
// reader blocked, so do not compete for its second permit with each other.
use crate::browser_choice::resolution::TEST_LOCK as TESTS;

const UNVERIFIED: &str = "executable_probe_failed";
const SHORT_LAUNCH_BUDGET_MS: u64 = 10_000;

type EnvironmentAndArguments = (Vec<(OsString, OsString)>, Vec<OsString>);

#[derive(Default)]
struct Effects {
    resolves: AtomicUsize,
    spawns: AtomicUsize,
    releases: AtomicUsize,
    acquisitions: Mutex<Vec<Acquisition>>,
    requests: Mutex<Vec<EnvironmentAndArguments>>,
}

struct Acquisition {
    fresh: bool,
    root: PathBuf,
    profile: PathBuf,
    holder: String,
}

impl Effects {
    fn assert_no_custody_or_child(&self) {
        assert!(self.acquisitions.lock().unwrap().is_empty());
        assert_eq!(self.spawns.load(SeqCst), 0);
        assert_eq!(self.releases.load(SeqCst), 0);
    }
}

struct FixtureExecutable {
    effects: Arc<Effects>,
    identity: VerifiedExecutableIdentity,
    expire_on_release: Option<Arc<AtomicU64>>,
    dropped: Option<tokio::sync::oneshot::Sender<()>>,
    fixture_with_navigation: bool,
    /// What the shell runs instead of answering the DevTools handshake.
    script: Option<&'static str>,
}

impl FixtureExecutable {
    fn new(effects: Arc<Effects>) -> Self {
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

fn plane(hooks: Hooks) -> Planes {
    plane_with_timing(hooks, BrowserTiming::default())
}

fn short_launch_timing() -> BrowserTiming {
    let mut config = BrowserTiming::default().into_pathless_config();
    config.launch_handshake_deadline_ms = SHORT_LAUNCH_BUDGET_MS;
    BrowserTiming::from_config(&config)
}

fn plane_with_timing(hooks: Hooks, timing: BrowserTiming) -> Planes {
    plane_with_hooks(
        ConstructionHooks {
            automatic: Some(hooks),
            ..ConstructionHooks::default()
        },
        timing,
    )
}

fn plane_with_hooks(hooks: ConstructionHooks, timing: BrowserTiming) -> Planes {
    Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        PlaneInputs {
            real_module: true,
            timing,
            choice: BrowserChoice::Automatic {
                product: BrowserProduct::ChromeStable,
            },
            hooks: Some(hooks),
        },
    )
}

fn accepted() -> AcceptedBindFacts {
    let mut facts = AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "route"),
        None,
        None,
        None,
        &subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    );
    facts.identity.conversation_key = "route".into();
    facts.identity.agent_project_id = "project".into();
    facts.identity.profile_disposition = ProfileDisposition::Disposable;
    facts.identity.session_kind = SessionKind::Subagent;
    facts.principal = Some(subc_protocol::Principal::Reserved {
        module_id: "prefrontal".into(),
    });
    facts.agent_project_id_attested = true;
    facts.session_kind_attested = true;
    facts.acts_as_agent = true;
    facts.identity.witness = cerebellum_core::dispatch_witness::DispatchWitness::armed();
    facts
}

fn fake_hooks(
    effects: &Arc<Effects>,
    resolver: impl Fn() -> Result<Box<dyn VerifiedLauncher>, ResolutionFailure> + Send + Sync + 'static,
) -> Hooks {
    let hooks = hooks_with_budget(effects, move |_| resolver());
    // The fake executable does not need a Time Machine reading. Tests of real
    // executable boundaries use hooks_with_budget directly, keeping that check.
    #[cfg(target_os = "macos")]
    let hooks = Hooks {
        backup_query: Some(Arc::new(ScriptedQuery::excluded())),
        ..hooks
    };
    hooks
}

fn hooks_with_budget(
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

fn clock(hooks: &mut Hooks) -> Arc<AtomicU64> {
    let start = Instant::now();
    let time = Arc::new(AtomicU64::new(0));
    let reading = time.clone();
    hooks.now = Some(Arc::new(move || {
        start + Duration::from_millis(reading.load(SeqCst))
    }));
    time
}

async fn launch(plane: &Planes) -> Value {
    handle_browser_control(BROWSER_LAUNCH, &json!({}), &accepted(), plane).await
}

#[tokio::test]
async fn automatic_pathless_construction_installs_a_real_service_without_a_probe() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let plane = plane(fake_hooks(&effects, || {
        Err(ResolutionFailure::NotInstalled)
    }));
    assert!(plane
        .browser_config
        .as_ref()
        .unwrap()
        .executable_path
        .is_none());
    assert!(
        plane.launch_service.is_some(),
        "Automatic must not apply the configured file filter"
    );
    assert_eq!(effects.resolves.load(SeqCst), 0);
    effects.assert_no_custody_or_child();
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn automatic_service_resolves_a_pathless_launch_before_profile_work() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let seen = effects.clone();
    let plane = plane(fake_hooks(&effects, move || {
        Err(if seen.resolves.load(SeqCst) == 1 {
            ResolutionFailure::NotInstalled
        } else {
            ResolutionFailure::Unverified
        })
    }));
    for (expected, reply) in [
        (1, json!({"outcome": "executable_missing"})),
        (
            2,
            json!({"outcome": "identity_unverifiable", "reason_code": UNVERIFIED}),
        ),
    ] {
        assert_eq!(launch(&plane).await, reply);
        assert_eq!(
            effects.resolves.load(SeqCst),
            expected,
            "each retry must reach the resolver"
        );
        effects.assert_no_custody_or_child();
    }
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn explicit_fixture_uses_its_path_and_never_resolves_automatic() {
    use crate::browser_choice::{BrowserSettings, BrowserTiming};

    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let path = std::env::current_exe().unwrap();
    let mut config = BrowserTiming::default().into_pathless_config();
    config.executable_path = Some(path.clone());
    let settings = BrowserSettings {
        timing: BrowserTiming::from_config(&config),
        choice: BrowserChoice::Explicit(crate::BrowserSurface::Available(config.clone())),
    };
    let mut input = PlaneInputs::new(settings, false);
    input.hooks = Some(ConstructionHooks {
        automatic: Some(fake_hooks(&effects, || {
            panic!("Explicit entered Automatic resolution")
        })),
        ..ConstructionHooks::default()
    });
    let planes = Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        input,
    );
    assert_eq!(
        planes
            .browser_config
            .as_ref()
            .unwrap()
            .executable_path
            .as_ref(),
        Some(&path)
    );
    assert!(
        planes.launch_service.is_some(),
        "fixture executable satisfies the file check"
    );
    // The supplied fixture has no identity so launch refuses before starting a process.
    assert_eq!(
        launch(&planes).await,
        json!({"outcome":"internal_failure", "stage":"expected_identity"})
    );
    assert_eq!(effects.resolves.load(SeqCst), 0);
    ResolutionWorkers::shared().wait_until_idle().await;
}

#[tokio::test]
async fn browser_launch_wire_distinguishes_confirmed_absence_from_unverified() {
    use crate::{control_flags, handle_tool_request_for_test_with_planes, Frame, FrameType};

    let _serial = TESTS.lock().await;
    for (failure, outcome, expected_reason) in [
        (ResolutionFailure::NotInstalled, "executable_missing", "The stable version of Google Chrome wasn’t found on this computer. Install it, then try again."),
        (ResolutionFailure::Unverified, "identity_unverifiable", "Couldn’t verify Google Chrome on this computer. Check the Chrome installation before trying again."),
    ] {
        let effects = Arc::new(Effects::default());
        let planes = plane(fake_hooks(&effects, move || Err(failure)));
        for (corr, request) in [
            (1, json!({"name":"browser_use","arguments":{"action":"launch"}})),
            (2, json!({"name":"browser.launch","arguments":{}})),
        ] {
            let frame = Frame::build(FrameType::Request, control_flags(), 4, 1, corr, serde_json::to_vec(&request).unwrap()).unwrap();
            let (writer, mut replies) = tokio::sync::mpsc::channel(8);
            handle_tool_request_for_test_with_planes(frame, &writer, &planes).await.unwrap();
            let response = replies.try_recv().unwrap();
            assert_eq!(response.header.ty, FrameType::Response);
            let reply: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(reply["outcome"], outcome, "{reply}");
            assert_eq!(reply["reason"], expected_reason, "{reply}");
            if outcome == "identity_unverifiable" {
                assert_eq!(reply["reason_code"], UNVERIFIED, "{reply}");
            }
        }
        assert_eq!(effects.resolves.load(SeqCst), 2);
        effects.assert_no_custody_or_child();
    }
    ResolutionWorkers::shared().wait_until_idle().await;
}

#[tokio::test]
async fn stalled_resolution_times_out_without_blocking_a_following_attempt() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let (entered, entered_result) = tokio::sync::oneshot::channel();
    let (unblock, blocked) = mpsc::channel();
    let (dropped, drop_result) = tokio::sync::oneshot::channel();
    let gate = Mutex::new(Some((entered, blocked, dropped)));
    let fixture_effects = effects.clone();
    let mut hooks = fake_hooks(&effects, move || {
        let next = gate.lock().unwrap().take();
        if let Some((entered, blocked, dropped)) = next {
            entered.send(()).unwrap();
            blocked.recv().unwrap();
            let mut proof = FixtureExecutable::new(fixture_effects.clone());
            proof.dropped = Some(dropped);
            Ok(Box::new(proof))
        } else {
            Err(ResolutionFailure::NotInstalled)
        }
    });
    let time = clock(&mut hooks);
    let plane = Arc::new(plane_with_timing(hooks, short_launch_timing()));
    let caller = tokio::spawn({
        let plane = plane.clone();
        async move { launch(&plane).await }
    });
    let outside_bound = Duration::from_secs(2);
    tokio::time::timeout(outside_bound, entered_result)
        .await
        .unwrap()
        .unwrap();
    time.store(SHORT_LAUNCH_BUDGET_MS, SeqCst);
    assert_launch_budget_expired(
        tokio::time::timeout(outside_bound, caller)
            .await
            .unwrap()
            .unwrap(),
        None,
    );
    assert_eq!(effects.resolves.load(SeqCst), 1);
    effects.assert_no_custody_or_child();

    assert_eq!(
        tokio::time::timeout(outside_bound, launch(&plane))
            .await
            .unwrap(),
        json!({"outcome": "executable_missing"})
    );
    assert_eq!(effects.resolves.load(SeqCst), 2);
    unblock.send(()).unwrap();
    tokio::time::timeout(outside_bound, drop_result)
        .await
        .unwrap()
        .unwrap();
    effects.assert_no_custody_or_child();
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

fn reopened(storage: &InMemoryJournalStorage) -> ProductionLaunchJournal {
    let copy = InMemoryJournalStorage::from_snapshot(storage.load().unwrap());
    ProductionLaunchJournal::open(
        super::super::launch_journal_config(),
        crate::PlaneJournalStorage::InMemory(copy),
    )
    .unwrap()
}

fn assert_rolled_back(effects: &Effects) {
    let acquired = effects.acquisitions.lock().unwrap();
    assert_eq!(acquired.len(), 1);
    let acquired = &acquired[0];
    assert!(acquired.fresh);
    assert!(acquired.root.exists());
    assert!(
        !acquired.profile.exists(),
        "roll back the newly opened disposable profile"
    );
    assert!(
        crate::profile_custody::lease_refusal(&acquired.holder).is_none(),
        "do not retain live custody"
    );
}

#[tokio::test]
async fn zero_budget_after_intent_rolls_back_without_creating_a_child() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || {
        Ok(Box::new(FixtureExecutable::new(next.clone())))
    });
    let time = clock(&mut hooks);
    let storage = hooks.journal.clone().unwrap();
    let gate_storage = storage.clone();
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
    let plane = plane_with_timing(hooks, short_launch_timing());

    let before = failure_stage_count("before_spawn");
    assert_launch_budget_expired(launch(&plane).await, Some("before_spawn"));
    assert!(failure_stage_count("before_spawn") > before);
    assert_eq!(effects.spawns.load(SeqCst), 0);
    assert_eq!(effects.releases.load(SeqCst), 0);
    assert_rolled_back(&effects);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    assert!(matches!(
        plane
            .sessions
            .acquire_launch_slot_for_profile("route", None),
        crate::browser_session::LaunchSlot::Acquired { .. }
    ));
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn cancellation_at_creation_names_the_stage_and_rolls_back() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || {
        Ok(Box::new(FixtureExecutable::new(next.clone())))
    });
    let storage = hooks.journal.clone().unwrap();
    #[cfg(target_os = "macos")]
    let query = hooks.backup_query.clone().unwrap();
    let cancelled = crate::CancelHandle::pending();
    let set = cancelled.clone();
    let gate_calls = Arc::new(AtomicUsize::new(0));
    let called = gate_calls.clone();
    hooks.before_creation = Some(Arc::new(move || {
        called.fetch_add(1, SeqCst);
        set.cancel();
    }));
    let plane = plane(hooks);
    let guard = invocation_guard(cancelled.clone());
    let reply = crate::grant_enforcement::scope(cancelled, async {
        crate::grant_enforcement::track_invocation(&guard);
        launch(&plane).await
    })
    .await;
    assert_eq!(
        reply,
        json!({"outcome": "launch_cancelled", "stage": "before_spawn"})
    );
    assert_eq!(gate_calls.load(SeqCst), 1);
    assert_eq!(effects.spawns.load(SeqCst), 0);
    assert_eq!(effects.releases.load(SeqCst), 0);
    assert_rolled_back(&effects);
    #[cfg(target_os = "macos")]
    assert_crash_report_directory_removed(&query);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    assert!(matches!(
        plane
            .sessions
            .acquire_launch_slot_for_profile("route", None),
        crate::browser_session::LaunchSlot::Acquired { .. }
    ));
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[cfg(target_os = "macos")]
fn assert_crash_report_directory_removed(query: &ScriptedQuery) {
    let asked = query.asked.lock().unwrap();
    let directory = asked
        .as_ref()
        .expect("query the created crash-report directory");
    assert!(
        !directory.try_exists().unwrap(),
        "remove the crash-report directory"
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn expiry_during_profile_setup_starts_no_backup_query() {
    check_backup_expiry(true).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn expiry_during_the_backup_query_takes_precedence_over_a_late_answer() {
    check_backup_expiry(false).await;
}

#[cfg(target_os = "macos")]
async fn check_backup_expiry(before_query: bool) {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || {
        Ok(Box::new(FixtureExecutable::new(next.clone())))
    });
    // A real negative answer is distinct from the launch budget expiring.
    let query = Arc::new(ScriptedQuery::included());
    hooks.backup_query = Some(query.clone());
    let observed = query.clone();
    let acquired = effects.clone();
    let start = Instant::now();
    hooks.now = Some(Arc::new(move || {
        let expired = if before_query {
            !acquired.acquisitions.lock().unwrap().is_empty()
        } else {
            observed.asked.lock().unwrap().is_some()
        };
        if expired {
            start + Duration::from_secs(30)
        } else {
            start
        }
    }));
    let storage = hooks.journal.clone().unwrap();
    let plane = plane(hooks);
    let reply = launch(&plane).await;
    if before_query {
        assert!(
            query.asked.lock().unwrap().is_none(),
            "backup ran after expiry"
        );
    } else {
        assert_crash_report_directory_removed(&query);
    }
    assert_launch_budget_expired(reply, None);
    assert_eq!(effects.spawns.load(SeqCst), 0);
    assert_eq!(effects.releases.load(SeqCst), 0);
    assert_rolled_back(&effects);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    assert!(matches!(
        plane
            .sessions
            .acquire_launch_slot_for_profile("route", None),
        crate::browser_session::LaunchSlot::Acquired { .. }
    ));
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn automatic_fake_launch_refuses_a_backed_up_crash_reports_directory_and_rolls_back() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || {
        Ok(Box::new(FixtureExecutable::new(next.clone())))
    });
    let query = Arc::new(ScriptedQuery::included());
    hooks.backup_query = Some(query.clone());
    let storage = hooks.journal.clone().unwrap();
    let plane = plane(hooks);

    assert_eq!(
        launch(&plane).await,
        json!({
            "outcome": "internal_failure",
            "stage": "crash_reports_directory",
            "reason_code": "crash_reports_directory_backed_up",
        })
    );
    assert_eq!(effects.spawns.load(SeqCst), 0);
    assert_eq!(effects.releases.load(SeqCst), 0);
    assert_rolled_back(&effects);
    assert_crash_report_directory_removed(&query);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    assert!(matches!(
        plane
            .sessions
            .acquire_launch_slot_for_profile("route", None),
        crate::browser_session::LaunchSlot::Acquired { .. }
    ));
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

fn invocation_guard(cancelled: crate::CancelHandle) -> Arc<crate::ability_grants::InvocationGuard> {
    use crate::ability_grants::{
        turn_on::AbilityVersion, AbilityGrants, GrantRow, InvocationGuard, Picks, Reach,
    };
    let store = Arc::new(AbilityGrants::in_memory());
    let site = "https://example.test".to_owned();
    let row = GrantRow {
        agent_id: "agent".into(),
        ability: "@fixture/browser".into(),
        reach: Reach {
            mail_address: false,
            apps: vec![],
            sites: vec![site.clone()],
            stores: vec![],
            app_commands: vec![],
        },
        reach_digest: "sha256:test".into(),
        acts_allowed: true,
        picks: Picks {
            mail_address: None,
            apps: vec![],
            sites: vec![site],
            stores: Default::default(),
        },
        granted_at_ms: 1,
        machine_uuid: None,
    };
    let snapshot = || store.snapshot(&row.agent_id, &row.ability).unwrap();
    store
        .compare_and_write(row.clone(), snapshot().stamp)
        .unwrap()
        .unwrap();
    let version = AbilityVersion {
        ability: row.ability.clone(),
        reach: row.reach.clone(),
        reach_digest: row.reach_digest.clone(),
        acts: true,
    };
    InvocationGuard::bind(
        &store,
        &row,
        snapshot().stamp,
        version,
        None,
        Some(cancelled),
    )
    .unwrap()
}

#[tokio::test]
async fn handshake_does_not_restart_the_budget_after_release() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let instant = Instant::now();
    let time = Arc::new(AtomicU64::new(0));
    let (release_time, read_time) = (time.clone(), time);
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || {
        let mut fixture = FixtureExecutable::new(next.clone());
        fixture.expire_on_release = Some(release_time.clone());
        Ok(Box::new(fixture))
    });
    hooks.now = Some(Arc::new(move || {
        instant + Duration::from_millis(read_time.load(SeqCst))
    }));
    let plane = plane_with_timing(hooks, short_launch_timing());

    let reply = launch(&plane).await;
    assert_eq!(
        reply,
        json!({
            "outcome": "profile_startup_indeterminate",
            "stage": "handshake_deadline",
            "cause": "deadline_expired",
            "ambiguity": "indeterminate_startup_failure",
            "possible_reasons": ["external_profile_holder", "profile_unopenable_or_corrupt", "browser_startup_failure", "invalid_browser_invocation", "platform_or_sandbox_denial"],
        })
    );
    assert_eq!(effects.spawns.load(SeqCst), 1);
    assert_eq!(effects.releases.load(SeqCst), 1);
    assert_rolled_back(&effects);
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

fn assert_launch_budget_expired(reply: Value, stage: Option<&str>) {
    assert_eq!(reply["outcome"], "identity_unverifiable", "{reply}");
    assert_eq!(reply["reason_code"], "deadline_expired", "{reply}");
    assert_eq!(reply["stage"].as_str(), stage, "{reply}");
    assert!(
        reply["remedy"].as_str().unwrap().contains("times out"),
        "{reply}"
    );
}

fn failure_stage_count(name: &str) -> u64 {
    let report = crate::with_process_gauges(crate::HealthState::new().report());
    let crate::ModuleControlResponse::HealthCheck {
        metrics: Some(metrics),
        ..
    } = report
    else {
        panic!("expected a health report with metrics");
    };
    metrics["browserLaunchFailureStages"][name]
        .as_u64()
        .unwrap()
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

#[tokio::test]
async fn successful_automatic_launch_reports_both_checkpoints_and_is_recoverable() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let hooks = fake_hooks(&effects, move || {
        Ok(Box::new(FixtureExecutable::new(next.clone())))
    });
    let storage = hooks.journal.clone().unwrap();
    let plane = plane(hooks);

    let reply = launch(&plane).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(
        reply["executable_identity_checkpoints"],
        "before_spawn_and_after_exec"
    );
    assert_eq!(reply.as_object().unwrap().len(), 5);
    assert_eq!(launch(&plane).await["outcome"], "browser_session_exists");
    assert_eq!(effects.resolves.load(SeqCst), 1);
    assert_eq!(effects.spawns.load(SeqCst), 1);
    assert_eq!(effects.releases.load(SeqCst), 1);

    let mut after_restart = reopened(&storage);
    let record = after_restart.active_launch_record(1).unwrap().unwrap();
    assert!(record.dispatched && record.attestation_trusted);
    assert_eq!(
        record.intent.launch_attempt_id,
        reply["browser_session_id"].as_str().unwrap()
    );
    let mut process = super::super::ProductionOrphanProcessControl {
        reap_deadline: Duration::from_secs(2),
    };
    let mut custody = RecordedCustody(Some(effects.acquisitions.lock().unwrap()[0].holder.clone()));
    let outcomes =
        super::super::recover_browser_launches(&mut after_restart, &mut process, &mut custody)
            .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].journal_action.is_some());
    assert!(custody.0.is_none());
    assert!(after_restart.active_launch_record(1).unwrap().is_none());

    let _ = handle_browser_control(
        BROWSER_CLOSE,
        &json!({"browser_session_id": reply["browser_session_id"]}),
        &accepted(),
        &plane,
    )
    .await;
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}
