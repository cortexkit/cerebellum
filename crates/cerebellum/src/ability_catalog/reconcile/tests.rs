use std::{fs, future::Future, path::PathBuf, time::Duration};

use cortexkit_test_support::ScratchDir;

pub(crate) mod fixture_io;
pub(crate) mod grant_effects;
pub(in crate::ability_catalog) mod pin_status;
mod records;
mod removal_consumers;
mod stop_use;

pub(in crate::ability_catalog) use super::records::Unsupported;
use super::{
    records::{APPLIED_FILE, PENDING_FILE},
    *,
};
use crate::ability_catalog::{
    reader::{CatalogReadReply, OpenedRoute},
    test_packages::{Catalog, Fixture, Published},
};
use fixture_io::catalog_io;

pub(crate) const ROOT: &str = "@acme/ability-sample";
pub(in crate::ability_catalog) const DEP: &str = "@acme/ability-dependency";
pub(crate) const INSTALL: &str = "catalog.install_generation";
pub(crate) const ACK: &str = "catalog.ack_activation";

tokio::task_local! {
    // Capture failures from just this reconcile, not from concurrent tests.
    pub(super) static RECORDED_FAILURES: std::cell::RefCell<Vec<Failure>>;
}

pub(in crate::ability_catalog) fn capture_failures<F: Future>(
    trial: F,
) -> impl Future<Output = F::Output> {
    RECORDED_FAILURES.scope(Default::default(), trial)
}

pub(in crate::ability_catalog) fn recorded_failure_count() -> usize {
    RECORDED_FAILURES.with(|failures| failures.borrow().len())
}

pub(in crate::ability_catalog) fn recorded_failure_codes() -> Vec<String> {
    RECORDED_FAILURES.with(|failures| {
        failures
            .borrow()
            .iter()
            .map(|failure| failure.code.clone())
            .collect()
    })
}

pub(in crate::ability_catalog) fn failure_code(failure: &Failure) -> &str {
    &failure.code
}

#[derive(Clone)]
pub(crate) struct Route {
    pub(in crate::ability_catalog) generation: Value,
    pub(in crate::ability_catalog) ack: Result<Value, CallError>,
    bytes: Catalog,
    pub(crate) calls: Arc<Mutex<Vec<(&'static str, Value)>>>,
    pub(crate) before_ack: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Route {
    pub(in crate::ability_catalog) fn new(generation: Value, bytes: Vec<Published>) -> Self {
        Self {
            generation,
            ack: Ok(ack("next", "active")),
            bytes: Catalog::new(bytes),
            calls: Default::default(),
            before_ack: None,
        }
    }

    pub(crate) fn methods(&self) -> Vec<&'static str> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(method, _)| *method)
            .collect()
    }
}

impl CatalogOpener for Route {
    fn open(&self) -> OpenedRoute<'_> {
        Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn CatalogReadRoute>) })
    }
}

impl CatalogReadRoute for Route {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        self.calls.lock().unwrap().push((method, params.clone()));
        match method {
            INSTALL => Box::pin(async { Ok(self.generation.clone()) }),
            ACK => Box::pin(async {
                if let Some(assert_staged) = &self.before_ack {
                    assert_staged();
                }
                self.ack.clone()
            }),
            _ => self.bytes.call(method, params),
        }
    }
}

pub(crate) fn empty_route() -> Arc<dyn CatalogOpener> {
    Arc::new(Route::new(Value::Null, vec![]))
}

pub(crate) fn copy_store(install: &Reconciler) -> Arc<CopyStore> {
    Arc::clone(&install.copies)
}

/// Open the queue before loading the installation: recovery can publish
/// notices while replaying a commit, before the loader returns.
pub(crate) trait NoticeQueue: Sized {
    fn open() -> (Arc<Self>, Arc<PublishBatch>);
}

/// Rule tests inspect what the commit handed off, before the service turns
/// it into messages. Service tests use the real publisher and its receiver.
pub(crate) type Home = TestHome<Changes>;

#[derive(Default)]
pub(crate) struct Changes(Mutex<Vec<CommittedChange>>);

impl NoticeQueue for Changes {
    fn open() -> (Arc<Self>, Arc<PublishBatch>) {
        let queue = Arc::new(Self::default());
        let sender = Arc::clone(&queue);
        let publish: Arc<PublishBatch> = Arc::new(move |batch| {
            sender.0.lock().unwrap().extend_from_slice(batch);
            true
        });
        (queue, publish)
    }
}

impl Changes {
    fn drain_queued_access_changes(&self) -> Vec<CommittedChange> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

pub(crate) struct Installation<Q> {
    pub(crate) install: Arc<Reconciler>,
    pub(crate) events: Arc<Q>,
}

impl<Q> std::ops::Deref for Installation<Q> {
    type Target = Arc<Reconciler>;

    fn deref(&self) -> &Self::Target {
        &self.install
    }
}

pub(crate) struct TestHome<Q> {
    _scratch: ScratchDir,
    pub(in crate::ability_catalog) path: PathBuf,
    queue: std::marker::PhantomData<Q>,
}

impl<Q: NoticeQueue> TestHome<Q> {
    pub(crate) fn new() -> Self {
        let scratch = ScratchDir::new("ability-reconcile");
        let path = scratch.path().canonicalize().unwrap();
        Self {
            _scratch: scratch,
            path,
            queue: std::marker::PhantomData,
        }
    }

