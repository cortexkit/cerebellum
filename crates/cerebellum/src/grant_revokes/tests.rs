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
    fail_confirm: bool,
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
    fn open(&self) -> BusFuture<'_, Box<dyn Reader>> {
        Box::pin(async {
            if self.0.lock().unwrap().offline {
                Err(())
            } else {
                Ok(Box::new(self.clone()) as Box<dyn Reader>)
            }
        })
    }
}

impl Reader for FakeBus {
    fn empty(&mut self) -> BusFuture<'_, bool> {
        Box::pin(async { Ok(self.0.lock().unwrap().body.is_none()) })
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
    fn body(&self) -> Option<&[u8]> {
        Some(&self.0)
    }

    fn ack(&self) -> BusFuture<'_, ()> {
        Box::pin(async {
            let mut state = self.1 .0.lock().unwrap();
            state.calls.push("ack");
            state.body = None;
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

pub(crate) fn offline(planes: &Planes) -> tokio::task::JoinHandle<()> {
    let bus = FakeBus::default();
    bus.set_offline(true);
    planes.management.agent_grants().revoke_drain.begin();
    let planes = planes.clone();
    tokio::spawn(async move { run(bus, planes, &Gauges::default()).await })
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
