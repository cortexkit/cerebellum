use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::*;
use crate::agent_grants::{AgentGrant, GrantDemand, GrantHolder, GrantSubject};

// Revoke and confirmation examples from Cingulate's grant-revoke/v1 contract.
const SAMPLE: &[u8] = br#"{"revoke_id": "rvk_42", "module": "cerebellum", "grant_id": "grt_02",
 "granted_at_ms": 1000000, "requested_at_ms": 1500000}"#;
const SAMPLE_CONFIRMATION: &[u8] = br#"{"revoke_id": "rvk_42", "grant_id": "grt_02", "outcome": "revoked", "applied_at_ms": 1500200}"#;

#[derive(Default)]
struct BusState {
    body: Option<Vec<u8>>,
    offline: bool,
    attach_refused: bool,
    fail_confirm: bool,
    fail_ack: bool,
    stale_after_ack: bool,
    stale_counts: usize,
    calls: Vec<&'static str>,
    confirms: Vec<Value>,
}

#[derive(Clone, Default)]
struct FakeBus(Arc<Mutex<BusState>>, Arc<tokio::sync::Notify>);

impl FakeBus {
    fn set_offline(&self, offline: bool) {
        self.0.lock().unwrap().offline = offline;
        self.1.notify_one();
    }
}

impl Transport for FakeBus {
    fn open(&self, _deadline: Instant) -> OpenReader<'_> {
        Box::pin(async {
            let state = self.0.lock().unwrap();
            if state.offline {
                Err(Failure::Connection)
            } else if state.attach_refused {
                Err(Failure::Reader)
            } else {
                Ok(Box::new(self.clone()) as Box<dyn Reader>)
            }
        })
    }
}

impl Reader for FakeBus {
    fn empty(&mut self) -> BusFuture<'_, bool> {
        Box::pin(async {
            let mut state = self.0.lock().unwrap();
            if state.stale_counts > 0 {
                state.stale_counts -= 1;
                return Ok(false);
            }
            Ok(state.body.is_none())
        })
    }

    fn next(&mut self) -> BusFuture<'_, Box<dyn Delivery>> {
        Box::pin(async {
            loop {
                {
                    let state = self.0.lock().unwrap();
                    if state.offline {
                        return Err(());
                    }
                    if let Some(body) = state.body.clone() {
                        return Ok(Box::new(Message(body, self.clone())) as Box<dyn Delivery>);
                    }
                }
                self.1.notified().await;
            }
        })
    }

    fn confirm<'a>(&'a mut self, confirmation: &'a Confirmation) -> BusFuture<'a, ()> {
        Box::pin(async move {
            let mut state = self.0.lock().unwrap();
            state.calls.push("publish");
            if state.fail_confirm {
                return Err(());
            }
            state
                .confirms
                .push(serde_json::to_value(confirmation).unwrap());
            state.calls.push("published");
            Ok(())
        })
    }
}

struct Message(Vec<u8>, FakeBus);
impl Delivery for Message {
    fn revoke(&self) -> Option<Revoke> {
        Revoke::decode(&self.0)
    }

    fn ack(&self) -> BusFuture<'_, ()> {
        Box::pin(async {
            let mut state = self.1 .0.lock().unwrap();
            state.calls.push("ack");
            if state.fail_ack {
                return Err(());
            }
            state.body = None;
            state.stale_counts = usize::from(state.stale_after_ack);
            Ok(())
        })
    }

    fn term(&self) -> BusFuture<'_, ()> {
        Box::pin(async {
            let mut state = self.1 .0.lock().unwrap();
            state.calls.push("term");
            state.body = None;
            Ok(())
        })
    }
}

fn planes_with_takeover() -> (Planes, GrantHolder, String) {
    let planes = Planes::new(Arc::new(crate::HealthState::default()));
    let store = planes.management.agent_grants();
    let holder = GrantHolder::Head {
        agent_id: "agent".into(),
    };
    let id = store
        .upsert(
            AgentGrant {
                id: String::new(),
                holder: holder.clone(),
                subject: GrantSubject::WholeComputer,
                browser_target: None,
                machine_uuid: store.machine_uuid().unwrap().into(),
                granted_at_ms: 1_100_000,
                expires_at_ms: None,
                card_ref: Some("fixture-card".into()),
                max_level: 4,
                hazards: vec![],
                team_id: None,
                designated_requirement: None,
            },
            store.now_ms(),
        )
        .unwrap();
    (planes, holder, id)
}

