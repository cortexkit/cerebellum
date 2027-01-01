use std::{
    future::{pending, Future},
    sync::{atomic::Ordering::Relaxed, Arc, Mutex},
    time::Duration,
};

use cerebellum_permissions::ability_catalog::test_packages::Fixture;
use serde_json::{json, Map, Value};
use tokio::{
    sync::{mpsc, oneshot, Mutex as AsyncMutex, Notify, Semaphore},
    time::Instant,
};

use super::{
    calls::{reply, settings, tool_facts},
    pin_status::assert_offline_refusal,
    Home, Loaded,
};
use cerebellum::for_tests::{
    abilities::{self, catalog as check_tests},
    route_terminal,
};
use cerebellum::{AcceptedBindFacts, HealthState, Planes, TerminalArbiter};
use cerebellum_ability_service::ability_catalog::{
    reader::{CallError, CatalogOpener, CatalogReadReply, CatalogReadRoute, OpenedRoute},
    reconcile::tests::{
        active, assert_no_pending, calendar_fixture, capture_failures, copy_store, failure_code,
        generation,
        grant_effects::{row, seed},
        grant_store, next, publish_fixture, recorded_failure_codes, recorded_failure_count,
        reports_queued, untimed_deadline, view, Route, ACK, INSTALL, ROOT,
    },
    Consumer, PREFETCH, SERVICE,
};
use cerebellum_ability_service::for_tests::catalog::watch_bus::{
    isolate_watch_refusal, Delivery, Driver, FakeBus,
};
use cerebellum_core::call_context::{CALL_DEADLINE, ROUTE_GUARD};
use subc_protocol::{Frame, FrameType};

const AGENT: &str = "agent";
const INSTALL_KEY: &str = "catalog.install";
const STATUS_KEY: &str = "catalog.status";
const WAIT: Duration = Duration::from_secs(8);
const DEADLINE: &str = "action_deadline_exceeded";

#[derive(Clone)]
enum Read {
    Reply(Value),
    Fail,
    Hold(Arc<Notify>, Value),
    Stall,
}

#[derive(Clone)]
struct Script {
    live: Arc<Mutex<Read>>,
    started: mpsc::UnboundedSender<()>,
    stale_ack: Arc<Mutex<Option<StaleAck>>>,
    fail_next: Arc<Mutex<Option<CatalogFault>>>,
    route: Route,
}

struct StaleAck {
    code: &'static str,
    reply_at: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FailurePoint {
    Open,
    Read,
}

struct CatalogFault {
    point: FailurePoint,
    observed: oneshot::Sender<()>,
}

impl Script {
    fn fail_once(&self, point: FailurePoint) -> bool {
        let mut fault = self.fail_next.lock().unwrap();
        if fault.as_ref().is_some_and(|fault| fault.point == point) {
            let _ = fault.take().unwrap().observed.send(());
            return true;
        }
        false
    }
}

impl CatalogOpener for Script {
    fn open(&self) -> OpenedRoute<'_> {
        if self.fail_once(FailurePoint::Open) {
            return Box::pin(async { Err(CallError::Transport) });
        }
        Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn CatalogReadRoute>) })
    }
}

impl CatalogReadRoute for Script {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        if matches!(
            method,
            "catalog.use_set" | "catalog.use_clear" | "catalog.use_sync"
        ) {
            return Box::pin(async {
                Ok(json!({"generation": 1, "incarnation": "nonce", "noop": false}))
            });
        }
        if method == ACK {
            if let Some(StaleAck { code, reply_at }) = self.stale_ack.lock().unwrap().take() {
                self.route.calls.lock().unwrap().push((method, params));
                *self.live.lock().unwrap() = Read::Reply(self.route.generation.clone());
                return Box::pin(async move {
                    if let Some(at) = reply_at {
                        tokio::time::sleep_until(at).await;
                    }
                    Err(CallError::Refused(code.into(), None))
                });
            }
        }
        if method != INSTALL {
            return self.route.call(method, params);
        }
        assert_eq!(params, json!({}));
        self.route.calls.lock().unwrap().push((method, params));
        if self.fail_once(FailurePoint::Read) {
            return Box::pin(async { Err(CallError::Transport) });
        }
        let read = self.live.lock().unwrap().clone();
        let _ = self.started.send(());
        Box::pin(async move {
            match read {
                Read::Reply(value) => Ok(value),
                Read::Fail => Err(CallError::Transport),
                Read::Hold(release, value) => {
                    release.notified().await;
                    Ok(value)
                }
                Read::Stall => pending().await,
            }
        })
    }
}

struct Rig {
    _home: Home,
    install: Loaded,
    consumer: Arc<Consumer>,
    planes: Planes,
    script: Script,
    read_started: AsyncMutex<mpsc::UnboundedReceiver<()>>,
    pin: Value,
}

impl Rig {
    fn new() -> Self {
        Self::with_fixture(calendar_fixture())
    }

    fn with_fixture(fixture: Fixture) -> Self {
        let home = Home::new();
        let (bytes, pin) = publish_fixture(fixture, ROOT, "1.0.0", "inc", true);
        let (started, read_started) = mpsc::unbounded_channel();
        let script = Script {
            live: Arc::new(Mutex::new(Read::Reply(view(0, Value::Null, vec![], &[])))),
            started,
            stale_ack: Default::default(),
            fail_next: Default::default(),
            route: next(1, std::slice::from_ref(&pin), vec![bytes]),
        };
        let opener = Arc::new(script.clone());
        let install = home
            .try_load_with_opener(
                cerebellum_ability_service::ability::platform(),
                opener.clone(),
            )
            .unwrap();
        let consumer = Arc::new(
            cerebellum_ability_service::for_tests::catalog::consumer_with(
                opener,
                Some(copy_store(&install)),
                Some(Arc::clone(&install)),
                Arc::default(),
            ),
        );
        let mut planes =
            cerebellum::for_tests::abilities::isolated_test_planes(&Arc::new(HealthState::new()));
        cerebellum::for_tests::abilities::install_catalog(&mut planes, consumer.clone());
        let abilities = abilities::abilities_mut(&mut planes);
        abilities.ability_grants = Some(grant_store(&install).clone());
        abilities.abilities =
            Arc::new(cerebellum_ability_service::for_tests::ability::stores::fake_calendar_plane());
        Self {
            _home: home,
            install,
            consumer,
            planes,
            script,
            read_started: AsyncMutex::new(read_started),
            pin,
        }
    }

