use super::{
    calls::{reply, settings, tool_facts_for},
    planes, Home, Loaded,
};
use crate::{
    ability_catalog::{
        reader::{CallError, CatalogOpener, OpenedRoute},
        reconcile::{
            tests::{
                ack, active, assert_no_pending, calendar_fixture, copy_store, failure_code,
                generation, grant_store, publish_fixture, run, view, Route, Unsupported, ACK,
                INSTALL,
            },
            Reconciler,
        },
        Consumer, CHECK, PREFETCH, SERVICE,
    },
    call_context::{CALL_DEADLINE, ROUTE_GUARD},
    cingulate_client::{
        desk::ConsentDesk, features::CingulateFeatures, wire, Reply, ScriptedCingulate,
    },
    for_tests::abilities::catalog as check_tests,
    test_support::HANG_GUARD,
    Planes, TerminalArbiter,
};
use cerebellum_permissions::ability_catalog::test_packages::{Fixture, Published};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicU64, Ordering::Relaxed},
    Arc,
};
use subc_protocol::{Frame, FrameType};
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

mod retirement;
mod update;

const PACKAGE: &str = "@cortexkit/ability-lifecycle-sample";
const CALENDAR: &str = "@cortexkit/ability-calendar";
const ALICE: &str = "lifecycle-alice";
const BOB: &str = "lifecycle-bob";
const VERSION: &str = "1.2.3";
const ACTION: &str = "sample.read";

struct Offline(Arc<AtomicU64>);

impl CatalogOpener for Offline {
    fn open(&self) -> OpenedRoute<'_> {
        self.0.fetch_add(1, Relaxed);
        Box::pin(async { Err(CallError::Transport) })
    }
}

struct Rig {
    planes: Planes,
    install: Loaded,
    offline_attempts: Arc<AtomicU64>,
    consent: Arc<ScriptedCingulate>,
}

impl Rig {
    fn new(home: &Home) -> Self {
        let install = home.load();
        let mut planes = planes(&install);
        Arc::get_mut(&mut planes.management)
            .unwrap()
            .abilities
            .abilities =
            cerebellum_ability_service::for_tests::ability::stores::fake_calendar_plane().into();
        let offline_attempts = Arc::default();
        planes.catalog = Some(consumer(&install, Offline(Arc::clone(&offline_attempts))));
        let consent = ScriptedCingulate::new().accept_execution_reports();
        consent.report_features(Some(CingulateFeatures {
            card_picks: true,
            card_presence: true,
            ..Default::default()
        }));
        planes.consent = Arc::new(ConsentDesk::new(Arc::new(consent.clone())));
        Self {
            planes,
            install,
            offline_attempts,
            consent,
        }
    }

    async fn publish(
        &self,
        fixture: Fixture,
        version: &str,
        incarnation: &str,
        revision: u64,
    ) -> Value {
        let (bytes, pin) = publish_fixture(fixture, PACKAGE, version, incarnation, true);
        self.prefetch_and_activate(
            ready(revision, std::slice::from_ref(&pin), vec![bytes]),
            &pin,
        )
        .await;
        pin
    }

    async fn prefetch_and_activate(&self, route: Route, pin: &Value) {
        let id = route.generation["ready"][0]["generation_id"]
            .as_str()
            .unwrap()
            .to_owned();
        self.prefetch(&route, pin).await;
        consumer(&self.install, route)
            .reconcile_installations(Some(&id), deadline())
            .await
            .unwrap();
    }

    async fn prefetch(&self, route: &Route, pin: &Value) {
        let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
        planes.catalog = Some(consumer(&self.install, route.clone()));
        let (kind, body) =
            check_tests::bind(&planes, Some(check_tests::entorhinal()), SERVICE).await;
        assert_eq!(kind, FrameType::Response, "{body}");
        let (kind, checked) = check_tests::call(&planes, CHECK, std::slice::from_ref(pin)).await;
        assert_eq!(kind, FrameType::Response, "{checked}");
        assert_eq!(checked["result"]["ok"], true, "{checked}");
        let (kind, result) = check_tests::call(&planes, PREFETCH, std::slice::from_ref(pin)).await;
        assert_eq!(kind, FrameType::Response, "{result}");
        assert_eq!(result, json!({"result":{"ready":true}}));
    }

