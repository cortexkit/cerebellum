use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{json, Value};
use tokio::{sync::mpsc, task::JoinHandle, time::timeout};

use crate::ability_catalog::{
    marker_watch::test_bus::{Driver, FakeBus},
    module_load::TEST_COMPILE_SLOT,
    reader::{CallError, CatalogOpener, CatalogReadReply, CatalogReadRoute, OpenedRoute},
    reconcile::{
        tests::{
            active, calendar_fixture, copy_store,
            fixture_io::catalog_io,
            generation,
            grant_effects::{row, seed},
            grant_store, publish_fixture, reports_queued, run, view, Changes, Home, Installation,
            Route, ACK, DEP, INSTALL, ROOT,
        },
        CatalogIdentity,
    },
    Consumer,
};

type Loaded = Installation<Changes>;

const SYNC: &str = "catalog.use_sync";
const SET: &str = "catalog.use_set";
const CLEAR: &str = "catalog.use_clear";
const WAIT: Duration = Duration::from_secs(3);
const MISSING: &str = "agent_ffffffffffffffff";

type Use = (String, String, String);

#[derive(Clone)]
struct Peer {
    index: Arc<Mutex<BTreeSet<Use>>>,
    route: Route,
    generation: Arc<Mutex<Value>>,
    faults: Arc<Mutex<BTreeMap<&'static str, Fault>>>,
    sent: mpsc::UnboundedSender<(&'static str, Value)>,
}

enum Fault {
    Unreachable,
    LostReply,
    Block(Arc<tokio::sync::Notify>),
    HoldReply(Arc<tokio::sync::Notify>),
}

impl CatalogOpener for Peer {
    fn open(&self) -> OpenedRoute<'_> {
        Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn CatalogReadRoute>) })
    }
}

impl CatalogReadRoute for Peer {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        match method {
            INSTALL => Box::pin(async { Ok(self.generation.lock().unwrap().clone()) }),
            SET | CLEAR | SYNC => Box::pin(async move {
                let fault = self.faults.lock().unwrap().remove(method);
                if matches!(fault, Some(Fault::Unreachable | Fault::Block(_))) {
                    self.sent.send((method, params)).unwrap();
                    if let Some(Fault::Block(release)) = fault {
                        release.notified().await;
                    }
                    return Err(CallError::Transport);
                }
                let outcome = self.report(method, &params);
                self.sent.send((method, params)).unwrap();
                match fault {
                    Some(Fault::LostReply) => Err(CallError::Transport),
                    Some(Fault::HoldReply(release)) => {
                        release.notified().await;
                        outcome
                    }
                    _ => outcome,
                }
            }),
            _ => self.route.call(method, params),
        }
    }
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap()
}

fn fields(value: &Value) -> Use {
    assert_eq!(value["user"]["kind"], "agent");
    (
        field(value, "package").into(),
        field(value, "incarnation").into(),
        field(&value["user"], "id").into(),
    )
}