    /// Open the saved installation again. A grant store only accepts the
    /// reconciler that was opened with it, so both are replaced together.
    #[cfg(ability_package_host_reviewed)]
    fn reopen(&mut self) {
        let opener = Arc::new(self.script.clone());
        self.install = self
            ._home
            .try_load_with_opener(
                cerebellum_ability_service::ability::platform(),
                opener.clone(),
            )
            .unwrap();
        self.consumer = Arc::new(
            cerebellum_ability_service::for_tests::catalog::consumer_with(
                opener,
                Some(copy_store(&self.install)),
                Some(Arc::clone(&self.install)),
                cerebellum_ability_service::for_tests::catalog::trigger_handle(&self.consumer),
            ),
        );
        cerebellum::for_tests::abilities::install_catalog(&mut self.planes, self.consumer.clone());
        cerebellum::for_tests::abilities::abilities_mut(&mut self.planes).ability_grants =
            Some(grant_store(&self.install).clone());
    }

    fn read(&self, read: Read) {
        *self.script.live.lock().unwrap() = read;
    }

    fn ready(&self) {
        self.read(Read::Reply(self.script.route.generation.clone()));
    }

    fn methods(&self, method: &str) -> usize {
        self.script
            .route
            .methods()
            .iter()
            .filter(|&&m| m == method)
            .count()
    }

    async fn flow(&self) -> Value {
        let frame = use_frame();
        let terminal = route_terminal(frame.clone());
        let value = self.use_ability(frame, terminal.clone(), true).await;
        assert_eq!(
            abilities::guest_started(&terminal),
            value.get("result").is_some()
        );
        value
    }

    async fn list(&self) -> Value {
        reply(
            &settings(
                &self.planes,
                "ability_access.list",
                json!({"agent_id":AGENT}),
            )
            .await,
        )
    }

    async fn saw_read(&self) {
        self.read_started.lock().await.recv().await.unwrap();
    }

    async fn use_ability(&self, frame: Frame, terminal: Arc<TerminalArbiter>, flow: bool) -> Value {
        self.use_named(frame, terminal, flow, ROOT, "sample.read")
            .await
    }

    async fn use_named(
        &self,
        frame: Frame,
        terminal: Arc<TerminalArbiter>,
        flow: bool,
        name: &str,
        action: &str,
    ) -> Value {
        let mut facts = tool_facts(flow);
        facts.scope.as_mut().unwrap().attributes.delegates = !flow;
        abilities::routes(&self.planes).insert(
            frame.header.channel,
            frame.header.epoch,
            facts.clone(),
        );
        let (writer, mut outgoing) = mpsc::channel(8);
        let args = json!({"ability":name,"action":action,"input":{}});
        let end = Instant::now() + Duration::from_secs(2);
        CALL_DEADLINE
            .scope(
                end,
                ROUTE_GUARD.scope(
                    Arc::new(abilities::health(&self.planes).enter_request()),
                    cerebellum::for_tests::with_terminal(
                        terminal,
                        cerebellum::for_tests::abilities::handle_ability(
                            &frame,
                            &writer,
                            &facts,
                            &self.planes,
                            Some(&args),
                            Default::default(),
                        ),
                    ),
                ),
            )
            .await
            .unwrap();
        assert!(Instant::now() < end, "ability_use exceeded its deadline");
        reply(&outgoing.try_recv().unwrap())
    }

    async fn list_with_short_deadline(&self) -> Value {
        use subc_protocol::{peer::OperatorApp, BindIdentity, Principal, RouteTarget};
        let mut facts = AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "catalog"),
            Some(Principal::Direct),
            None,
            None,
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
        );
        facts.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
        let frame = Frame::build(
            FrameType::Request,
            cerebellum::control_flags(),
            19,
            1,
            7,
            serde_json::to_vec(
                &json!({"method":"ability_access.list","params":{"agent_id":AGENT}}),
            )
            .unwrap(),
        )
        .unwrap();
        let (writer, mut outgoing) = mpsc::channel(1);
        let start = Instant::now();
        let budget = Duration::from_secs(1);
        CALL_DEADLINE
            .scope(
                start + budget,
                cerebellum::for_tests::abilities::handle_management_request(
                    frame,
                    &writer,
                    &facts,
                    &self.planes,
                ),
            )
            .await
            .unwrap();
        assert!(
            start.elapsed() >= budget / 2,
            "settings did not wait for reconciliation"
        );
        assert!(start.elapsed() < budget, "settings exceeded its deadline");
        reply(&outgoing.try_recv().unwrap())
    }

    fn assert_applied(&self) {
        assert!(self.install.installed(ROOT));
        assert_eq!(self.methods(ACK), 1);
    }
}

fn use_frame() -> Frame {
    Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        20,
        1,
        7,
        b"{}".to_vec(),
    )
    .unwrap()
}

async fn watching<T>(consumer: Arc<Consumer>, bus: FakeBus, work: impl Future<Output = T>) -> T {
    watching_for(WAIT, consumer, bus, work).await
}

async fn watching_for<T>(
    duration: Duration,
    consumer: Arc<Consumer>,
    bus: FakeBus,
    work: impl Future<Output = T>,
) -> T {
    tokio::select! {
        () = bus.run(&consumer) => panic!("the marker watch exited"),
        result = tokio::time::timeout(duration, work) => result.expect("marker watch fixture timed out"),
    }
}

async fn watching_with_paused_deadline<T>(
    consumer: Arc<Consumer>,
    bus: FakeBus,
    slot: &'static Semaphore,
    work: impl Future<Output = T>,
) -> T {
    let real_end = std::time::Instant::now() + cerebellum::test_support::HANG_GUARD;
    // Schema validation and the guest compare the absolute call deadline to
    // real time. Start the paused clock at the watchdog's deadline so a slow
    // compile cannot expire the ability call on only one of the two clocks.
    tokio::time::advance(Instant::from_std(real_end).saturating_duration_since(Instant::now()))
        .await;

    let (finished, running) = std::sync::mpsc::channel::<()>();
    let (expire, expired) = oneshot::channel();
    // A Tokio blocking task would prevent virtual time from advancing while
    // the covered flow waits for its share of a stalled reconcile.
    let watchdog = std::thread::spawn(move || {
        if running.recv_timeout(real_end.saturating_duration_since(std::time::Instant::now()))
            == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        {
            let _ = expire.send(());
        }
    });
    let trial = cerebellum_ability_service::ability_catalog::module_load::TEST_COMPILE_SLOT
        .scope(slot, watching(consumer, bus, work));
    let result = tokio::select! {
        biased;
        _ = expired => None,
        result = trial => Some(result),
    };
    drop(finished);
    watchdog.join().unwrap();
    result.expect("marker watch fixture timed out in real time")
}