    pub(crate) fn load(&self) -> Installation<Q> {
        self.try_load().unwrap()
    }

    fn try_load(&self) -> io::Result<Installation<Q>> {
        self.try_load_on(resolve::platform())
    }

    /// `try_load` with the saved names `platform` uses in the grant file and
    /// the pending record, whichever system runs the test.
    fn try_load_on(&self, platform: cerebellum_ability::Platform) -> io::Result<Installation<Q>> {
        self.try_load_with_opener(platform, empty_route())
    }

    pub(in crate::ability_catalog) fn try_load_with_opener(
        &self,
        platform: cerebellum_ability::Platform,
        opener: Arc<dyn CatalogOpener>,
    ) -> io::Result<Installation<Q>> {
        self.load_store(
            Arc::new(AbilityGrants::at_data_home_on(
                &self.path,
                Some("test-computer".into()),
                platform,
            )),
            opener,
        )
    }

    pub(crate) fn load_for(&self, grants: Arc<AbilityGrants>) -> Installation<Q> {
        self.load_store(grants, empty_route()).unwrap()
    }

    pub(in crate::ability_catalog) fn load_in_memory_with_opener(
        &self,
        opener: Arc<dyn CatalogOpener>,
    ) -> Installation<Q> {
        self.load_store(Arc::new(AbilityGrants::in_memory()), opener)
            .unwrap()
    }

    fn load_store(
        &self,
        grants: Arc<AbilityGrants>,
        opener: Arc<dyn CatalogOpener>,
    ) -> io::Result<Installation<Q>> {
        let (events, publish_batch) = Q::open();
        let install = Reconciler::load_with(
            &self.path,
            Arc::new(CopyStore::at_data_home(&self.path)),
            grants,
            opener,
            publish_batch,
        )?;
        Ok(Installation { install, events })
    }

    pub(in crate::ability_catalog) fn saved(&self) -> Saved {
        let (applied, pending) = self.records().load().unwrap();
        Saved { applied, pending }
    }

    fn records(&self) -> Records {
        Records::at_data_home(&self.path, resolve::platform())
    }

    pub(in crate::ability_catalog) fn file(&self, name: &str) -> PathBuf {
        self.path.join("cortexkit/cerebellum/abilities").join(name)
    }

    pub(crate) fn copy(&self, entry: &Value) -> PathBuf {
        self.file("packages")
            .join(entry["archive_sha256"].as_str().unwrap())
    }

    pub(crate) fn corrupt_applied_module(&self, install: &Reconciler) {
        let applied = install.applied_snapshot();
        let digest = &applied.packages[ROOT].copy.pin.archive_sha256;
        fs::write(
            self.file("packages").join(digest).join("module.wasm"),
            b"corrupt",
        )
        .unwrap();
    }

    pub(crate) fn check_broken_installation_fails_to_open(&self) {
        fs::write(self.file(APPLIED_FILE), b"broken").unwrap();
        assert!(self.try_load().is_err());
    }

    fn grant_document(&self) -> PathBuf {
        let journal = self.path.join("cortexkit/cerebellum").join("journal");
        fs::create_dir_all(&journal).unwrap();
        journal.join(crate::ability_grants::STORE_FILE)
    }
}

/// Compare the complete records across a restart, including any pending effects.
#[derive(Debug, PartialEq)]
pub(in crate::ability_catalog) struct Saved {
    pub(in crate::ability_catalog) applied: AppliedSnapshot,
    pending: Option<Pending>,
}

impl Saved {
    pub(in crate::ability_catalog) fn target(&self) -> Option<&AppliedSnapshot> {
        self.pending.as_ref().map(|pending| &pending.target)
    }
}

pub(in crate::ability_catalog) fn save_without_operations(install: &Reconciler) {
    let mut applied = (*install.applied_snapshot()).clone();
    applied.packages.get_mut(ROOT).unwrap().operations = None;
    install.records.write_applied(&applied).unwrap();
}

pub(in crate::ability_catalog) fn assert_cleared(
    install: &Reconciler,
    agent: &str,
    incarnation: &str,
) {
    let reports = install.reports.queued();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].kind,
        crate::ability_catalog::report_intent::Kind::Clear
    );
    assert_eq!(reports[0].incarnation, incarnation);
    assert_eq!(reports[0].agent_id, agent);
}

pub(crate) fn ack(id: &str, state: &str) -> Value {
    json!({"generation": {"generation_id": id, "state": state}})
}

pub(in crate::ability_catalog) fn packages(
    name: &str,
    version: &str,
    incarnation: &str,
    root: bool,
) -> (Published, Value) {
    publish_fixture(Fixture::new(), name, version, incarnation, root)
}

pub(in crate::ability_catalog) fn publish_fixture(
    mut fixture: Fixture,
    name: &str,
    version: &str,
    incarnation: &str,
    root: bool,
) -> (Published, Value) {
    for metadata in [&mut fixture.ability, &mut fixture.ck] {
        metadata["name"] = json!(name);
        metadata["version"] = json!(version);
    }
    let published = fixture.publish();
    let mut pin = published.pin.clone();
    pin["root"] = json!(root);
    pin["incarnation"] = json!(incarnation);
    (published, pin)
}