    async fn list(&self, agent: &str) -> Vec<Value> {
        reply(
            &settings(
                &self.planes,
                "ability_access.list",
                json!({"agent_id":agent}),
            )
            .await,
        )["result"]["abilities"]
            .as_array()
            .unwrap()
            .clone()
    }

    async fn turn_on(&self, agent: &str, name: &str) {
        let offer = reply(
            &settings(
                &self.planes,
                "ability_access.choices",
                json!({"agent_id":agent,"ability":name}),
            )
            .await,
        );
        assert_eq!(offer["result"]["ability"], name, "{offer}");
        let params = json!({
            "agent_id": agent, "ability": name,
            "reach_digest": offer["result"]["reach_digest"],
            "picks": pick_ids(&offer["result"]["sections"]),
        });
        let (writer, mut outgoing) = mpsc::channel(8);
        crate::handle_frame(
            frame(
                FrameType::Request,
                19,
                1,
                8,
                json!({"method":"ability_access.grant","params":params}),
            ),
            &writer,
            &self.planes,
        )
        .await
        .unwrap();
        let confirm = receive(&mut outgoing).await;
        assert_eq!(
            (confirm.header.ty, confirm.header.channel),
            (FrameType::Request, 0)
        );
        assert_eq!(reply(&confirm)["op"], "operator.confirm");
        assert!(crate::deliver_control_reply(
            &frame(
                FrameType::Response,
                0,
                0,
                confirm.header.corr,
                json!({"op":"operator.confirm","outcome":"confirmed"})
            ),
            &self.planes,
        ));
        let result = receive(&mut outgoing).await;
        assert_eq!(
            (result.header.ty, result.header.channel, result.header.corr),
            (FrameType::Response, 19, 8)
        );
        assert_eq!(reply(&result), json!({"result":{"state":"granted"}}));
    }