#[test]
fn decodes_contract_revoke_bytes_with_or_without_informational_time() {
    for (bytes, id) in [
        (SAMPLE, "grt_02"),
        (br#"{"revoke_id":"rvk_42","module":"cerebellum","grant_id":"computer-1","requested_at_ms":1060000}"#.as_slice(), "computer-1"),
    ] {
        let revoke = Revoke::decode(bytes).unwrap();
        assert_eq!(revoke.revoke_id, "rvk_42");
        assert_eq!(revoke.grant_id, id);
        let confirmation = Confirmation {
            revoke_id: revoke.revoke_id,
            grant_id: revoke.grant_id,
            outcome: permissions::RevokeOutcome::Revoked,
            applied_at_ms: 1_500_200,
        };
        if id == "grt_02" {
            assert_eq!(revoke.requested_at_ms, 1_500_000);
            assert_eq!(serde_json::to_value(confirmation).unwrap(), serde_json::from_slice::<Value>(SAMPLE_CONFIRMATION).unwrap());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn timestamped_revoke_confirms_removal_even_when_the_request_stamp_is_earlier() {
    let (planes, holder, id) = planes_with_takeover();
    let store = planes.management.agent_grants();
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_some());
    let bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(
        serde_json::to_vec(&json!({"revoke_id":"rvk_42", "module":"cerebellum",
            "grant_id":id, "requested_at_ms":1_000_000}))
        .unwrap(),
    );
    let gauges = Gauges::default();
    read_one(&mut bus.clone(), &planes, &gauges).await.unwrap();

    let state = bus.0.lock().unwrap();
    assert_eq!(state.calls, ["publish", "published", "ack"]);
    assert_eq!(state.confirms[0]["grant_id"], id);
    assert_eq!(state.confirms[0]["outcome"], "revoked");
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_none());
}

#[cfg(unix)]
struct DiskRevoke {
    root: std::path::PathBuf,
    bus: FakeBus,
}

#[cfg(unix)]
impl DiskRevoke {
    fn new() -> Self {
        use crate::agent_grants::{AgentGrantStorage, AgentGrantStoreState, BrowserTarget};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        crate::agent_grants::clear_grant_write_faults();
        let root = std::env::temp_dir().join(format!(
            "grant-revoke-durability-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed),
        ));
        cerebellum_core::private_fs::create_dir(&root).unwrap();
        let bus = FakeBus::default();
        bus.0.lock().unwrap().body = Some(SAMPLE.to_vec());
        let fixture = Self { root, bus };
        fixture
            .storage()
            .save(&AgentGrantStoreState {
                grants: vec![AgentGrant {
                    id: "grt_02".into(),
                    holder: GrantHolder::Head {
                        agent_id: "agent".into(),
                    },
                    subject: GrantSubject::Origin("https://example.org".into()),
                    browser_target: Some(BrowserTarget::AgentProfile),
                    machine_uuid: "machine".into(),
                    granted_at_ms: 1_100_000,
                    expires_at_ms: None,
                    card_ref: Some("fixture-card".into()),
                    max_level: 3,
                    hazards: vec![],
                    team_id: None,
                    designated_requirement: None,
                }],
                ..Default::default()
            })
            .unwrap();
        fixture
    }

    fn storage(&self) -> crate::agent_grants::FilesystemAgentGrantStorage {
        crate::agent_grants::FilesystemAgentGrantStorage::new(self.root.join("agent-grants.json"))
            .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated())
    }

    fn open(&self) -> Planes {
        use crate::agent_grants::AgentGrants;
        use crate::management::{ManagementPlane, PlatformResolver};

        let store = Arc::new(AgentGrants::open_filesystem(
            self.storage(),
            Some("machine".into()),
        ));
        let mut planes = Planes::new(Arc::new(crate::HealthState::default()));
        planes.management = Arc::new(
            ManagementPlane::new(Arc::new(PlatformResolver::new())).with_agent_grants(store),
        );
        planes
    }

    fn assert_pending(&self) {
        let state = self.bus.0.lock().unwrap();
        assert!(
            state.calls.is_empty(),
            "published or acked: {:?}",
            state.calls
        );
        assert!(state.body.is_some());
    }

    fn assert_confirmed(&self, outcome: &str) {
        let state = self.bus.0.lock().unwrap();
        assert_eq!(state.calls, ["publish", "published", "ack"]);
        assert_eq!(state.confirms[0]["outcome"], outcome);
    }
}

#[cfg(unix)]
impl Drop for DiskRevoke {
    fn drop(&mut self) {
        crate::agent_grants::clear_grant_write_faults();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn grant_directory_sync_failure_leaves_revoke_unconfirmed_and_unacked() {
    use crate::agent_grants::fail_next_grant_directory_sync;

    let fixture = DiskRevoke::new();
    let planes = fixture.open();
    let store = planes.management.agent_grants();
    assert_eq!(
        store.live_rows(None, store.now_ms()).unwrap()[0].id,
        "grt_02"
    );
    let gauges = Gauges::default();
    fail_next_grant_directory_sync();
    let result = read_one(&mut fixture.bus.clone(), &planes, &gauges).await;
    assert_eq!(
        result,
        Err(()),
        "the revoke succeeded despite a directory sync failure"
    );
    fixture.assert_pending();
    assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
    read_one(&mut fixture.bus.clone(), &planes, &gauges)
        .await
        .unwrap();
    fixture.assert_confirmed("not_found");
    assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn grant_directory_sync_failure_leaves_revoke_unacked_after_reopening_replaced_file() {
    use crate::agent_grants::fail_next_grant_directory_sync;

    let fixture = DiskRevoke::new();
    let original = fixture.open();
    fail_next_grant_directory_sync();
    let first = permissions::revoke(&original, "grt_02", None);
    drop(original);
    // Narrowing recovery keeps the withdrawal without confirming the failed
    // save. Reopen the store and redeliver the exact same ID.
    let reopened = fixture.open();
    let store = reopened.management.agent_grants();
    assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
    let gauges = Gauges::default();
    fail_next_grant_directory_sync();
    assert_eq!(
        read_one(&mut fixture.bus.clone(), &reopened, &gauges).await,
        Err(()),
        "NotFound was confirmed without a durable save",
    );
    assert!(first.is_err(), "the original save reported success");
    fixture.assert_pending();

    read_one(&mut fixture.bus.clone(), &reopened, &gauges)
        .await
        .unwrap();
    fixture.assert_confirmed("not_found");
}

#[tokio::test(start_paused = true)]
async fn publish_failure_leaves_the_revoke_unacked_then_redelivery_drains() {
    let (planes, holder, id) = planes_with_takeover();
    let store = planes.management.agent_grants();
    store.revoke_drain.begin();
    let mut body: Value = serde_json::from_slice(SAMPLE).unwrap();
    body["grant_id"] = json!(id);
    let bus = FakeBus::default();
    {
        let mut state = bus.0.lock().unwrap();
        state.body = Some(serde_json::to_vec(&body).unwrap());
        state.fail_confirm = true;
    }
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes, &gauges).await }
    });
    tokio::task::yield_now().await;
    {
        let mut state = bus.0.lock().unwrap();
        assert_eq!(state.calls, ["publish"]);
        assert!(state.body.is_some());
        assert!(!store.revoke_drain.ready());
        assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
        state.fail_confirm = false;
    }
    store.revoke_drain.wait().await;
    assert!(store.revoke_drain.ready());
    let state = bus.0.lock().unwrap();
    assert_eq!(state.calls, ["publish", "publish", "published", "ack"]);
    assert_eq!(state.confirms[0]["revoke_id"], "rvk_42");
    assert_eq!(state.confirms[0]["grant_id"], id);
    assert_eq!(state.confirms[0]["outcome"], "not_found");
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_none());
    assert_eq!(gauges.failures.load(Relaxed), 1);
    reader.abort();
}