fn health(rig: &Rig) -> Map<String, Value> {
    let subc_protocol::session::ModuleControlResponse::HealthCheck {
        metrics: Some(Value::Object(metrics)),
        ..
    } = cerebellum::for_tests::abilities::health_report(&rig.planes)
    else {
        panic!("health metrics are missing");
    };
    metrics
}

async fn refused(driver: &mut Driver, rig: &Rig, before: u64) {
    assert!(matches!(driver.opened.recv().await, Some(None)));
    assert!(
        health(rig)["ability_install_watch_refused"]
            .as_u64()
            .unwrap()
            > before
    );
    assert_eq!(
        rig.methods(INSTALL),
        1,
        "startup still reads before a refused watch"
    );
    assert!(!rig.install.installed(ROOT));
    rig.ready();
}

#[tokio::test]
async fn watch_refusal_health_detail_is_cleared_on_resubscribe() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(true);
    isolate_watch_refusal(watching(rig.consumer.clone(), bus, async {
        assert!(matches!(driver.opened.recv().await, Some(None)));
        assert_eq!(
            health(&rig)["ability_install_watch_last_refusal"],
            json!({"method": "bucket.watch", "code": "WatchCapacity"})
        );

        driver.refuse.store(false, Relaxed);
        driver.replacements.send_replace(1);
        assert!(matches!(driver.opened.recv().await, Some(Some(_))));
        assert!(!health(&rig).contains_key("ability_install_watch_last_refusal"));
    }))
    .await;
}

#[tokio::test(start_paused = true)]
async fn refused_watch_retries_and_reads_new_install_without_an_inbound_trigger() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(true);
    let work = async {
        assert!(matches!(driver.opened.recv().await, Some(None)));
        rig.saw_read().await; // initial bus connection
        rig.saw_read().await; // delayed startup read, still no install
        assert_eq!(rig.methods(ACK), 0);
        rig.ready();

        rig.saw_read().await; // fallback while the watch is still refused
        while !rig.install.installed(ROOT) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        rig.assert_applied();
        assert_eq!(health(&rig)["ability_install_fallback_active"], true);
        assert!(matches!(driver.opened.recv().await, Some(None)));

        driver.refuse.store(false, Relaxed);
        // The watch can have retried more than once while the package was verified.
        while let Ok(delivery) = driver.opened.try_recv() {
            assert!(delivery.is_none());
        }
        let _stream = driver.opened.recv().await.unwrap().expect("watch reopened");
        assert_eq!(health(&rig)["ability_install_fallback_active"], false);
        let reads = rig.methods(INSTALL);
        tokio::time::sleep(Duration::from_secs(90)).await;
        assert_eq!(rig.methods(INSTALL), reads, "a healthy watch must not poll");
    };
    tokio::select! {
        () = bus.run(&rig.consumer) => panic!("the marker watch exited"),
        result = tokio::time::timeout(Duration::from_secs(240), work) => {
            result.expect("fallback did not read or the watch did not reopen");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn healthy_watch_does_one_delayed_startup_read_without_polling() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(false);
    let work = async {
        let _stream = driver.opened.recv().await.unwrap().expect("watch opened");
        assert_eq!(rig.methods(INSTALL), 1);
        assert_eq!(health(&rig)["ability_install_fallback_active"], false);

        tokio::time::sleep(Duration::from_secs(90)).await;
        assert_eq!(rig.methods(INSTALL), 2);
        assert!(driver.opened.try_recv().is_err());
    };
    tokio::select! {
        () = bus.run(&rig.consumer) => panic!("the marker watch exited"),
        () = work => {}
    }
}

#[tokio::test(start_paused = true)]
async fn missing_watch_applies_and_acks_during_absence_then_refreshes_on_silent_reopen() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(false);
    let work = async {
        let stream = driver.opened.recv().await.unwrap().expect("watch opened");
        rig.saw_read().await; // initial bus connection
        rig.saw_read().await; // delayed startup read
        stream.put(INSTALL_KEY, "unchanged");
        stream.put(STATUS_KEY, "unchanged");
        rig.saw_read().await;
        rig.saw_read().await;

        driver.refuse.store(true, Relaxed);
        stream.missing();
        tokio::time::timeout(WAIT, stream.closed())
            .await
            .expect("Missing must close the original watch");
        assert_eq!(health(&rig)["ability_install_fallback_active"], true);
        assert!(!health(&rig).contains_key("ability_install_watch_last_refusal"));

        assert_eq!(rig.methods(ACK), 0);
        let release = Arc::new(Notify::new());
        rig.read(Read::Hold(
            release.clone(),
            rig.script.route.generation.clone(),
        ));
        tokio::time::sleep(Duration::from_secs(29)).await;
        assert!(driver.opened.try_recv().is_err(), "reopen must back off");
        assert!(matches!(driver.opened.recv().await, Some(None)));
        assert_eq!(health(&rig)["ability_install_fallback_active"], true);
        rig.saw_read().await;
        // Separate the next fallback tick from the next reopen, so only the
        // reopen can account for a read immediately after it succeeds.
        tokio::time::sleep(Duration::from_secs(2)).await;
        rig.ready();
        release.notify_one();
        while !rig.install.installed(ROOT) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        rig.assert_applied();
        assert_eq!(health(&rig)["ability_install_fallback_active"], true);

        driver.refuse.store(false, Relaxed);
        let stream = driver.opened.recv().await.unwrap().expect("watch reopened");
        tokio::time::timeout(Duration::from_secs(1), rig.saw_read())
            .await
            .expect("reopen must refresh without any marker or snapshot item");
        assert_eq!(health(&rig)["ability_install_fallback_active"], false);
        let reads = rig.methods(INSTALL);
        tokio::time::sleep(Duration::from_secs(90)).await;
        assert_eq!(rig.methods(INSTALL), reads, "a healthy watch must not poll");
        assert!(driver.opened.try_recv().is_err());

        stream.put(INSTALL_KEY, "unchanged");
        stream.put(STATUS_KEY, "unchanged");
        rig.saw_read().await;
        rig.saw_read().await;
        assert_eq!(rig.methods(INSTALL), reads + 2, "both markers must replay");
        rig.assert_applied();
    };
    isolate_watch_refusal(watching_for(
        Duration::from_secs(240),
        rig.consumer.clone(),
        bus,
        work,
    ))
    .await;
}