    async fn call(&self, agent: &str, name: &str, action: &str, flow: bool) -> Value {
        let mut facts = tool_facts_for(agent, flow);
        facts.scope.as_mut().unwrap().attributes.delegates = !flow;
        self.planes.routes.insert(20, 1, facts.clone());
        let request = frame(FrameType::Request, 20, 1, 7, json!({}));
        let terminal = Arc::new(TerminalArbiter::new(request.clone()));
        let args = json!({"ability":name,"action":action,"input":{}});
        let (writer, mut outgoing) = mpsc::channel(8);
        CALL_DEADLINE
            .scope(
                deadline(),
                ROUTE_GUARD.scope(
                    Arc::new(self.planes.health.enter_request()),
                    crate::terminal_arbiter::scope_call(
                        terminal,
                        crate::tool_dispatch::ability_calls::handle(
                            &request,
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
        let result = receive(&mut outgoing).await;
        assert_eq!(result.header.ty, FrameType::Response);
        reply(&result)
    }

    async fn use_package(&self, agent: &str, flow: bool) -> Value {
        self.call(agent, PACKAGE, ACTION, flow).await
    }

    async fn approve_attended(
        &self,
        agent: &str,
        id: &str,
        version: &str,
        incarnation: &str,
    ) -> Value {
        let (called, awaiting) = oneshot::channel();
        let (allow, answer) = oneshot::channel();
        self.consent
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":id})),
            )
            .then(
                wire::CONSENT_AWAIT,
                Reply::Controlled {
                    called,
                    reply: answer,
                },
            );
        tokio::time::timeout(HANG_GUARD, async {
            let call = self.use_package(agent, false);
            tokio::pin!(call);
            tokio::select! {
                started = awaiting => started.unwrap(),
                result = &mut call => panic!("attended call returned before its card: {result}"),
            }
            let request = card_request(&self.consent);
            assert_eq!(request["scope"]["ability"], PACKAGE);
            assert_eq!(
                request["target"],
                json!({"kind":"ability","label":"Package sample"})
            );
            assert_eq!(request["default"], "decline");
            assert!(
                request["dedup_key"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("#{version}#{incarnation}")),
                "{request}"
            );
            assert!(grant_store(&self.install)
                .snapshot(agent, PACKAGE)
                .unwrap()
                .row
                .is_none());
            allow.send(card_answer(id, &request)).unwrap();
            call.await
        })
        .await
        .expect("attended call did not reach its turn-on card")
    }
}

fn consumer(install: &Arc<Reconciler>, opener: impl CatalogOpener + 'static) -> Arc<Consumer> {
    Arc::new(
        cerebellum_ability_service::for_tests::catalog::consumer_with(
            Arc::new(opener),
            Some(copy_store(install)),
            Some(Arc::clone(install)),
            Arc::default(),
        ),
    )
}

fn ready(revision: u64, pins: &[Value], bytes: Vec<Published>) -> Route {
    let id = format!("generation-{revision}");
    let mut route = Route::new(
        view(
            revision,
            Value::Null,
            vec![generation(&id, "ready", pins)],
            pins,
        ),
        bytes,
    );
    route.ack = Ok(ack(&id, "active"));
    route
}

fn deadline() -> Instant {
    Instant::now() + HANG_GUARD
}

fn frame(ty: FrameType, channel: u16, epoch: u32, corr: u64, value: Value) -> Frame {
    Frame::build(
        ty,
        crate::control_flags(),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&value).unwrap(),
    )
    .unwrap()
}

async fn receive(outgoing: &mut mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap()
}

fn entry<'a>(list: &'a [Value], name: &str) -> &'a Value {
    list.iter()
        .find(|row| row["ability"] == name)
        .unwrap_or_else(|| panic!("{name} missing from LIST: {list:?}"))
}