#[tokio::test(start_paused = true)]
async fn malformed_revoke_never_makes_the_startup_drain_clean() {
    let (planes, holder, _) = planes_with_takeover();
    let store = planes.management.agent_grants();
    store.revoke_drain.begin();
    let bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(b"{corrupt revoke".to_vec());
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes, &gauges).await }
    });
    tokio::time::sleep(STARTUP_WAIT * 2).await;
    assert_eq!(bus.0.lock().unwrap().calls, ["term"]);
    assert_eq!(gauges.invalid.load(Relaxed), 1);
    assert_eq!(gauges.drained.load(Relaxed), 0);
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_none());
    // Terminating the corrupt record does not prevent applying later valid revokes.
    bus.0.lock().unwrap().body = Some(SAMPLE.to_vec());
    bus.1.notify_one();
    tokio::task::yield_now().await;
    assert_eq!(
        bus.0.lock().unwrap().calls,
        ["term", "publish", "published", "ack"]
    );
    assert!(!store.revoke_drain.ready());
    reader.abort();
}

#[tokio::test(start_paused = true)]
async fn last_revoke_acked_while_counts_settle_opens_the_drain_without_a_new_delivery() {
    let (planes, holder, _) = planes_with_takeover();
    let store = planes.management.agent_grants();
    store.revoke_drain.begin();
    let bus = FakeBus::default();
    {
        let mut state = bus.0.lock().unwrap();
        state.body = Some(SAMPLE.to_vec());
        // The immediate check after ack still sees one outstanding delivery.
        state.stale_after_ack = true;
    }
    let reader = tokio::spawn({
        let (bus, planes) = (bus.clone(), planes.clone());
        async move { run(bus, planes, &Gauges::default()).await }
    });
    tokio::task::yield_now().await;
    assert_eq!(bus.0.lock().unwrap().calls, ["publish", "published", "ack"]);
    assert!(!store.revoke_drain.ready());
    let started = tokio::time::Instant::now();
    store.revoke_drain.wait().await;
    assert!(store.revoke_drain.ready());
    assert!(started.elapsed() < STARTUP_WAIT);
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_some());
    reader.abort();
}