// Every platform can check the same calendar pick; no native app is opened.
pub(in crate::ability_catalog) fn calendar_fixture() -> Fixture {
    let mut fixture = Fixture::new();
    fixture.ability["platforms"] = json!(["linux", "macos", "windows"]);
    fixture.ck["body"]["ability"]["platforms"] = fixture.ability["platforms"].clone();
    fixture.ability["reach"] = json!({"apps":[],"sites":[],"stores":["cap/calendar.read@1"]});
    fixture
}

pub(crate) async fn apply_card_version(
    install: &Arc<Reconciler>,
    revision: u64,
    version: &str,
    incarnation: &str,
    revoked: bool,
) {
    install.set_host_reviewed(true);
    install_card_version(install, revision, version, incarnation, revoked).await;
}

/// Service tests exercise the host support this build actually has.
pub(crate) async fn install_card_version(
    install: &Arc<Reconciler>,
    revision: u64,
    version: &str,
    incarnation: &str,
    revoked: bool,
) {
    let (bytes, entry) = publish_fixture(calendar_fixture(), ROOT, version, incarnation, true);
    let id = format!("generation-{revision}");
    let mut route = active(revision, &id, &[entry], vec![bytes]);
    route.generation["active"]["consumers"] = json!(["cerebellum"]);
    if revoked {
        route.generation["active"]["pinned_status"] =
            json!([{"state":"revoked","name":ROOT,"version":version}]);
    }
    run(install, &route, &id).await.unwrap();
}

pub(crate) fn grant_store(install: &Reconciler) -> &Arc<AbilityGrants> {
    &install.grants
}

/// Apply an installation and then its removal. Seeding permissions afterwards
/// models an older backup coming back without its installed packages.
pub(crate) async fn after_uninstall(home: &Home) -> Arc<Reconciler> {
    let install = home.load();
    install_then_remove(&install, ROOT).await;
    install.install
}

pub(crate) async fn install_then_remove(install: &Arc<Reconciler>, name: &str) {
    let (bytes, entry) = publish_fixture(calendar_fixture(), name, "1.0.0", "inc", true);
    let mut route = active(1, "installed", &[entry], vec![bytes]);
    route.generation["active"]["consumers"] = json!(["cerebellum"]);
    catalog_io!(run(install, &route, "installed"))
        .await
        .unwrap();
    assert!(install.installed(name));
    run(install, &everything_uninstalled(2), "empty")
        .await
        .unwrap();
    assert!(!install.installed(name));
    assert_eq!(install.applied_snapshot().revision, 2);
}

/// No abilities remain installed. The catalog names this module as a consumer
/// so the empty set applies to it, too.
pub(crate) fn everything_uninstalled(revision: u64) -> Route {
    let mut route = active(revision, "empty", &[], vec![]);
    route.generation["active"]["consumers"] = json!(["cerebellum"]);
    route
}

pub(crate) fn reports_queued(install: &Reconciler) -> usize {
    install.reports.queued().len()
}

#[cfg(all(ability_package_host_reviewed, not(feature = "test-support")))]
pub(crate) fn queued_report_incarnations(install: &Reconciler) -> Vec<String> {
    install
        .reports
        .queued()
        .into_iter()
        .map(|report| report.incarnation)
        .collect()
}

pub(crate) fn empty_read(revision: u64) -> Route {
    Route::new(view(revision, Value::Null, vec![], &[]), vec![])
}

pub(crate) fn unreadable_read() -> Route {
    Route::new(Value::Null, vec![])
}

pub(crate) fn confirm_empty_at(install: &Reconciler) -> Option<Instant> {
    *install.empty_retry_at.borrow()
}

/// Model a package from an older version that used a name now reserved for a
/// built-in ability. A normal installation can no longer produce this state.
pub(crate) fn save_under_builtin_name(install: &Reconciler, name: &str) {
    let mut applied = (*install.applied_snapshot()).clone();
    let package = applied.packages.remove(ROOT).unwrap();
    applied.packages.insert(name.into(), package);
    install.records.write_applied(&applied).unwrap();
}

pub(crate) fn mark_withdrawn(install: &Reconciler, agent: &str) {
    let mut markers = install.records.withdrawn().unwrap();
    markers.insert(crate::ability_grants::GrantPair::new(agent, ROOT));
    install.records.write_withdrawn(&markers).unwrap();
}

/// Simulate a busy catalog until the caller drops the guard. Exclude new
/// updates and never take ownership of an unfinished background commit.
pub(crate) fn hold_commit(install: &Reconciler) -> Option<impl Drop + '_> {
    struct Busy<'a> {
        install: &'a Reconciler,
        _exclusive: tokio::sync::MutexGuard<'a, State>,
    }

    impl Drop for Busy<'_> {
        fn drop(&mut self) {
            self.install.committing.store(false, Release);
        }
    }

    let exclusive = install.reconcile_lock.try_lock().ok()?;
    install
        .committing
        .compare_exchange(false, true, Release, Relaxed)
        .ok()?;
    Some(Busy {
        install,
        _exclusive: exclusive,
    })
}