fn pick_ids(sections: &Value) -> Value {
    sections
        .as_array()
        .unwrap()
        .iter()
        .map(|section| {
            let ids = section["options"]
                .as_array()
                .unwrap()
                .iter()
                .map(|option| option["id"].clone())
                .collect();
            (
                section["key"].as_str().unwrap().to_owned(),
                Value::Array(ids),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn card_request(consent: &ScriptedCingulate) -> Value {
    consent
        .calls()
        .into_iter()
        .rfind(|(method, _)| method == wire::CONSENT_REQUEST)
        .expect("turn-on card request")
        .1
}

fn card_answer(id: &str, request: &Value) -> Value {
    json!({"elicitation_id":id,"state":"answered","answered_choice_id":"allow",
        "picks_digest":request["picks_digest"],"presence":"verified",
        "selections":pick_ids(&request["card_picks"]["sections"])})
}

fn success(version: &str) -> Value {
    json!({"ability":PACKAGE,"version":version,"action":ACTION,"result":{}})
}

#[tokio::test]
async fn prefetched_wasm_appears_off_beside_native_calendar_only_after_activation() {
    let home = Home::new();
    let rig = Rig::new(&home);
    let (bytes, pin) = publish_fixture(calendar_fixture(), PACKAGE, VERSION, "first", true);
    let route = ready(1, std::slice::from_ref(&pin), vec![bytes]);
    rig.prefetch(&route, &pin).await;
    assert!(home.copy(&pin).is_dir());
    assert!(rig
        .list(ALICE)
        .await
        .iter()
        .all(|row| row["ability"] != PACKAGE));
    let peer = consumer(&rig.install, route.clone());
    peer.reconcile_installations(Some("install-1"), deadline())
        .await
        .unwrap();
    assert_eq!(route.methods().last(), Some(&ACK));
    for agent in [ALICE, BOB] {
        let list = rig.list(agent).await;
        assert_eq!(
            entry(&list, PACKAGE),
            &json!({"ability":PACKAGE,"acts":false,"durable":false,
            "operations":["sample.read"],
            "state":"none","title":"Package sample","version":VERSION})
        );
        assert_eq!(entry(&list, CALENDAR)["version"], "1.0.0");
    }
    rig.turn_on(ALICE, CALENDAR).await;
    assert_eq!(
        rig.call(ALICE, CALENDAR, "calendars.list", true).await,
        json!({"ability":CALENDAR,"version":"1.0.0","action":"calendars.list","result":{"items":[]}})
    );
}

#[tokio::test]
async fn settings_turn_on_stays_with_one_alfonso_and_runs_after_an_offline_restart() {
    let home = Home::new();
    let rig = Rig::new(&home);
    rig.publish(calendar_fixture(), VERSION, "first", 1).await;
    assert_eq!(entry(&rig.list(ALICE).await, PACKAGE)["state"], "none");
    rig.turn_on(ALICE, PACKAGE).await;
    assert_eq!(entry(&rig.list(ALICE).await, PACKAGE)["state"], "granted");
    assert_eq!(rig.use_package(ALICE, true).await, success(VERSION));
    assert_eq!(entry(&rig.list(BOB).await, PACKAGE)["state"], "none");
    assert_eq!(
        rig.use_package(BOB, true).await["outcome"],
        "ability_grant_required"
    );
    drop(rig);

    let restarted = Rig::new(&home);
    assert_eq!(restarted.use_package(ALICE, true).await, success(VERSION));
    assert_eq!(restarted.offline_attempts.load(Relaxed), 1);
    assert_eq!(
        restarted.use_package(BOB, true).await["outcome"],
        "ability_grant_required"
    );
    assert_eq!(restarted.consent.opens(), 0);
}

#[tokio::test]
async fn never_granted_install_keeps_the_phase_one_flow_refusal_and_attended_card() {
    let home = Home::new();
    let rig = Rig::new(&home);
    rig.publish(calendar_fixture(), VERSION, "first", 1).await;
    assert!(!rig.install.withdrawn(ALICE, PACKAGE).unwrap());
    assert_eq!(
        rig.use_package(ALICE, true).await["outcome"],
        "ability_grant_required"
    );
    assert_eq!(rig.consent.opens(), 0);
    assert_eq!(
        rig.approve_attended(ALICE, "el_first", VERSION, "first")
            .await,
        success(VERSION)
    );
    assert!(grant_store(&rig.install)
        .snapshot(ALICE, PACKAGE)
        .unwrap()
        .row
        .is_some());
}

#[tokio::test]
async fn unlisted_platform_is_applied_and_refused_without_losing_an_existing_grant() {
    let home = Home::new();
    let rig = Rig::new(&home);
    rig.publish(calendar_fixture(), VERSION, "first", 1).await;
    rig.turn_on(ALICE, PACKAGE).await;
    let before = grant_store(&rig.install)
        .snapshot(ALICE, PACKAGE)
        .unwrap()
        .row;

    let mut unlisted = calendar_fixture();
    let other = if cfg!(target_os = "linux") {
        "macos"
    } else {
        "linux"
    };
    unlisted.ability["platforms"] = json!([other]);
    unlisted.ck["body"]["ability"]["platforms"] = json!([other]);
    let pin = rig.publish(unlisted, "2.0.0", "first", 2).await;
    assert!(home.copy(&pin).is_dir());
    assert_eq!(
        grant_store(&rig.install)
            .snapshot(ALICE, PACKAGE)
            .unwrap()
            .row,
        before
    );
    assert_unsupported(&rig, Unsupported::PlatformUnlisted, "platform_unlisted").await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn linux_app_reach_is_applied_and_refused_without_losing_a_saved_grant() {
    use crate::ability_catalog::reconcile::tests::grant_effects::seed;
    use crate::ability_grants::{turn_on::AbilityVersion, GrantRow, Picks};

    let home = Home::new();
    let rig = Rig::new(&home);
    let mut apps = calendar_fixture();
    apps.ability["name"] = json!(PACKAGE);
    apps.ability["version"] = json!(VERSION);
    apps.ability["reach"]["apps"] = json!([{"title":"Zulu","linux":{"desktop_id":"zulu.desktop"}}]);
    let package = cerebellum_ability::package::load_bytes(
        &serde_json::to_vec(&apps.ability).unwrap(),
        apps.module.clone(),
    )
    .unwrap();
    let version = AbilityVersion::from_package(&package);
    // This Linux host cannot grant app reach; model a grant left on disk by a capable host.
    let row = GrantRow {
        agent_id: ALICE.into(),
        ability: PACKAGE.into(),
        reach: version.reach,
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
        picks: Picks {
            apps: vec!["Zulu".into()],
            sites: vec![],
            stores: [("cap/calendar.read@1".into(), vec!["first".into()])].into(),
        },
        granted_at_ms: 10,
        machine_uuid: None,
    };
    seed(&rig.install, row);
    let before = grant_store(&rig.install)
        .snapshot(ALICE, PACKAGE)
        .unwrap()
        .row;
    let pin = rig.publish(apps, VERSION, "first", 1).await;
    assert!(home.copy(&pin).is_dir());
    assert_unsupported(&rig, Unsupported::ReachUnenforceable, "reach_unenforceable").await;
    assert_eq!(
        grant_store(&rig.install)
            .snapshot(ALICE, PACKAGE)
            .unwrap()
            .row,
        before
    );
}

async fn assert_unsupported(rig: &Rig, unsupported: Unsupported, code: &str) {
    let applied = rig.install.applied_snapshot();
    assert_eq!(applied.packages[PACKAGE].unsupported, Some(unsupported));
    let list = rig.list(ALICE).await;
    let row = entry(&list, PACKAGE);
    assert_eq!(row["version"], applied.packages[PACKAGE].copy.pin.version);
    assert_eq!(row["unavailable"], code);
    let before = grant_store(&rig.install).snapshot(ALICE, PACKAGE).unwrap();
    let grant = settings(
        &rig.planes,
        "ability_access.grant",
        json!({"agent_id":ALICE,"ability":PACKAGE,
            "reach_digest":applied.packages[PACKAGE].reach_digest,"picks":{}}),
    )
    .await;
    assert_eq!(reply(&grant)["outcome"], code);
    for flow in [true, false] {
        assert_eq!(rig.use_package(ALICE, flow).await["outcome"], code);
    }
    assert_eq!(
        grant_store(&rig.install).snapshot(ALICE, PACKAGE).unwrap(),
        before
    );
    assert_eq!(rig.consent.opens(), 0);
}

#[tokio::test]
async fn reconciliation_does_not_apply_or_ack_invalid_wasm_and_clears_refusal_on_cold_recovery() {
    let home = Home::new();
    let rig = Rig::new(&home);
    let mut invalid = calendar_fixture();
    invalid.module = b"not WebAssembly".to_vec();
    let (bytes, pin) = publish_fixture(invalid, PACKAGE, VERSION, "first", true);
    let route = ready(1, std::slice::from_ref(&pin), vec![bytes]);
    let refusal = run(&rig.install, &route, "generation-1").await.unwrap_err();
    assert_eq!(failure_code(&refusal), "package_invalid");
    assert!(!route.methods().contains(&ACK));
    assert!(!home.copy(&pin).exists());
    assert!(rig.install.applied_snapshot().packages.is_empty());
    assert!(grant_store(&rig.install)
        .snapshot(ALICE, PACKAGE)
        .unwrap()
        .row
        .is_none());
    let subc_protocol::session::ModuleControlResponse::HealthCheck {
        metrics: Some(metrics),
        ..
    } = crate::control::health_report(&rig.planes.health, &rig.planes.routes, Some(&rig.planes))
    else {
        panic!("expected health metrics");
    };
    let last = &metrics["ability_install_last_package_refusal"];
    assert_eq!(
        (
            last["package"].as_str(),
            last["version"].as_str(),
            last["reason"].as_str(),
            last["rule"].as_str(),
            last["member"].as_str()
        ),
        (
            Some(PACKAGE),
            Some(VERSION),
            Some("package_invalid"),
            Some("wasm_invalid"),
            Some("module.wasm")
        )
    );
    assert!(last["offset"].as_u64().unwrap() > 0);

    let (bytes, pin) = publish_fixture(calendar_fixture(), PACKAGE, VERSION, "first", true);
    let recovery = ready(2, std::slice::from_ref(&pin), vec![bytes]);
    assert!(!home.copy(&pin).exists());
    run(&rig.install, &recovery, "generation-2").await.unwrap();
    assert!(home.copy(&pin).is_dir());
    assert!(recovery.methods().contains(&ACK));
    assert!(rig
        .install
        .applied_snapshot()
        .packages
        .contains_key(PACKAGE));
    let mut metrics = serde_json::Map::new();
    rig.planes
        .catalog
        .as_ref()
        .unwrap()
        .add_package_health_metrics(&mut metrics);
    assert!(!metrics.contains_key("ability_install_last_package_refusal"));
}

#[tokio::test]
async fn active_adoption_does_not_ack_and_lost_removal_ack_refuses_use_before_commit() {
    let home = Home::new();
    let rig = Rig::new(&home);
    let (bytes, pin) = publish_fixture(calendar_fixture(), PACKAGE, VERSION, "first", true);
    let adopt = active(1, "already-active", std::slice::from_ref(&pin), vec![bytes]);
    let active_peer = consumer(&rig.install, adopt.clone());
    active_peer
        .reconcile_installations(Some("adopt"), deadline())
        .await
        .unwrap();
    assert!(!adopt.methods().contains(&ACK));
    assert_eq!(
        rig.install.applied_snapshot().generation_id.as_deref(),
        Some("already-active")
    );
    rig.turn_on(ALICE, PACKAGE).await;
    rig.install.events.drain_queued_access_changes();

    let empty = ready(2, &[], vec![]);
    let mut lost = empty.clone();
    lost.ack = Err(CallError::Transport);
    assert!(consumer(&rig.install, lost)
        .reconcile_installations(Some("remove"), deadline())
        .await
        .is_err());
    assert!(home.copy(&pin).is_dir());
    assert_eq!(
        rig.use_package(ALICE, true).await,
        json!({"outcome":"ability_changed"})
    );
    assert!(grant_store(&rig.install)
        .snapshot(ALICE, PACKAGE)
        .unwrap()
        .row
        .is_some());
    assert!(rig.install.events.drain_queued_access_changes().is_empty());

    consumer(&rig.install, empty.clone())
        .reconcile_installations(Some("remove"), deadline())
        .await
        .unwrap();
    assert_eq!(
        *empty.calls.lock().unwrap(),
        [
            (INSTALL, json!({})),
            (ACK, json!({"generation":"generation-2","target":"install"})),
            (INSTALL, json!({})),
            (ACK, json!({"generation":"generation-2","target":"install"})),
        ]
    );
    assert_eq!(
        rig.install.applied_snapshot().generation_id.as_deref(),
        Some("generation-2")
    );
    assert!(rig.install.applied_snapshot().packages.is_empty());
    assert!(rig
        .list(ALICE)
        .await
        .iter()
        .all(|row| row["ability"] != PACKAGE));
    assert_eq!(
        rig.install.events.drain_queued_access_changes(),
        [json!({"agent_id":ALICE,"ability":PACKAGE,"state":"none"})]
    );
    assert!(!home.copy(&pin).exists());
    assert_no_pending(&home);
}