#[tokio::test(start_paused = true)]
async fn ack_failure_retries_a_published_confirmation_and_keeps_startup_gated() {
    let (planes, _, id) = planes_with_takeover();
    let store = planes.management.agent_grants();
    store.revoke_drain.begin();
    let mut body: Value = serde_json::from_slice(SAMPLE).unwrap();
    body["grant_id"] = json!(id);
    let bus = FakeBus::default();
    {
        let mut state = bus.0.lock().unwrap();
        state.body = Some(serde_json::to_vec(&body).unwrap());
        state.fail_ack = true;
    }
    let reader = tokio::spawn({
        let (bus, planes) = (bus.clone(), planes.clone());
        async move { run(bus, planes, &Gauges::default()).await }
    });
    tokio::task::yield_now().await;
    assert!(!store.revoke_drain.ready());
    {
        let mut state = bus.0.lock().unwrap();
        assert_eq!(state.calls, ["publish", "published", "ack"]);
        assert!(state.body.is_some());
        state.fail_ack = false;
    }
    store.revoke_drain.wait().await;
    assert!(store.revoke_drain.ready());
    let state = bus.0.lock().unwrap();
    assert_eq!(
        state.calls,
        ["publish", "published", "ack", "publish", "published", "ack"]
    );
    assert_eq!(state.confirms[0]["outcome"], "revoked");
    assert_eq!(state.confirms[1]["outcome"], "not_found");
    reader.abort();
}

pub(crate) fn offline(planes: &Planes) -> tokio::task::JoinHandle<()> {
    startup_bus(planes, false)
}

pub(crate) fn recovering(planes: &Planes) -> tokio::task::JoinHandle<()> {
    startup_bus(planes, true)
}

#[tokio::test(start_paused = true)]
async fn counts_durable_attach_refusals_but_not_shared_connection_failures() {
    let (planes, _, _) = planes_with_takeover();
    let store = planes.management.agent_grants();
    store.revoke_drain.begin();
    let bus = FakeBus::default();
    bus.set_offline(true);
    bus.0.lock().unwrap().attach_refused = true;
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes, &gauges).await }
    });
    tokio::time::sleep(INITIAL_BACKOFF / 2).await;
    assert_eq!(gauges.failures.load(Relaxed), 0);
    assert!(!store.revoke_drain.ready());

    bus.set_offline(false);
    tokio::time::sleep(INITIAL_BACKOFF).await;
    assert_eq!(gauges.failures.load(Relaxed), 1);
    assert!(!store.revoke_drain.ready());
    bus.0.lock().unwrap().attach_refused = false;
    store.revoke_drain.wait().await;
    assert!(store.revoke_drain.ready());
    reader.abort();
}

fn startup_bus(planes: &Planes, recover: bool) -> tokio::task::JoinHandle<()> {
    let bus = FakeBus::default();
    bus.set_offline(true);
    planes.management.agent_grants().revoke_drain.begin();
    let planes = planes.clone();
    tokio::spawn(async move {
        let reconnect = async {
            if recover {
                tokio::time::sleep(INITIAL_BACKOFF / 2).await;
                bus.set_offline(false);
            }
        };
        let gauges = Gauges::default();
        tokio::join!(run(bus.clone(), planes, &gauges), reconnect);
    })
}

#[tokio::test(start_paused = true)]
async fn completing_first_drain_unblocks_the_waiter_and_keeps_grants_available() {
    let (planes, holder, _) = planes_with_takeover();
    let store = planes.management.agent_grants();
    let bus = FakeBus::default();
    bus.set_offline(true);
    store.revoke_drain.begin();
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_none());
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes, &gauges).await }
    });
    tokio::task::yield_now().await;
    let started = tokio::time::Instant::now();
    tokio::join!(store.revoke_drain.wait(), async {
        tokio::time::sleep(INITIAL_BACKOFF / 2).await;
        bus.set_offline(false);
    });
    assert!(started.elapsed() < STARTUP_WAIT);
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_some());
    let before_outage = gauges.failures.load(Relaxed);
    bus.set_offline(true);
    tokio::task::yield_now().await;
    assert!(gauges.failures.load(Relaxed) > before_outage);
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_some());
    reader.abort();
}