impl Peer {
    fn report(&self, method: &str, params: &Value) -> Result<Value, CallError> {
        assert_eq!(params["owner"], "cerebellum");
        assert!(params.get("detach").is_none());
        assert!(params["request_key"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));
        let locked = self.generation.lock().unwrap()["locked"].clone();
        let locked: BTreeMap<_, _> = locked
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (field(entry, "name"), field(entry, "incarnation")))
            .collect();
        let (seen, users, uses) = if method == SYNC {
            let seen = params["seen"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| (field(entry, "package"), field(entry, "incarnation")))
                .collect::<BTreeMap<_, _>>();
            let users = params["users"]
                .as_array()
                .unwrap()
                .iter()
                .map(|user| {
                    assert_eq!(user["kind"], "agent");
                    field(user, "id")
                })
                .collect::<BTreeSet<_>>();
            let uses: BTreeSet<_> = params["uses"]
                .as_array()
                .unwrap()
                .iter()
                .map(fields)
                .collect();
            assert!(params["uses"].as_array().unwrap().len() <= 256);
            for (package, incarnation, user) in &uses {
                assert!(users.contains(user.as_str()));
                assert_eq!(seen.get(package.as_str()), Some(&incarnation.as_str()));
            }
            (seen, users, uses)
        } else {
            let row = fields(params);
            let seen = [(field(params, "package"), field(params, "incarnation"))].into();
            let users = [field(&params["user"], "id")].into();
            (
                seen,
                users,
                if method == SET {
                    [row].into()
                } else {
                    BTreeSet::new()
                },
            )
        };
        if users.contains(MISSING) {
            return Err(CallError::Refused(
                "user_not_found".into(),
                Some(json!({"users":[{"kind":"agent","id":MISSING}]})),
            ));
        }
        let stale: Vec<_> = seen
            .iter()
            .filter_map(|(&package, &incarnation)| {
                let current = locked.get(package)?;
                (*current != incarnation).then(|| json!({"package":package,"incarnation":current}))
            })
            .collect();
        if !stale.is_empty() {
            return Err(CallError::Refused(
                "use_stale".into(),
                Some(json!({"packages":stale})),
            ));
        }
        let mut index = self.index.lock().unwrap();
        if method != SET {
            index.retain(|entry @ (package, incarnation, user)| {
                !users.contains(user.as_str())
                    || (seen.get(package.as_str()) != Some(&incarnation.as_str())
                        && locked.contains_key(package.as_str()))
                    || uses.contains(entry)
            });
        }
        index.extend(uses);
        Ok(json!({"generation":42,"incarnation":"process-nonce","noop":false}))
    }
}

struct Rig {
    home: Home,
    install: Loaded,
    peer: Peer,
    sent: mpsc::UnboundedReceiver<(&'static str, Value)>,
}

impl Rig {
    fn new(second: bool, persistent: bool) -> Self {
        Self::with_ack_failure(second, persistent, None)
    }