#[tokio::test]
async fn a_simulated_commit_cannot_end_an_existing_commit() {
    let home = Home::new();
    let install = home.load();
    install.check_serving().unwrap();
    let held = hold_commit(&install).unwrap();
    assert!(install.reconcile_lock.try_lock().is_err());
    assert!(hold_commit(&install).is_none());
    assert!(matches!(
        install.check_serving(),
        Err(StoreError::CatalogCommitting)
    ));
    drop(held);
    install.check_serving().unwrap();

    // A detached commit still owns the flag even after the caller times out
    // and lets go of the reconciliation lock.
    install.committing.store(true, Release);
    assert!(install.reconcile_lock.try_lock().is_ok());
    assert!(hold_commit(&install).is_none());
    assert!(matches!(
        install.check_serving(),
        Err(StoreError::CatalogCommitting)
    ));
}

/// Fail every later change to the withdrawn markers.
pub(crate) fn fail_marker_writes(install: &Reconciler) {
    install.marker_writes_fail.store(true, Relaxed);
}

pub(super) type CommitLockProbe = Box<dyn FnOnce(&Mutex<()>) + Send>;

/// Observe the next commit-lock acquisition on the thread that attempts it.
pub(crate) fn before_next_commit_lock(
    install: &Reconciler,
    probe: impl FnOnce(&Mutex<()>) + Send + 'static,
) {
    *install.before_commit_lock.lock().unwrap() = Some(Box::new(probe));
}

pub(in crate::ability_catalog) fn generation(id: &str, state: &str, closure: &[Value]) -> Value {
    json!({"generation_id": id, "state": state, "closure": closure})
}

pub(in crate::ability_catalog) fn view(
    revision: u64,
    active: Value,
    ready: Vec<Value>,
    locked: &[Value],
) -> Value {
    let locked: Vec<_> = locked
        .iter()
        .map(|pin| {
            json!({
                "name": pin["name"], "incarnation": pin["incarnation"],
            })
        })
        .collect();
    json!({"generation": revision, "active": active, "ready": ready, "locked": locked})
}

pub(in crate::ability_catalog) fn next(
    revision: u64,
    pins: &[Value],
    bytes: Vec<Published>,
) -> Route {
    Route::new(
        view(
            revision,
            Value::Null,
            vec![generation("next", "ready", pins)],
            pins,
        ),
        bytes,
    )
}

pub(in crate::ability_catalog) fn active(
    revision: u64,
    id: &str,
    pins: &[Value],
    bytes: Vec<Published>,
) -> Route {
    Route::new(
        view(revision, generation(id, "active", pins), vec![], pins),
        bytes,
    )
}

/// The deadline for a reconcile, prefetch or catalog read whose timing the
/// test does not check. Those calls make files and directories durable as they
/// go. On macOS every such sync flushes the whole drive cache, so while other
/// tests in a parallel run write to the same disk one call can take many times
/// as long as it does alone, and a deadline of a few seconds can expire on a
/// correct run. Like the hang guard, this only catches work that never
/// finishes. Tests of what happens when a deadline expires keep their own
/// short deadlines.
pub(crate) fn untimed_deadline() -> Instant {
    Instant::now() + crate::test_support::HANG_GUARD
}

pub(crate) async fn run(
    install: &Arc<Reconciler>,
    route: &Route,
    marker: &str,
) -> Result<(), Failure> {
    install
        .reconcile_on(route, Some(marker), untimed_deadline())
        .await
}

pub(crate) fn assert_no_pending(home: &TestHome<impl NoticeQueue>) {
    assert!(
        !home.file(PENDING_FILE).exists(),
        "unexpected pending record"
    );
}

#[tokio::test]
async fn ready_stages_roots_and_dependencies_before_ack_and_keeps_them_after_restart() {
    let home = Home::new();
    let install = home.load();
    let (root, root_pin) = packages(ROOT, "1.0.0", "root-1", true);
    let (dependency, dep_pin) = packages(DEP, "2.0.0", "dep-2", false);
    let mut route = next(
        4,
        &[root_pin.clone(), dep_pin.clone()],
        vec![root, dependency],
    );
    let path = home.path.clone();
    let root_path = home.copy(&root_pin);
    let dependency_path = home.copy(&dep_pin);
    route.before_ack = Some(Arc::new(move || {
        let (applied, pending) = Records::at_data_home(&path, resolve::platform())
            .load()
            .unwrap();
        assert!(applied.packages.is_empty());
        let pending = pending.expect("pending record is durable before ack");
        assert_eq!(pending.target.packages.len(), 2);
        assert!(root_path.is_dir() && dependency_path.is_dir());
    }));

    run(&install, &route, "4").await.unwrap();
    assert_eq!(
        route.calls.lock().unwrap().last().unwrap(),
        &(ACK, json!({"target":"install","generation":"next"}))
    );
    assert_eq!(
        route
            .methods()
            .iter()
            .filter(|method| **method == "catalog.read_blob")
            .count(),
        4
    );
    assert!(!route.methods().contains(&"catalog.read_member"));
    assert!(install.applied.get().packages[ROOT].copy.pin.root);
    assert!(!install.applied.get().packages[DEP].copy.pin.root);
    assert_no_pending(&home);
    assert!(home.file(APPLIED_FILE).exists());
    assert_eq!(*home.load().applied.get(), *install.applied.get());
}