#[tokio::test(start_paused = true)]
async fn missing_watch_keeps_fallback_until_the_recovery_read_succeeds() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(false);
    let work = async {
        let stream = driver.opened.recv().await.unwrap().expect("watch opened");
        rig.saw_read().await;
        rig.saw_read().await;
        rig.read(Read::Fail);
        stream.missing();
        let _stream = tokio::time::timeout(Duration::from_secs(31), driver.opened.recv())
            .await
            .expect("Missing must schedule a reopen")
            .unwrap()
            .expect("watch reopened");
        rig.saw_read().await;
        assert_eq!(health(&rig)["ability_install_fallback_active"], true);
        assert_eq!(rig.methods(ACK), 0);

        rig.ready();
        while !rig.install.installed(ROOT) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        rig.assert_applied();
        assert_eq!(health(&rig)["ability_install_fallback_active"], false);
        let reads = rig.methods(INSTALL);
        tokio::time::sleep(Duration::from_secs(90)).await;
        assert_eq!(rig.methods(INSTALL), reads, "a healthy watch must not poll");
        assert!(
            driver.opened.try_recv().is_err(),
            "keep the recovered watch"
        );
    };
    watching_for(Duration::from_secs(240), rig.consumer.clone(), bus, work).await;
}

#[tokio::test(start_paused = true)]
async fn watch_reset_applies_without_snapshot_markers_and_accepts_identical_markers() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(false);
    let work = async {
        let stream = driver.opened.recv().await.unwrap().expect("watch opened");
        rig.saw_read().await;
        rig.saw_read().await;
        stream.put(INSTALL_KEY, "unchanged");
        stream.put(STATUS_KEY, "unchanged");
        rig.saw_read().await;
        rig.saw_read().await;
        assert_eq!(rig.methods(ACK), 0);

        rig.ready();
        stream.reset();
        tokio::time::timeout(WAIT, async {
            while !rig.install.installed(ROOT) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("reset must reconcile before any replacement markers arrive");
        rig.assert_applied();
        assert_eq!(health(&rig)["ability_install_fallback_active"], false);
        rig.saw_read().await; // reset refresh
        let reads = rig.methods(INSTALL);
        stream.put(INSTALL_KEY, "unchanged");
        stream.put(STATUS_KEY, "unchanged");
        rig.saw_read().await;
        rig.saw_read().await;
        assert_eq!(rig.methods(INSTALL), reads + 2, "both markers must replay");
        assert!(driver.opened.try_recv().is_err(), "keep the reset watch");
    };
    watching_for(Duration::from_secs(60), rig.consumer.clone(), bus, work).await;
}

#[tokio::test(start_paused = true)]
async fn failed_reset_read_retries_without_markers_and_ignores_stale_refresh_success() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(false);
    let work = async {
        let stream = driver.opened.recv().await.unwrap().expect("watch opened");
        rig.saw_read().await;
        rig.saw_read().await;

        rig.read(Read::Fail);
        stream.reset();
        tokio::time::timeout(WAIT, rig.saw_read())
            .await
            .expect("reset must attempt a read even when the replacement is empty");
        assert_eq!(health(&rig)["ability_install_fallback_active"], true);

        let release = Arc::new(Notify::new());
        rig.read(Read::Hold(
            release.clone(),
            view(0, Value::Null, vec![], &[]),
        ));
        rig.saw_read().await; // timed retry, still in flight
        rig.read(Read::Fail);
        stream.reset();
        tokio::time::sleep(Duration::from_millis(1)).await;
        release.notify_one();
        rig.saw_read().await; // the newer reset's immediate read failed
        assert_eq!(
            health(&rig)["ability_install_fallback_active"],
            true,
            "a read started before the newer reset cannot end its fallback"
        );

        rig.ready();
        let reads = rig.methods(INSTALL);
        tokio::time::sleep(Duration::from_secs(29)).await;
        assert_eq!(rig.methods(INSTALL), reads, "the retry must back off");
        while !rig.install.installed(ROOT) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        rig.assert_applied();
        assert_eq!(health(&rig)["ability_install_fallback_active"], false);
        let reads = rig.methods(INSTALL);
        tokio::time::sleep(Duration::from_secs(90)).await;
        assert_eq!(rig.methods(INSTALL), reads, "a healthy watch must not poll");
        assert!(driver.opened.try_recv().is_err(), "keep the reset watch");
        rig.saw_read().await; // successful timed retry
        stream.put(INSTALL_KEY, "live");
        rig.saw_read().await;
        assert_eq!(rig.methods(INSTALL), reads + 1);
    };
    watching_for(Duration::from_secs(240), rig.consumer.clone(), bus, work).await;
}