    fn with_ack_failure(second: bool, persistent: bool, ack: Option<CallError>) -> Self {
        let home = Home::new();
        let (root, root_pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
        let (mut bytes, mut pins) = (vec![root], vec![root_pin]);
        if second {
            let (dep, dep_pin) =
                publish_fixture(calendar_fixture(), DEP, "1.0.0", "dep-inc", false);
            bytes.push(dep);
            pins.push(dep_pin);
        }
        let mut route = active(1, "old", &pins, bytes);
        if let Some(error) = ack {
            route.ack = Err(error);
        }
        let (send, sent) = mpsc::unbounded_channel();
        let peer = Peer {
            index: Arc::default(),
            generation: Arc::new(Mutex::new(route.generation.clone())),
            route,
            faults: Arc::default(),
            sent: send,
        };
        let opener = Arc::new(peer.clone());
        let install = if persistent {
            home.try_load_with_opener(crate::ability::platform(), opener)
                .unwrap()
        } else {
            home.load_in_memory_with_opener(opener)
        };
        Self {
            home,
            install,
            peer,
            sent,
        }
    }

    async fn apply(&self) {
        run(&self.install, &self.peer.route, "old").await.unwrap();
    }

    fn watch(&self) -> (JoinHandle<()>, Driver) {
        let (watch, driver) = self.watching();
        (tokio::spawn(watch), driver)
    }

    async fn start_isolated_watch(&self, phase: &str) -> (JoinHandle<()>, Driver) {
        let (watch, mut bus) = self.watching();
        // Spawned tasks do not inherit the fixture's task-local compile slot.
        let slot = TEST_COMPILE_SLOT.with(|slot| *slot);
        let task = tokio::spawn(TEST_COMPILE_SLOT.scope(slot, watch));
        wait_for_watch_attempt(&mut bus, phase).await;
        assert!(
            self.install.installed(ROOT),
            "{phase}: fixture is not installed"
        );
        (task, bus)
    }

    fn watching(&self) -> (impl Future<Output = ()> + Send + 'static, Driver) {
        let (bus, driver) = FakeBus::new(true);
        let consumer = Consumer {
            opener: Arc::new(self.peer.clone()),
            copies: Some(copy_store(&self.install)),
            installations: Some(self.install.install.clone()),
            triggers: Arc::default(),
        };
        (async move { bus.run(&consumer).await }, driver)
    }

    fn on(&self, package: &str, user: &str) {
        let _commit = self.install.serving().unwrap();
        let applied = self.install.applied_snapshot();
        let entry = &applied.packages[package];
        let applied_identity = CatalogIdentity {
            name: entry.copy.pin.name.clone(),
            version: entry.copy.pin.version.clone(),
            incarnation: entry.incarnation.clone(),
        };
        let selected = self.install.select(package);
        let identity = if cfg!(ability_package_host_reviewed) {
            let selected = selected.as_ref().unwrap().as_ref().unwrap();
            assert_eq!(selected.identity, applied_identity);
            &selected.identity
        } else {
            let Err(refusal) = &selected else {
                panic!("a build without host review must refuse installed ability selection");
            };
            assert_eq!(refusal.code(), "ability_host_unavailable");
            // A disabled host still reports grants left by an earlier enabled build.
            &applied_identity
        };
        let mut row = row(&self.install, user).0;
        row.ability = package.into();
        seed(&self.install, row);
        self.install.granted(user, identity).unwrap();
    }

    fn off(&self, user: &str) {
        let _commit = self.install.serving().unwrap();
        grant_store(&self.install)
            .revoke(user, ROOT)
            .unwrap()
            .unwrap();
        self.install.revoked(user, ROOT).unwrap();
    }

    fn fault(&self, method: &'static str, fault: Fault) {
        self.peer.faults.lock().unwrap().insert(method, fault);
    }

    async fn report(&mut self, method: &str) -> Value {
        self.report_in_phase(method, "reporting uses").await
    }

    async fn report_in_phase(&mut self, method: &str, phase: &str) -> Value {
        let (actual, params) = timeout(WAIT, self.sent.recv())
            .await
            .unwrap_or_else(|_| panic!("{phase}: expected {method}, but watch sent no report"))
            .unwrap();
        assert_eq!(actual, method, "{phase}: {params}");
        params
    }

    async fn no_report(&mut self) {
        assert!(timeout(Duration::from_millis(50), self.sent.recv())
            .await
            .is_err());
    }

    fn index(&self) -> BTreeSet<Use> {
        self.peer.index.lock().unwrap().clone()
    }
}

fn user(n: usize) -> String {
    format!("agent_{n:016x}")
}

async fn stop(task: JoinHandle<()>) {
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

async fn wait_for_watch_attempt(bus: &mut Driver, phase: &str) {
    let attempt = timeout(crate::test_support::HANG_GUARD, bus.opened.recv())
        .await
        .unwrap_or_else(|_| panic!("{phase}: watch did not attempt the marker subscription"))
        .unwrap_or_else(|| panic!("{phase}: watch closed before the marker subscription"));
    assert!(attempt.is_none(), "the fake marker subscription is refused");
}

#[tokio::test]
async fn last_clear_failure_converges_on_reconnect() {
    catalog_io!(last_clear_failure_converges()).await;
}

async fn last_clear_failure_converges() {
    let mut rig = Rig::new(false, true);
    let (task, mut bus) = rig.start_isolated_watch("initial connection").await;
    rig.report(SYNC).await;
    let agent = user(1);
    rig.on(ROOT, &agent);
    let set = rig.report(SET).await;
    assert_eq!(fields(&set), (ROOT.into(), "inc".into(), agent.clone()));
    assert_eq!(rig.index().len(), 1);
    rig.fault(CLEAR, Fault::Unreachable);
    rig.off(&agent);
    let clear = rig.report(CLEAR).await;
    assert_eq!(fields(&clear), fields(&set));
    assert_ne!(clear["request_key"], set["request_key"]);
    assert_eq!(rig.index().len(), 1);
    rig.no_report().await;
    bus.replacements.send(1).unwrap();
    wait_for_watch_attempt(&mut bus, "after connection replacement").await;
    let sync = rig.report(SYNC).await;
    assert_eq!(sync["users"], json!([{"kind":"agent","id":agent}]));
    assert_eq!(sync["uses"], json!([]));
    assert!(rig.index().is_empty());
    stop(task).await;
}

#[tokio::test]
async fn lost_set_reply_then_offline_turn_off_and_restart_clears_index() {
    catalog_io!(lost_set_reply_and_restart()).await;
}

async fn lost_set_reply_and_restart() {
    let mut rig = Rig::new(false, true);
    let (task, _bus) = rig.start_isolated_watch("initial connection").await;
    rig.report(SYNC).await;
    let agent = user(1);
    rig.fault(SET, Fault::LostReply);
    rig.on(ROOT, &agent);
    rig.report(SET).await;
    assert_eq!(rig.index().len(), 1);
    rig.fault(SYNC, Fault::Unreachable);
    rig.off(&agent);
    rig.report(SYNC).await;
    assert_eq!(rig.index().len(), 1);
    stop(task).await;
    rig.install = rig
        .home
        .try_load_with_opener(crate::ability::platform(), Arc::new(rig.peer.clone()))
        .unwrap();
    let (task, _bus) = rig.start_isolated_watch("after restart").await;
    let sync = rig.report(SYNC).await;
    assert_eq!(sync["users"], json!([{"kind":"agent","id":agent}]));
    assert_eq!(sync["uses"], json!([]));
    assert!(rig.index().is_empty());
    stop(task).await;
}

#[tokio::test(start_paused = true)]
async fn saturated_queue_drops_superseded_deltas_on_reconnect() {
    static COMPILE_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

    let mut rig = Rig::new(false, false);
    let (watch, mut bus) = rig.watching();
    // A paused clock can expire the refresh while a test on another runtime
    // holds the shared compile slot. Give this watch its own slot.
    let task = tokio::spawn(TEST_COMPILE_SLOT.scope(&COMPILE_SLOT, watch));
    // The marker subscription is attempted after the installation read, so the
    // short report guard does not also have to cover reconciliation.
    wait_for_watch_attempt(&mut bus, "initial connection").await;
    assert!(
        rig.install.installed(ROOT),
        "startup refresh did not install the reporting fixture"
    );
    rig.report(SYNC).await;
    let release = Arc::new(tokio::sync::Notify::new());
    rig.fault(SET, Fault::Block(release.clone()));
    let toggled = user(1);
    rig.on(ROOT, &toggled);
    rig.report(SET).await;
    for _ in 0..135 {
        rig.off(&toggled);
        rig.on(ROOT, &toggled);
    }
    rig.off(&toggled);
    let survivor = user(2);
    rig.on(ROOT, &survivor);
    assert_eq!(reports_queued(&rig.install), 256);
    let sync_reply = Arc::new(tokio::sync::Notify::new());
    rig.fault(SYNC, Fault::HoldReply(sync_reply.clone()));
    bus.replacements.send(1).unwrap();
    release.notify_one();
    wait_for_watch_attempt(&mut bus, "after connection replacement").await;
    rig.report(SYNC).await;
    let after_sync = user(3);
    rig.on(ROOT, &after_sync);
    sync_reply.notify_one();
    let set = rig.report(SET).await;
    assert_eq!(
        fields(&set),
        (ROOT.into(), "inc".into(), after_sync.clone())
    );
    rig.no_report().await;
    assert_eq!(
        rig.index(),
        [survivor, after_sync]
            .map(|agent| (ROOT.into(), "inc".into(), agent))
            .into()
    );
    stop(task).await;
}

#[tokio::test]
async fn sync_over_limit_splits_by_package_or_disjoint_users() {
    for two_packages in [true, false] {
        let mut rig = Rig::new(two_packages, false);
        rig.apply().await;
        let mut expected = BTreeSet::new();
        for n in 0..257 {
            let (package, inc) = if two_packages && n == 256 {
                (DEP, "dep-inc")
            } else {
                (ROOT, "inc")
            };
            rig.on(package, &user(n));
            expected.insert((package.into(), inc.into(), user(n)));
        }
        let (task, _bus) = rig.watch();
        let a = rig.report(SYNC).await;
        let b = rig.report(SYNC).await;
        assert_ne!(a["request_key"], b["request_key"]);
        assert_eq!(a["seen"].as_array().unwrap().len(), 1);
        assert_eq!(b["seen"].as_array().unwrap().len(), 1);
        if two_packages {
            assert_ne!(a["seen"], b["seen"]);
        } else {
            assert_eq!(a["seen"], b["seen"]);
            let users = b["users"].as_array().unwrap();
            assert!(a["users"]
                .as_array()
                .unwrap()
                .iter()
                .all(|u| !users.contains(u)));
        }
        rig.no_report().await;
        assert_eq!(rig.index(), expected);
        stop(task).await;
    }
}

#[tokio::test]
async fn missing_user_is_dropped_and_live_users_converge_without_reconnect() {
    let mut rig = Rig::new(false, true);
    rig.apply().await;
    rig.on(ROOT, MISSING);
    rig.on(ROOT, &user(1));
    let (task, _bus) = rig.watch();
    let rejected = rig.report(SYNC).await;
    let rebuilt = rig.report(SYNC).await;
    assert_eq!(rejected["users"].as_array().unwrap().len(), 2);
    assert_eq!(rebuilt["users"], json!([{"kind":"agent","id":user(1)}]));
    assert_ne!(rejected["request_key"], rebuilt["request_key"]);
    rig.no_report().await;
    rig.on(ROOT, &user(2));
    rig.report(SET).await;
    rig.no_report().await;
    assert_eq!(
        rig.index(),
        [1, 2].map(|n| (ROOT.into(), "inc".into(), user(n))).into()
    );
    stop(task).await;
}

#[tokio::test(start_paused = true)]
async fn stale_clear_does_not_report_blocked_ready_reinstall() {
    static BUSY_COMPILE_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

    let mut rig = Rig::with_ack_failure(
        false,
        true,
        Some(CallError::Refused("activation_blocked".into(), None)),
    );
    // Model another compile holding the slot past the short report deadline,
    // without depending on work or timing in another test.
    let busy = BUSY_COMPILE_SLOT.try_acquire().unwrap();
    let (watch, mut bus) = rig.watching();
    let task = tokio::spawn(TEST_COMPILE_SLOT.scope(&BUSY_COMPILE_SLOT, watch));
    let release = tokio::spawn(async move {
        tokio::time::sleep(2 * WAIT).await;
        drop(busy);
    });
    // The marker subscription follows the refresh, so the report wait only
    // measures reporting, not the cold installation.
    wait_for_watch_attempt(&mut bus, "initial connection").await;
    assert!(
        rig.install.installed(ROOT),
        "startup refresh did not install the reporting fixture"
    );
    rig.report_in_phase(SYNC, "initial connection").await;
    release.await.unwrap();
    tokio::time::resume();
    let agent = user(1);
    rig.on(ROOT, &agent);
    rig.report(SET).await;
    let mut replacement = rig.peer.route.generation["active"]["closure"][0].clone();
    replacement["incarnation"] = json!("reinstalled");
    *rig.peer.generation.lock().unwrap() = view(
        2,
        rig.peer.route.generation["active"].clone(),
        vec![generation("next", "ready", &[replacement.clone()])],
        &[replacement],
    );
    rig.off(&agent);
    let clear = rig.report(CLEAR).await;
    assert_eq!(clear["incarnation"], "inc");
    rig.no_report().await;
    assert_eq!(
        rig.peer
            .route
            .methods()
            .iter()
            .filter(|&&m| m == ACK)
            .count(),
        1
    );
    assert_eq!(
        rig.install.applied_snapshot().packages[ROOT].incarnation,
        "inc"
    );
    bus.replacements.send(1).unwrap();
    let sync = rig
        .report_in_phase(SYNC, "after connection replacement")
        .await;
    assert_eq!(sync["seen"], json!([]));
    assert_eq!(sync["uses"], json!([]));
    rig.no_report().await;
    stop(task).await;
}