#[tokio::test]
async fn failed_dependency_keeps_the_previous_generation_and_never_acks() {
    let home = Home::new();
    let install = home.load();
    let (root, root_pin) = packages(ROOT, "1.0.0", "a", true);
    let install_root = active(1, "old", std::slice::from_ref(&root_pin), vec![root]);
    run(&install, &install_root, "1").await.unwrap();
    let previous = install.applied.get();
    let (mut dep, dep_pin) = packages(DEP, "1.0.0", "b", false);
    dep.archive[0] ^= 1;
    let broken = next(2, &[root_pin.clone(), dep_pin], vec![dep]);
    assert_eq!(
        run(&install, &broken, "2").await.unwrap_err().code,
        "package_mismatch"
    );
    assert!(!broken.methods().contains(&ACK));
    assert_no_pending(&home);
    assert!(Arc::ptr_eq(&previous, &install.applied.get()));
    assert!(home.copy(&root_pin).exists());
}

#[tokio::test]
async fn active_adoption_and_already_matched_generations_do_not_ack() {
    let home = Home::new();
    let install = home.load();
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    let initial = active(1, "current", std::slice::from_ref(&pin), vec![root]);
    catalog_io!(run(&install, &initial, "1")).await.unwrap();
    assert!(!initial.methods().contains(&ACK));
    let previous = install.applied.get();
    assert_eq!(previous.generation_id.as_deref(), Some("current"));
    let repeated = active(1, "current", &[pin], vec![]);
    let reads = install.copies.prefetched_reads.load(Relaxed);
    catalog_io!(run(&install, &repeated, "1")).await.unwrap();
    assert_eq!(repeated.methods(), [INSTALL]);
    assert!(Arc::ptr_eq(&previous, &install.applied.get()));
    assert_eq!(install.copies.prefetched_reads.load(Relaxed), reads);
}

async fn assert_malformed(change: impl FnOnce(&mut Value)) {
    let home = Home::new();
    let install = home.load();
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    run(
        &install,
        &active(1, "old", std::slice::from_ref(&pin), vec![root]),
        "1",
    )
    .await
    .unwrap();
    let mut lost = next(2, &[], vec![]);
    lost.ack = Err(CallError::Transport);
    run(&install, &lost, "2").await.unwrap_err();
    let saved = fs::read(home.file(PENDING_FILE)).unwrap();
    let old = install.applied.get();
    let mut degraded = generation("old", "degraded", &[pin]);
    degraded["error"] = json!({"code":"pinned_revoked", "name":ROOT, "version":"1.0.0"});
    let mut read = view(3, degraded, vec![generation("next", "ready", &[])], &[]);
    change(&mut read);
    let before = MALFORMED_COUNT.load(Relaxed);
    let route = Route::new(read, vec![]);
    assert_eq!(
        run(&install, &route, "3").await.unwrap_err().code,
        MALFORMED
    );
    assert_eq!(route.methods(), [INSTALL]);
    assert_eq!(fs::read(home.file(PENDING_FILE)).unwrap(), saved);
    assert!(Arc::ptr_eq(&old, &install.applied.get()));
    assert!(!install.applied.get().packages[ROOT].revoked);
    assert!(MALFORMED_COUNT.load(Relaxed) > before);
}

#[tokio::test]
async fn two_ready_is_malformed_without_effects() {
    assert_malformed(|read| {
        read["ready"]
            .as_array_mut()
            .unwrap()
            .push(generation("other", "ready", &[]));
    })
    .await;
}

#[tokio::test]
async fn missing_locked_is_malformed_without_effects() {
    assert_malformed(|read| {
        read.as_object_mut().unwrap().remove("locked");
    })
    .await;
}

#[tokio::test]
async fn non_array_locked_is_malformed_without_effects() {
    assert_malformed(|read| {
        read["locked"] = json!({});
    })
    .await;
}

#[tokio::test]
async fn a_delayed_lower_revision_cannot_roll_back_a_matched_active_revision() {
    let home = Home::new();
    let install = home.load();
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    run(
        &install,
        &active(3, "old", std::slice::from_ref(&pin), vec![root]),
        "3",
    )
    .await
    .unwrap();
    run(
        &install,
        &active(5, "old", std::slice::from_ref(&pin), vec![]),
        "5",
    )
    .await
    .unwrap();
    let snapshot = install.applied.get();
    assert_eq!(snapshot.revision, 5);
    let delayed = active(4, "old", &[pin], vec![]);
    run(&install, &delayed, "old-marker").await.unwrap();
    assert_eq!(delayed.methods(), [INSTALL]);
    assert!(Arc::ptr_eq(&snapshot, &install.applied.get()));
    assert_no_pending(&home);
}