#[tokio::test]
async fn stale_ack_rereads_and_acks_the_new_generation_on_the_same_trigger() {
    for code in ["invalid_transition", "plan_stale"] {
        let rig = Rig::new();
        let mut stale = rig.script.route.generation.clone();
        stale["generation"] = json!(0);
        stale["ready"][0]["generation_id"] = json!("superseded");
        rig.read(Read::Reply(stale));
        *rig.script.stale_ack.lock().unwrap() = Some(StaleAck {
            code,
            reply_at: None,
        });

        rig.consumer
            .reconcile_installations(Some("marker"), untimed_deadline())
            .await
            .unwrap_or_else(|error| panic!("{code} did not trigger a retry: {error:?}"));

        let calls = rig.script.route.calls.lock().unwrap();
        let observed: Vec<_> = calls
            .iter()
            .filter(|(method, _)| matches!(*method, INSTALL | ACK))
            .cloned()
            .collect();
        assert_eq!(
            observed,
            [
                (INSTALL, json!({})),
                (ACK, json!({"target":"install","generation":"superseded"})),
                (INSTALL, json!({})),
                (ACK, json!({"target":"install","generation":"next"})),
            ]
        );
        assert!(rig.install.installed(ROOT));
        assert_eq!(
            rig.install.applied_snapshot().generation_id.as_deref(),
            Some("next")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn expired_ack_deadline_does_not_start_a_retry_read() {
    let rig = Rig::new();
    rig.read(Read::Reply(view(
        0,
        Value::Null,
        vec![generation("superseded", "ready", &[])],
        &[],
    )));
    let deadline = Instant::now() + WAIT;
    *rig.script.stale_ack.lock().unwrap() = Some(StaleAck {
        code: "invalid_transition",
        reply_at: Some(deadline),
    });

    let error = rig
        .consumer
        .reconcile_installations(Some("marker"), deadline)
        .await
        .unwrap_err();

    assert_eq!(rig.script.route.methods(), [INSTALL, ACK]);
    assert_eq!(failure_code(&error), DEADLINE);
    assert_no_pending(&rig._home);
}

#[tokio::test(start_paused = true)]
async fn fallback_ticks_do_not_queue_copy_workers_behind_a_timed_out_read() {
    const BUSY: &str = "ability_install_copy_worker_busy";
    let rig = Rig::new();
    rig.ready();
    let (bus, _driver) = FakeBus::new(true);
    let (started, running) = oneshot::channel();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    copy_store(&rig.install).before_prefetched_read(move || {
        let _ = started.send(());
        let _ = hold.recv_timeout(cerebellum::test_support::HANG_GUARD);
    });
    let before = health(&rig).get(BUSY).and_then(Value::as_u64).unwrap_or(0);
    let consumer = rig.consumer.clone();
    let work = async move {
        running.await.unwrap();
        // The blocking thread keeps the paused clock from auto-advancing. Drive
        // past the original read deadline and through three fallback attempts.
        for _ in 0..200 {
            if recorded_failure_count() >= 4 {
                break;
            }
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        assert_eq!(rig.methods(INSTALL), 4, "three fallback reads must run");
        assert_eq!(rig.methods(ACK), 0);
        assert_eq!(
            copy_store(&rig.install).prefetched_reads.load(Relaxed),
            1,
            "later ticks must not start more workers while the first holds the copy lock"
        );
        assert_eq!(recorded_failure_codes(), [DEADLINE, BUSY, BUSY, BUSY]);
        assert!(health(&rig)[BUSY].as_u64().unwrap() >= before + 3);
        drop(release);
    };
    capture_failures(async {
        tokio::select! {
            () = bus.run(&consumer) => panic!("the marker watch exited"),
            () = work => {}
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn recovered_watch_retries_a_busy_replayed_marker_when_the_copy_worker_exits() {
    recovered_watch_retry(None).await;
}

#[tokio::test(start_paused = true)]
async fn recovered_watch_keeps_the_busy_refresh_pending_after_a_route_open_failure() {
    recovered_watch_retry(Some(FailurePoint::Open)).await;
}

#[tokio::test(start_paused = true)]
async fn recovered_watch_keeps_the_busy_refresh_pending_after_a_read_failure() {
    recovered_watch_retry(Some(FailurePoint::Read)).await;
}

async fn recovered_watch_retry(fail_first: Option<FailurePoint>) {
    async fn next_open(driver: &mut Driver) -> Option<Delivery> {
        // A running blocking worker prevents automatic clock advancement.
        for _ in 0..60 {
            if let Ok(opened) = driver.opened.try_recv() {
                return opened;
            }
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        panic!("marker watch did not attempt to open");
    }

    let rig = Rig::new();
    rig.ready();
    let (bus, mut driver) = FakeBus::new(true);
    let (started, running) = oneshot::channel();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    copy_store(&rig.install).before_prefetched_read(move || {
        let _ = started.send(());
        let _ = hold.recv_timeout(cerebellum::test_support::HANG_GUARD);
    });
    let consumer = rig.consumer.clone();
    let work = async move {
        running.await.unwrap();
        assert!(next_open(&mut driver).await.is_none());
        driver.refuse.store(false, Relaxed);
        let stream = next_open(&mut driver).await.expect("watch reopened");
        assert_eq!(health(&rig)["ability_install_fallback_active"], false);

        let before = recorded_failure_count();
        stream.put(INSTALL_KEY, "replayed");
        for _ in 0..8 {
            if recorded_failure_count() > before {
                break;
            }
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        let failures = recorded_failure_codes();
        assert_eq!(failures.len(), before + 1);
        assert_eq!(failures[before], "ability_install_copy_worker_busy");
        assert_eq!(rig.methods(ACK), 0);
        let reads = rig.methods(INSTALL);

        let failure = fail_first.map(|point| {
            let (observed, failed) = oneshot::channel();
            *rig.script.fail_next.lock().unwrap() = Some(CatalogFault { point, observed });
            failed
        });
        let reads_before_retry = reads + usize::from(fail_first == Some(FailurePoint::Read));
        release.send(()).unwrap();
        let wait_for_install = if let Some(failure) = failure {
            tokio::time::timeout(WAIT, failure)
                .await
                .expect("the deferred refresh did not run after release")
                .unwrap();
            tokio::time::sleep(Duration::from_secs(29)).await;
            assert_eq!(
                rig.methods(INSTALL),
                reads_before_retry,
                "the failed refresh must back off"
            );
            Duration::from_secs(60)
        } else {
            WAIT
        };
        tokio::time::timeout(wait_for_install, async {
            while !rig.install.installed(ROOT) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the busy install was stranded once the watch recovered");
        rig.assert_applied();
        assert_eq!(
            rig.methods(INSTALL),
            reads_before_retry + 1,
            "busy skips coalesce"
        );
        tokio::time::sleep(Duration::from_secs(90)).await;
        assert_eq!(
            rig.methods(INSTALL),
            reads_before_retry + 1,
            "a healthy watch must not poll"
        );
    };
    capture_failures(async {
        tokio::select! {
            () = bus.run(&consumer) => panic!("the marker watch exited"),
            () = work => {}
        }
    })
    .await;
}

#[tokio::test]
async fn refused_watch_missed_install_is_visible_to_the_next_settings_call() {
    let rig = Rig::new();
    let before = health(&rig)["ability_install_watch_refused"]
        .as_u64()
        .unwrap();
    let (bus, mut driver) = FakeBus::new(true);
    watching(rig.consumer.clone(), bus, async {
        refused(&mut driver, &rig, before).await;
        let list = rig.list().await;
        assert!(list["result"]["abilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["ability"] == ROOT));
        rig.assert_applied();

        driver.refuse.store(false, Relaxed);
        driver.replacements.send_replace(1);
        assert!(matches!(driver.opened.recv().await, Some(Some(_))));
        assert_eq!(
            rig.methods(INSTALL),
            3,
            "reconnect while refused still reconciles"
        );
    })
    .await;
}

// Test refresh-before-lookup ordering without measuring how long blocking
// package verification and commit take on the test machine.
#[tokio::test(start_paused = true)]
async fn refused_watch_first_flow_use_applies_before_lookup_but_needs_grant() {
    static SLOT: Semaphore = Semaphore::const_new(1);
    let rig = Rig::new();
    let before = health(&rig)["ability_install_watch_refused"]
        .as_u64()
        .unwrap();
    let (bus, mut driver) = FakeBus::new(true);
    watching_with_paused_deadline(rig.consumer.clone(), bus, &SLOT, async {
        refused(&mut driver, &rig, before).await;
        let flow = rig.flow().await;
        let expected = if cfg!(ability_package_host_reviewed) {
            "ability_grant_required"
        } else {
            "ability_host_unavailable"
        };
        assert_eq!(flow["outcome"], expected, "{flow}");
        assert!(flow.get("result").is_none());
        assert!(grant_store(&rig.install)
            .snapshot(AGENT, ROOT)
            .unwrap()
            .row
            .is_none());
        assert_eq!(reports_queued(&rig.install), 0);
        rig.assert_applied();
    })
    .await;
}

#[tokio::test]
async fn refused_watch_prefetch_reconciles_only_after_the_ready_reply_flushes() {
    use tokio::io::AsyncReadExt;

    let rig = Rig::new();
    let before = health(&rig)["ability_install_watch_refused"]
        .as_u64()
        .unwrap();
    let (bus, mut driver) = FakeBus::new(true);
    watching(rig.consumer.clone(), bus, async {
        refused(&mut driver, &rig, before).await;
        let (kind, bound) =
            check_tests::bind(&rig.planes, Some(check_tests::entorhinal()), SERVICE).await;
        assert_eq!(kind, subc_protocol::FrameType::Response, "{bound}");
        for fail_flush in [true, false] {
            let mut request =
                check_tests::consumer_request(PREFETCH, std::slice::from_ref(&rig.pin));
            request.header.corr += u64::from(!fail_flush);
            // A failed writer stops admitting replies for that connection.
            // Give the retry fresh egress but keep the catalog and route binding.
            let planes = abilities::fresh_egress(&rig.planes);
            let (writer, queued) = mpsc::channel(1);
            let (mut peer, socket) = tokio::io::duplex(1);
            let write = abilities::drain_writer(socket, queued, &planes);
            tokio::pin!(write);
            // Register the writer before dispatch so the reply can attach
            // its delivery to this queue, as on a live connection.
            cerebellum::handle_frame_for_test(request, &writer, &planes)
                .await
                .unwrap();
            drop(writer);

            // Read only the first byte: the rest of the frame cannot flush
            // into this socket, but we know the reply reached the writer.
            let mut first = [0];
            tokio::select! {
                result = &mut write => panic!("the writer exited before delivering a reply: {result:?}"),
                result = peer.read_exact(&mut first) => { result.unwrap(); }
            }
            assert_eq!(
                rig.methods(INSTALL),
                1,
                "queueing the reply must not reconcile"
            );
            if fail_flush {
                drop(peer);
                assert!(write.await.is_err());
                continue;
            }
            let mut reply_stream = first.as_slice().chain(peer);
            let (frame, flush) = tokio::join!(subc_transport::read_frame(&mut reply_stream), write);
            flush.unwrap();
            assert_eq!(
                reply(&frame.unwrap().unwrap()),
                json!({"result":{"ready":true}})
            );
        }
        while !rig.install.installed(ROOT) {
            tokio::task::yield_now().await;
        }
        rig.assert_applied();
        assert_eq!(rig.methods(INSTALL), 2);
    })
    .await;
}

#[tokio::test]
async fn settings_waits_for_the_watch_reconcile_and_uses_its_applied_snapshot() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(false);
    watching(rig.consumer.clone(), bus, async {
        let stream = driver.opened.recv().await.unwrap().unwrap();
        rig.saw_read().await;
        let release = Arc::new(Notify::new());
        rig.read(Read::Hold(
            release.clone(),
            rig.script.route.generation.clone(),
        ));
        stream.put(INSTALL_KEY, "one");
        rig.saw_read().await;

        let list = rig.list();
        tokio::pin!(list);
        tokio::select! {
            result = &mut list => panic!("settings ignored the watch's reconcile lock: {result}"),
            () = tokio::time::sleep(Duration::from_millis(60)) => {}
        }
        assert_eq!(
            rig.methods(INSTALL),
            2,
            "settings has not opened another route"
        );
        assert!(!rig.install.installed(ROOT));
        rig.ready();
        release.notify_one();
        let list = list.await;
        assert!(list["result"]["abilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["ability"] == ROOT));
        rig.assert_applied();
    })
    .await;
}

#[tokio::test]
async fn failed_marker_read_is_retried_on_same_client_reconnect_replay() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(false);
    watching(rig.consumer.clone(), bus, async {
        let stream = driver.opened.recv().await.unwrap().unwrap();
        rig.saw_read().await;
        let before = health(&rig)["ability_install_reconcile_failed"]
            .as_u64()
            .unwrap();
        rig.read(Read::Fail);
        stream.put(INSTALL_KEY, "one");
        rig.saw_read().await;
        assert!(!rig.install.installed(ROOT));
        assert!(
            health(&rig)["ability_install_reconcile_failed"]
                .as_u64()
                .unwrap()
                > before
        );

        driver
            .state
            .send_replace(cortexkit_bus_client::ConnectionState::Reconnecting { since_unix_ms: 1 });
        driver
            .state
            .send_replace(cortexkit_bus_client::ConnectionState::Connected);
        let replay = driver.opened.recv().await.unwrap().unwrap();
        assert_eq!(
            rig.methods(INSTALL),
            3,
            "the reconnect read was also refused"
        );
        rig.ready();
        replay.put(INSTALL_KEY, "one");
        while !rig.install.installed(ROOT) {
            tokio::task::yield_now().await;
        }
        rig.assert_applied();
    })
    .await;
}

#[tokio::test]
async fn duplicate_after_apply_is_ignored_but_the_other_marker_key_still_reconciles() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(false);
    watching(rig.consumer.clone(), bus, async {
        let stream = driver.opened.recv().await.unwrap().unwrap();
        rig.saw_read().await;
        rig.ready();
        stream.put(INSTALL_KEY, "one");
        while !rig.install.installed(ROOT) {
            tokio::task::yield_now().await;
        }
        seed(&rig.install, row(&rig.install, AGENT).0);
        let mut status = active(1, "next", std::slice::from_ref(&rig.pin), vec![]).generation;
        status["active"]["pinned_status"] =
            json!([{"state":"revoked","name":ROOT,"version":"1.0.0"}]);
        rig.read(Read::Reply(status));
        stream.put(INSTALL_KEY, "one");
        stream.put("registry", "one");
        stream.put(STATUS_KEY, "one");
        rig.saw_read().await; // original install
        rig.saw_read().await; // new status, behind the repeats
        assert!(rig.install.applied_snapshot().packages[ROOT].revoked);
        assert_eq!(rig.methods(INSTALL), 3);
        rig.assert_applied();
        rig.read(Read::Fail);
        driver
            .state
            .send_replace(cortexkit_bus_client::ConnectionState::Reconnecting { since_unix_ms: 1 });
        stream.closed().await;
        assert!(rig.install.events.drain_queued_access_changes().is_empty());
    })
    .await;
    let Rig {
        _home: home,
        install,
        consumer,
        planes,
        ..
    } = rig;
    drop((install, consumer, planes));
    let restarted = home.load();
    assert!(grant_store(&restarted)
        .snapshot(AGENT, ROOT)
        .unwrap()
        .row
        .is_some());
    assert_offline_refusal(&restarted).await;
}

#[tokio::test]
async fn initial_dial_failure_parks_until_an_inbound_trigger() {
    let rig = Rig::new();
    let (bus, mut driver) = FakeBus::new(false);
    let dial = Arc::new(Notify::new());
    let work = async {
        dial.notified().await;
        tokio::task::yield_now().await;
        assert!(driver.opened.try_recv().is_err());
        assert_eq!(rig.methods(INSTALL), 0);
        rig.list().await;
        dial.notified().await;
        assert!(driver.opened.recv().await.unwrap().is_some());
        assert_eq!(
            rig.methods(INSTALL),
            2,
            "settings and a successful dial both reconcile"
        );
    };
    tokio::select! {
        () = bus.run_after_failed_dial(&rig.consumer, dial.clone()) => panic!("marker watch exited"),
        result = tokio::time::timeout(WAIT, work) => result.unwrap(),
    }
}

#[cfg(ability_package_host_reviewed)]
#[tokio::test]
async fn k4_installed_broad_mail_wakes_the_bus_but_builtin_mail_does_not() {
    use cerebellum_ability_service::for_tests::catalog::next_watch_connections;
    use cerebellum_permissions::{ability_grants::GuardRefusal, shared_bus::SharedBus};
    use cortexkit_bus_client::ConnectionState;
    use std::{
        pin::Pin,
        task::{Context, Poll, Waker},
    };
    use tokio::sync::watch;

    let mut fixture = calendar_fixture();
    fixture.ability["reach"]["stores"] = json!(["cap/mail.read@1"]);
    let mut rig = Rig::with_fixture(fixture);
    rig.ready();
    rig.list().await;
    assert!(rig.install.installed(ROOT));
    let (row, version) = row(&rig.install, AGENT);
    assert_eq!(version.reach.stores, ["cap/mail.read@1"]);
    grant_store(&rig.install).enable_unrestricted_mail_fixture(AGENT);
    seed(&rig.install, row);
    // Reopen the saved row without the synthetic permissive view used to write it.
    rig.reopen();

    let (dialed, mut dials) = mpsc::unbounded_channel();
    let bus = SharedBus::with_dial(move || {
        let (changes, changed) = watch::channel(0);
        let (state, state_rx) = watch::channel(ConnectionState::Connected);
        dialed.send((changes, state)).unwrap();
        std::future::ready(Ok((changed.clone(), changed, state_rx)))
    });
    let watcher = next_watch_connections(&rig.consumer, &bus, async |client| {
        let mut changes = (*client).clone();
        while changes.changed().await.is_ok() {}
    });
    tokio::pin!(watcher);
    fn drive(watcher: Pin<&mut impl Future<Output = ()>>) {
        assert_eq!(
            watcher.poll(&mut Context::from_waker(Waker::noop())),
            Poll::Pending
        );
    }
    drive(watcher.as_mut());
    let first = dials.try_recv().unwrap();
    tokio::task::yield_now().await;
    drive(watcher.as_mut());
    drop(first);
    drive(watcher.as_mut());

    let frame = use_frame();
    rig.use_named(
        frame.clone(),
        route_terminal(frame),
        true,
        "@cortexkit/ability-mail",
        "mailboxes.list",
    )
    .await;
    drive(watcher.as_mut());
    assert!(
        dials.try_recv().is_err(),
        "built-in Mail does not wake the Catalog"
    );

    let reply = rig.flow().await;
    assert_eq!(
        reply["outcome"],
        GuardRefusal::MailLimitUnknown { retryable: true }.code()
    );
    drive(watcher.as_mut());
    let _next = dials
        .try_recv()
        .expect("an installed broad Mail package wakes the Catalog");
}

#[tokio::test]
async fn stalled_generation_read_leaves_half_the_settings_deadline_for_the_applied_snapshot() {
    let rig = Rig::new();
    rig.ready();
    let (bus, mut driver) = FakeBus::new(false);
    watching(rig.consumer.clone(), bus, async {
        let stream = driver.opened.recv().await.unwrap().unwrap();
        rig.saw_read().await;
        rig.assert_applied();

        rig.read(Read::Stall);
        stream.put(INSTALL_KEY, "one");
        rig.saw_read().await;
        let list = rig.list_with_short_deadline().await;
        assert!(list["result"]["abilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["ability"] == ROOT));
        assert_eq!(rig.methods(INSTALL), 2);
    })
    .await;
}

#[cfg(ability_package_host_reviewed)]
#[tokio::test(start_paused = true)]
async fn refused_watch_first_attended_use_applies_then_runs_only_after_the_card_even_if_reconnect_stalls(
) {
    use cerebellum_permissions::cingulate_client::{
        desk::ConsentDesk, features::CingulateFeatures, wire, Reply, ScriptedCingulate,
    };

    static SLOT: Semaphore = Semaphore::const_new(1);
    let mut rig = Rig::new();
    let consent = ScriptedCingulate::new().accept_execution_reports();
    consent.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_presence: true,
        ..Default::default()
    }));
    cerebellum::for_tests::abilities::set_consent(
        &mut rig.planes,
        Arc::new(ConsentDesk::new(Arc::new(consent.clone()))),
    );
    let (called, awaiting) = oneshot::channel();
    let (allow, answer) = oneshot::channel();
    consent
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":"el_first"})),
        )
        .then(
            wire::CONSENT_AWAIT,
            Reply::Controlled {
                called,
                reply: answer,
            },
        );
    let before = health(&rig)["ability_install_watch_refused"]
        .as_u64()
        .unwrap();
    let (bus, mut driver) = FakeBus::new(true);
    watching_with_paused_deadline(rig.consumer.clone(), bus, &SLOT, async {
        refused(&mut driver, &rig, before).await;
        rig.saw_read().await;
        let frame = use_frame();
        let terminal = route_terminal(frame.clone());
        let respond = async {
            awaiting.await.unwrap();
            rig.saw_read().await;
            rig.assert_applied();
            assert!(!abilities::guest_started(&terminal));
            assert!(grant_store(&rig.install).snapshot(AGENT, ROOT).unwrap().row.is_none());

            // Hold the reconcile lock while the card settles and the next
            // covered call runs. The catalog I/O never takes the commit lock.
            rig.read(Read::Stall);
            driver.replacements.send_replace(1);
            rig.saw_read().await;
            let (_, request) = consent.calls().into_iter().find(|(method, _)| method == wire::CONSENT_REQUEST).unwrap();
            let pick = &request["card_picks"]["sections"][0]["options"][0]["id"];
            assert!(pick.is_string());
            allow.send(json!({"elicitation_id":"el_first", "state":"answered", "answered_choice_id":"allow",
                "picks_digest":request["picks_digest"], "presence":"verified", "selections":{"calendar":[pick]}})).unwrap();
        };
        let (attended, ()) = tokio::join!(rig.use_ability(frame, terminal.clone(), false), respond);
        let expected = json!({"ability":ROOT,"version":"1.0.0","action":"sample.read","result":{}});
        assert_eq!(attended, expected);
        assert!(abilities::guest_started(&terminal));
        assert!(grant_store(&rig.install).snapshot(AGENT, ROOT).unwrap().row.is_some());
        assert!(reports_queued(&rig.install) > 0, "the catalog report is queued, not sent by settlement");
        assert_eq!(rig.flow().await, expected);
        assert_eq!(rig.methods(INSTALL), 3, "the stalled read still held the reconcile lock");
    }).await;
}

/// A shared watch reports installation and registry changes without using
/// either event to start the other's work.
#[tokio::test(start_paused = true)]
async fn registry_marker_signals_a_change_and_leaves_the_installs_alone() {
    let rig = Rig::new();
    rig.ready();
    let mut changes = rig.consumer.registry_changes();
    let (bus, mut driver) = FakeBus::new(false);
    let consumer = rig.consumer.clone();
    // Longer than the hanging read below may take.
    let guard = Duration::from_secs(60);
    isolate_watch_refusal(watching_for(guard, consumer, bus, async {
        let markers = driver.opened.recv().await.unwrap().unwrap();
        changes.changed().await.unwrap();
        rig.saw_read().await;
        let reads = rig.methods(INSTALL);

        markers.put("registry", "7");
        changes.changed().await.unwrap();
        assert_eq!(rig.methods(INSTALL), reads);

        // The installs read again for their own marker, and only they do.
        markers.put(INSTALL_KEY, "8");
        rig.saw_read().await;
        assert!(!changes.has_changed().unwrap());

        // A read that hangs doesn't hold back the next change.
        rig.read(Read::Stall);
        markers.put(INSTALL_KEY, "9");
        rig.saw_read().await;
        markers.put("registry", "8");
        changes.changed().await.unwrap();

        // The bus was away and comes back.
        rig.ready();
        driver
            .state
            .send_replace(cortexkit_bus_client::ConnectionState::Reconnecting { since_unix_ms: 1 });
        driver
            .state
            .send_replace(cortexkit_bus_client::ConnectionState::Connected);
        changes.changed().await.unwrap();
    }))
    .await;
}

#[test]
fn ability_reconcile_schedules_only_the_marker_watch_and_the_detached_commit() {
    // Blocking verification, compilation and writes are awaited by the caller. They
    // aren't independent task loops. Pin those sites and the sleeps for startup,
    // fallback, watch retry, empty-catalog confirmation, deferred copy retry and detached commit.
    for (source, spawns, blocking, sleeps, sleeps_until) in [
        (
            include_str!(
                "../../../../../cerebellum-ability-service/src/ability_catalog/marker_watch.rs"
            ),
            1,
            0,
            2,
            1,
        ),
        (
            include_str!("../../../../../cerebellum-ability-service/src/ability_catalog/mod.rs"),
            0,
            0,
            0,
            0,
        ),
        (
            include_str!(
                "../../../../../cerebellum-permissions/src/ability_catalog/reconcile/mod.rs"
            ),
            0,
            0,
            0,
            1,
        ),
        (
            include_str!(
                "../../../../../cerebellum-permissions/src/ability_catalog/reconcile/commit.rs"
            ),
            1,
            1,
            1,
            0,
        ),
        (
            include_str!(
                "../../../../../cerebellum-permissions/src/ability_catalog/reconcile/stage.rs"
            ),
            0,
            1,
            0,
            1,
        ),
        (
            include_str!(
                "../../../../../cerebellum-ability-service/src/ability_catalog/prefetch.rs"
            ),
            0,
            2,
            0,
            0,
        ),
        (
            include_str!(
                "../../../../../cerebellum-permissions/src/ability_catalog/module_load.rs"
            ),
            0,
            1,
            0,
            0,
        ),
    ] {
        let code: String = source.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(code.matches("spawn(").count(), spawns);
        assert_eq!(code.matches("spawn_blocking(").count(), blocking);
        assert_eq!(code.matches("sleep(").count(), sleeps);
        assert_eq!(code.matches("sleep_until(").count(), sleeps_until);
        for extra in [
            "interval(",
            "interval_at(",
            "spawn_local(",
            "JoinSet::",
            "DelayQueue::",
        ] {
            assert!(!code.contains(extra), "unexpected scheduling: {extra}");
        }
    }
    let startup = include_str!("../../../../src/module_runtime.rs");
    assert_eq!(startup.matches("marker_watch::start(").count(), 1);
}