#[tokio::test]
async fn blocked_ack_discards_pending_keeps_copies_and_retries_only_after_revision_or_marker_changes(
) {
    let home = Home::new();
    let install = home.load();
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    run(
        &install,
        &active(1, "old", std::slice::from_ref(&pin), vec![root]),
        "marker-1",
    )
    .await
    .unwrap();
    let grants = home.grant_document();
    let original_grants = b"{\"format\":1, \"rows\":[] }\n";
    fs::write(&grants, original_grants).unwrap();
    let previous = install.applied.get();
    let unchanged = || {
        Route::new(
            view(
                2,
                Value::Null,
                vec![generation("next", "ready", &[])],
                std::slice::from_ref(&pin),
            ),
            vec![],
        )
    };
    let mut blocked = unchanged();
    blocked.ack = Err(CallError::Refused(BLOCKED.into(), None));
    assert_eq!(
        run(&install, &blocked, "marker-1").await.unwrap_err(),
        Failure::new(Some("next"), BLOCKED)
    );
    assert_no_pending(&home);
    assert!(Arc::ptr_eq(&previous, &install.applied.get()));
    assert_eq!(fs::read(&grants).unwrap(), original_grants);
    assert!(home.copy(&pin).exists());

    let same = unchanged();
    install
        .reconcile_on(&same, None, untimed_deadline())
        .await
        .unwrap();
    run(&install, &same, "marker-1").await.unwrap();
    assert_eq!(same.methods(), [INSTALL, INSTALL]);
    assert_no_pending(&home);
    assert_eq!(
        run(&install, &blocked, "marker-2").await.unwrap_err().code,
        BLOCKED
    );
    assert_eq!(blocked.methods(), [INSTALL, ACK, INSTALL, ACK]);

    let new_revision = next(3, &[], vec![]);
    run(&install, &new_revision, "marker-2").await.unwrap();
    assert_eq!(new_revision.methods(), [INSTALL, ACK]);
    assert!(install.applied.get().packages.is_empty());
}

#[tokio::test]
async fn ack_not_required_settles_memory_only_generation_without_failure_or_retry() {
    let home = Home::new();
    let install = home.load();
    let ready = generation("next", "ready", &[json!({"kind": "memory-profile"})]);
    let current = generation("current", "active", &[]);
    let mut route = Route::new(view(2, current.clone(), vec![ready.clone()], &[]), vec![]);
    route.ack = Err(CallError::Refused("caller_forbidden".into(), None));

    RECORDED_FAILURES
        .scope(Default::default(), async {
            let result = run(&install, &route, "marker-1").await;
            RECORDED_FAILURES.with(|failures| {
                assert!(
                    failures.borrow().is_empty(),
                    "recorded {:?}",
                    failures.borrow()
                );
            });
            result.unwrap();
        })
        .await;
    assert_eq!(route.methods(), [INSTALL, ACK]);
    assert_eq!(
        install.applied.get().generation_id.as_deref(),
        Some("current")
    );
    assert_no_pending(&home);

    let repeated = Route::new(view(3, current, vec![ready], &[]), vec![]);
    run(&install, &repeated, "marker-2").await.unwrap();
    assert_eq!(repeated.methods(), [INSTALL]);
    assert_eq!(
        install.applied.get().generation_id.as_deref(),
        Some("current")
    );
    assert_eq!(install.applied.get().revision, 3);
}

#[tokio::test]
async fn ack_caller_forbidden_for_an_ability_fails_on_every_trigger_without_applying() {
    let home = Home::new();
    let install = home.load();
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    let mut route = next(2, std::slice::from_ref(&pin), vec![root]);
    route.ack = Err(CallError::Refused("caller_forbidden".into(), None));

    RECORDED_FAILURES
        .scope(Default::default(), async {
            let failure = Failure::new(Some("next"), "caller_forbidden");
            assert_eq!(
                run(&install, &route, "marker-1").await.unwrap_err(),
                failure
            );
            RECORDED_FAILURES.with(|failures| assert_eq!(*failures.borrow(), [failure]));
        })
        .await;
    assert!(route.methods().contains(&ACK));
    assert!(install.applied.get().packages.is_empty());
    assert_no_pending(&home);

    // A refusal for a generation that carries abilities breaks the contract, so the
    // id is not remembered: the next trigger acknowledges again and fails again.
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    let mut repeated = next(3, &[pin], vec![root]);
    repeated.ack = Err(CallError::Refused("caller_forbidden".into(), None));
    assert_eq!(
        run(&install, &repeated, "marker-2").await.unwrap_err(),
        Failure::new(Some("next"), "caller_forbidden")
    );
    assert!(repeated.methods().contains(&ACK));
    assert!(install.applied.get().packages.is_empty());
    assert_no_pending(&home);
}

#[tokio::test]
async fn a_different_ack_refusal_is_retried_without_restaging_while_the_reply_is_lost() {
    let home = Home::new();
    let install = home.load();
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    let mut refused = next(2, std::slice::from_ref(&pin), vec![root]);
    refused.ack = Err(CallError::Refused("peer_build_too_old".into(), None));
    assert_eq!(
        run(&install, &refused, "2").await.unwrap_err().code,
        "peer_build_too_old"
    );
    assert_no_pending(&home);
    assert!(install.applied.get().packages.is_empty());

    for wrong in [ack("wrong", "active"), ack("next", "degraded")] {
        let mut malformed_ack = next(2, std::slice::from_ref(&pin), vec![]);
        malformed_ack.ack = Ok(wrong);
        assert_eq!(
            run(&install, &malformed_ack, "2").await.unwrap_err().code,
            UNAVAILABLE
        );
        assert_eq!(malformed_ack.methods(), [INSTALL, ACK]);
        assert!(install.applied.get().packages.is_empty());
        assert!(
            home.file(PENDING_FILE).exists(),
            "ack outcome was not confirmed"
        );
    }

    let mut still_ready = next(2, &[pin], vec![]);
    still_ready.ack = Ok(ack("next", "ready"));
    run(&install, &still_ready, "2").await.unwrap();
    let applied = install.applied.get();
    assert!(applied.packages.contains_key(ROOT));
    run(&install, &still_ready, "2").await.unwrap();
    assert_eq!(still_ready.methods(), [INSTALL, ACK, INSTALL]);
    assert!(Arc::ptr_eq(&applied, &install.applied.get()));
    assert_no_pending(&home);
}

#[tokio::test]
async fn restart_preserves_pending_and_applied_copies_then_recovers_ack_from_active() {
    let home = Home::new();
    let install = home.load();
    let (root, old_pin) = packages(ROOT, "1.0.0", "same", true);
    run(
        &install,
        &active(1, "old", std::slice::from_ref(&old_pin), vec![root]),
        "1",
    )
    .await
    .unwrap();
    let (replacement, new_pin) = packages(ROOT, "2.0.0", "same", true);
    let mut lost = next(2, std::slice::from_ref(&new_pin), vec![replacement]);
    lost.generation["active"] = generation("old", "active", std::slice::from_ref(&old_pin));
    lost.ack = Err(CallError::Transport);
    run(&install, &lost, "2").await.unwrap_err();
    let (_, pending) = home.records().load().unwrap();
    assert_eq!(pending.unwrap().effects.update, [ROOT]);
    assert_eq!(
        install.applied.get().packages[ROOT].copy.pin.version,
        "1.0.0"
    );

    let orphan = home.file("packages").join("d".repeat(64));
    fs::create_dir(&orphan).unwrap();
    drop(install);
    let restored = home.load();
    assert!(!orphan.exists());
    assert!(home.copy(&old_pin).exists() && home.copy(&new_pin).exists());
    let remote_active = active(3, "next", &[new_pin], vec![]);
    run(&restored, &remote_active, "3").await.unwrap();
    assert_eq!(remote_active.methods(), [INSTALL]);
    assert_eq!(restored.copies.prefetched_reads.load(Relaxed), 0);
    assert_eq!(
        restored.applied.get().packages[ROOT].copy.pin.version,
        "2.0.0"
    );
    assert_eq!(restored.applied.get().revision, 3);
    assert_no_pending(&home);
}

#[tokio::test]
async fn lost_ack_is_retried_if_still_ready_and_discarded_if_the_target_disappeared() {
    for retry in [true, false] {
        let home = Home::new();
        let install = home.load();
        let (root, pin) = packages(ROOT, "1.0.0", "a", true);
        let mut lost = next(2, std::slice::from_ref(&pin), vec![root]);
        lost.ack = Err(CallError::Transport);
        run(&install, &lost, "2").await.unwrap_err();
        assert!(home.file(PENDING_FILE).exists());
        let restarted = home.load();
        if retry {
            let ready = next(2, &[pin], vec![]);
            run(&restarted, &ready, "2").await.unwrap();
            assert_eq!(ready.methods(), [INSTALL, ACK]);
            assert_eq!(restarted.copies.prefetched_reads.load(Relaxed), 0);
            assert!(restarted.applied.get().packages.contains_key(ROOT));
        } else {
            let vanished = Route::new(view(3, Value::Null, vec![], &[pin]), vec![]);
            run(&restarted, &vanished, "3").await.unwrap();
            assert_eq!(vanished.methods(), [INSTALL]);
            assert!(restarted.applied.get().packages.is_empty());
        }
        assert_no_pending(&home);
    }
}

#[tokio::test]
async fn unreadable_pending_record_prevents_startup_from_assuming_no_copy_references() {
    let home = Home::new();
    let install = home.load();
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    let mut lost = next(2, std::slice::from_ref(&pin), vec![root]);
    lost.ack = Err(CallError::Transport);
    run(&install, &lost, "2").await.unwrap_err();
    drop(install);
    fs::write(home.file(PENDING_FILE), b"not a record").unwrap();
    assert!(home.try_load().is_err());
    assert!(home.copy(&pin).exists());
}

#[tokio::test]
async fn failed_applied_write_retries_without_another_ack() {
    let home = Home::new();
    let install = home.load();
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    let mut ready = next(2, std::slice::from_ref(&pin), vec![root]);
    let applied_path = home.file(APPLIED_FILE);
    let obstacle = applied_path.clone();
    ready.before_ack = Some(Arc::new(move || fs::create_dir(&obstacle).unwrap()));

    catalog_io!(async {
        let (send_failure, mut failures) = tokio::sync::mpsc::unbounded_channel();
        let reconcile =
            commit::APPLIED_WRITE_FAILURE.scope(Some(send_failure), run(&install, &ready, "2"));
        tokio::pin!(reconcile);
        let failure = tokio::select! {
            biased;
            failure = failures.recv() => failure.expect("applied-write observer closed"),
            result = &mut reconcile => panic!("reconcile finished before the applied write failed: {result:?}"),
        };

        assert_eq!(failure, Failure::new(Some("next"), UNAVAILABLE));
        assert_eq!(ready.methods().last(), Some(&ACK));
        assert!(install.committing.load(Acquire));
        assert!(install.applied.get().packages.is_empty());
        assert!(applied_path.is_dir());
        let pending: Value =
            serde_json::from_slice(&fs::read(home.file(PENDING_FILE)).unwrap()).unwrap();
        assert_eq!(pending["record"]["target"]["generation_id"], "next");
        assert!(pending["record"]["committing"].is_object());

        fs::remove_dir(&applied_path).unwrap();
        reconcile.await.unwrap();
    })
    .await;
    assert_eq!(
        ready
            .methods()
            .iter()
            .filter(|&&method| method == ACK)
            .count(),
        1
    );
    let restarted = home.load();
    let now_active = active(2, "next", &[pin], vec![]);
    catalog_io!(run(&restarted, &now_active, "2"))
        .await
        .unwrap();
    assert_eq!(now_active.methods(), [INSTALL]);
    assert_eq!(restarted.copies.prefetched_reads.load(Relaxed), 0);
    assert!(restarted.applied.get().packages.contains_key(ROOT));
    assert_no_pending(&home);
}

#[tokio::test]
async fn revoked_mark_survives_blocked_replacement_and_locked_only_restart() {
    let home = Home::new();
    let install = home.load();
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    run(
        &install,
        &active(1, "old", std::slice::from_ref(&pin), vec![root]),
        "1",
    )
    .await
    .unwrap();
    let mut degraded = generation("old", "degraded", std::slice::from_ref(&pin));
    degraded["pinned_status"] = json!([{"state":"revoked","name":ROOT,"version":"1.0.0"}]);
    let mut reply = next(1, &[], vec![]);
    reply.generation["active"] = degraded;
    reply.ack = Err(CallError::Refused(BLOCKED.into(), None));
    assert_eq!(
        run(&install, &reply, "status").await.unwrap_err().code,
        BLOCKED
    );
    assert!(install.applied.get().packages[ROOT].revoked);
    assert!(home.copy(&pin).exists());
    assert_no_pending(&home);
    let locked = Route::new(view(2, Value::Null, vec![], &[pin]), vec![]);
    run(&install, &locked, "locked").await.unwrap();
    assert!(home.load().applied.get().packages[ROOT].revoked);
}

#[tokio::test]
async fn locked_only_retains_exact_incarnations_and_records_pending_error() {
    let home = Home::new();
    let install = home.load();
    let (root, old_root) = packages(ROOT, "1.0.0", "a", true);
    let (dep, old_dep) = packages(DEP, "2.0.0", "b", false);
    run(
        &install,
        &active(
            1,
            "old",
            &[old_root.clone(), old_dep.clone()],
            vec![root, dep],
        ),
        "1",
    )
    .await
    .unwrap();
    let mut new_root = old_root;
    new_root["incarnation"] = json!("reinstalled");
    let mut lock = view(2, Value::Null, vec![], &[new_root, old_dep]);
    lock["pending_error"] = json!({"code":"publisher_trust_required"});
    let locked = Route::new(lock, vec![]);
    let failures = FAILED_COUNT.load(Relaxed);
    run(&install, &locked, "2").await.unwrap();
    assert!(FAILED_COUNT.load(Relaxed) > failures);
    assert_eq!(locked.methods(), [INSTALL]);
    assert_eq!(install.applied.get().revision, 2);
    assert!(install.applied.get().packages[ROOT].unlocked);
    tokio::time::pause();
    tokio::time::advance(LEGACY_REMOVAL_GRACE).await;
    tokio::time::resume();
    run(&install, &locked, "2").await.unwrap();
    assert_eq!(
        install.applied.get().packages.keys().collect::<Vec<_>>(),
        &[DEP]
    );
    assert_no_pending(&home);
}

#[tokio::test]
async fn identical_bytes_in_a_new_incarnation_stage_a_removal_not_an_update() {
    let home = Home::new();
    let install = home.load();
    let (root, old_pin) = packages(ROOT, "1.0.0", "old", true);
    run(
        &install,
        &active(1, "old", std::slice::from_ref(&old_pin), vec![root]),
        "1",
    )
    .await
    .unwrap();
    let mut new_pin = old_pin.clone();
    new_pin["incarnation"] = json!("new");
    let mut ready = next(2, &[new_pin], vec![]);
    let path = home.path.clone();
    ready.before_ack = Some(Arc::new(move || {
        let (applied, pending) = Records::at_data_home(&path, resolve::platform())
            .load()
            .unwrap();
        assert_eq!(applied.packages[ROOT].incarnation, "old");
        let pending = pending.unwrap();
        assert_eq!(pending.target.packages[ROOT].incarnation, "new");
        assert_eq!(pending.effects.remove, [ROOT]);
        assert!(pending.effects.update.is_empty());
    }));
    run(&install, &ready, "2").await.unwrap();
    assert_eq!(ready.methods(), [INSTALL, ACK]);
    assert_eq!(install.applied.get().packages[ROOT].incarnation, "new");
    assert!(home.copy(&old_pin).exists());
}

#[tokio::test]
async fn published_snapshot_reader_does_not_hold_a_guard_after_cloning() {
    let home = Home::new();
    let install = home.load();
    let old = install.applied.get();
    let (root, pin) = packages(ROOT, "1.0.0", "a", true);
    run(&install, &active(1, "new", &[pin], vec![root]), "1")
        .await
        .unwrap();
    assert!(old.packages.is_empty());
    assert!(install.applied.get().packages.contains_key(ROOT));
    let source = include_str!("snapshot.rs");
    assert_eq!(
        source.matches(".read()").count(),
        1,
        "read only through PublishedSnapshot::get"
    );
}
