use std::{
    collections::{BTreeMap, VecDeque},
    future::pending,
    num::NonZeroU64,
    sync::Mutex,
    time::Duration,
};

use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::time::{sleep, timeout_at};

use crate::{
    ability_catalog::{
        reader::{CallError, CatalogOpener, CatalogReadReply, CatalogReadRoute},
        route::{decode_response, OpenedAck, OpenedRoute, PreparedAck},
    },
    mail_restrictions::{ACCESS, ACK, RESTRICTIONS},
};

use super::*;

mod assigned;
#[cfg(all(app_commands_reviewed, mail_reviewed))]
mod commands;
mod confirmations;
mod list_mark;
mod offline;
pub(super) mod source_support;
mod startup;

const ID: &str = "01010101010101010101010101010101";
const A: &str = "agent_0123456789abcdef";
const B: &str = "agent_2123456789abcdef";
const C: &str = "agent_3123456789abcdef";
const UNKNOWN: GuardRefusal = GuardRefusal::MailLimitUnknown { retryable: true };
const HARD: GuardRefusal = GuardRefusal::MailLimitUnknown { retryable: false };
const LIMITED: GuardRefusal = GuardRefusal::MailLimited;

#[derive(Clone)]
enum Reply {
    Body(Value),
    Refused,
    HubNotReady,
    Silent,
    Held(Arc<Notify>, Value),
    Lost,
    Envelope(Value),
}

#[derive(Default)]
struct Script {
    inventory: VecDeque<(Value, Reply)>,
    default_inventory: Option<Reply>,
    access: BTreeMap<String, Reply>,
    next_access: BTreeMap<String, VecDeque<Reply>>,
    ack: BTreeMap<String, Reply>,
    ack_open_gate: Option<Arc<Notify>>,
    ack_opened: usize,
    calls: Vec<(&'static str, Value)>,
    dropped_routes: usize,
}

#[derive(Clone, Default)]
struct Peer(Arc<Mutex<Script>>);

impl Peer {
    fn inventory(&self, inventory: Value) {
        self.0.lock().unwrap().default_inventory = Some(Reply::Body(inventory));
    }

    fn access(&self, owner: &str, reply: Value) {
        self.0
            .lock()
            .unwrap()
            .access
            .insert(owner.to_owned(), Reply::Body(reply));
    }

    fn count(&self, method: &str) -> usize {
        self.0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(called, _)| *called == method)
            .count()
    }
}

impl CatalogOpener for Peer {
    fn open(&self) -> OpenedRoute<'_> {
        Box::pin(async { Ok(Box::new(Route(self.clone())) as Box<dyn CatalogReadRoute>) })
    }
}

impl crate::ability_catalog::route::MailOpener for Peer {
    fn open_mail_ack<'a>(
        &'a self,
        owner: &'a str,
        revision: NonZeroU64,
        cutoff: Instant,
    ) -> OpenedAck<'a> {
        Box::pin(async move {
            let frame = subc_protocol::Frame::build(
                subc_protocol::FrameType::Request,
                crate::control_flags(),
                2,
                1,
                1,
                serde_json::to_vec(&json!({"method": ACK, "params": {
                    "agent_id": owner, "restriction_revision": revision.to_string()
                }}))
                .unwrap(),
            )
            .unwrap();
            let peer = self.clone();
            let mut route = Route(peer);
            let prepared = PreparedAck::new(frame, cutoff, move |frame| async move {
                let request: Value = serde_json::from_slice(&frame.body).unwrap();
                assert_eq!(request["method"], ACK);
                route.call(ACK, request["params"].clone()).await
            });
            let gate = {
                let mut script = self.0.lock().unwrap();
                script.ack_opened += 1;
                script.ack_open_gate.take()
            };
            if let Some(gate) = gate {
                gate.notified().await;
            }
            Ok(prepared)
        })
    }
}

struct Route(Peer);

impl Drop for Route {
    fn drop(&mut self) {
        self.0 .0.lock().unwrap().dropped_routes += 1;
    }
}

impl CatalogReadRoute for Route {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        let reply = {
            let mut peer = self.0 .0.lock().unwrap();
            peer.calls.push((method, params.clone()));
            match method {
                RESTRICTIONS => {
                    if let Some((expected, reply)) = peer.inventory.pop_front() {
                        assert_eq!(params, expected);
                        reply
                    } else {
                        peer.default_inventory.clone().unwrap_or(Reply::Refused)
                    }
                }
                ACCESS => {
                    assert_eq!(params["fresh"], true);
                    let owner = params["agent_id"].as_str().unwrap();
                    peer.next_access
                        .get_mut(owner)
                        .and_then(VecDeque::pop_front)
                        .or_else(|| peer.access.get(owner).cloned())
                        .unwrap_or(Reply::Refused)
                }
                ACK => peer
                    .ack
                    .get(params["agent_id"].as_str().unwrap())
                    .cloned()
                    .unwrap_or(Reply::Refused),
                _ => panic!("the Mail reader must not send {method}"),
            }
        };
        Self::answer(method, reply)
    }
}

impl Route {
    fn answer(method: &'static str, reply: Reply) -> CatalogReadReply<'static> {
        Box::pin(async move {
            match reply {
                Reply::Body(value) => Ok(value),
                Reply::Refused => Err(CallError::Refused("unknown_method".into(), None)),
                Reply::HubNotReady => Err(CallError::Refused("hub_not_ready".into(), None)),
                Reply::Silent => pending().await,
                Reply::Lost => Err(CallError::Transport),
                Reply::Envelope(body) => {
                    decode_response(method, &serde_json::to_vec(&body).unwrap())
                }
                Reply::Held(gate, value) => {
                    gate.notified().await;
                    Ok(value)
                }
            }
        })
    }
}

fn inventory(position: u64, rows: &[(&str, u64, bool)]) -> Value {
    let rows: Vec<_> = rows.iter().map(|(owner, revision, restricted)| json!({
        "agent_id": owner, "restriction_revision": revision.to_string(), "broad_access_restricted": restricted,
    })).collect();
    json!({"restrictions": rows, "log_position": position.to_string(), "sync_state": "current",
        "fleet_id": crate::fleet_permissions::tests::FLEET})
}

fn access(position: u64, revision: u64, restricted: bool, residence: &str, counter: u64) -> Value {
    json!({"log_position": position.to_string(), "restriction_revision": revision.to_string(),
        "broad_access_restricted": restricted, "residence": residence, "residence_revision": counter.to_string(),
        "sync_state": "current", "assignments": []})
}

fn cutoff() -> Instant {
    Instant::now() + Duration::from_secs(3)
}

struct Rig {
    home: Arc<ScratchDir>,
    store: Arc<AbilityGrants>,
    reader: Arc<Reader>,
    lease: Lease,
    task: tokio::task::JoinHandle<()>,
}

impl Rig {
    fn new(peer: Peer, hardware: bool, identity: Option<&str>, limit: Option<usize>) -> Self {
        Self::with_records(peer, hardware, identity, limit, true)
    }

    fn with_records(
        peer: Peer,
        hardware: bool,
        identity: Option<&str>,
        limit: Option<usize>,
        records_opened: bool,
    ) -> Self {
        let home = Arc::new(ScratchDir::new("mail-reader"));
        Self::at_home(home, peer, hardware, identity, limit, records_opened)
    }

    fn at_home(
        home: Arc<ScratchDir>,
        peer: Peer,
        hardware: bool,
        identity: Option<&str>,
        limit: Option<usize>,
        records_opened: bool,
    ) -> Self {
        let store = Arc::new(AbilityGrants::at_data_home(
            home.path(),
            hardware.then(|| "synthetic-hardware".into()),
        ));
        store.mail_call_records_opened(records_opened).unwrap();
        Self::attach(home, store, peer, identity, limit)
    }

    fn attach(
        home: Arc<ScratchDir>,
        store: Arc<AbilityGrants>,
        peer: Peer,
        identity: Option<&str>,
        limit: Option<usize>,
    ) -> Self {
        Self::attach_mark(home, store, peer, identity, limit, None, true)
    }

    fn attach_mark(
        home: Arc<ScratchDir>,
        store: Arc<AbilityGrants>,
        peer: Peer,
        identity: Option<&str>,
        limit: Option<usize>,
        mark: Option<MailListMark>,
        open: bool,
    ) -> Self {
        let (reader, lease, published) =
            Reader::attach(&store, Arc::new(peer), identity, limit, mark).unwrap();
        let task = tokio::spawn({
            let reader = Arc::clone(&reader);
            async move { reader.drive_inventory(published).await }
        });
        if open {
            lease.update(Update::Opened);
        }
        Self {
            home,
            store,
            reader,
            lease,
            task,
        }
    }

    async fn result(&self, owner: &str) -> Result<Permit, GuardRefusal> {
        self.store.fresh_mail_answer(owner, cutoff()).await
    }

    async fn refresh(&self, event: Update) -> Option<Arc<Inventory>> {
        self.lease.update(event);
        self.snapshot().await
    }

    async fn snapshot(&self) -> Option<Arc<Inventory>> {
        let stamp = *self.reader.lease.borrow();
        timeout_at(cutoff(), self.reader.get_inventory(stamp, None))
            .await
            .unwrap()
    }

    fn persist(&self) {
        self.store.write_mail_registry_state().unwrap();
    }

    fn files(&self) -> std::path::PathBuf {
        cerebellum_core::format_floor::module_directory(self.home.path()).join("mail-restrictions")
    }

    fn saved(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.files().join("limits.json")).unwrap()).unwrap()
    }

    async fn ready(&self, owner: &str) -> bool {
        let stamp = *self.reader.lease.borrow();
        let inventory = self.snapshot().await.unwrap();
        let live = self.reader.live(stamp, owner, cutoff()).await.unwrap();
        self.store.check_mail_files().unwrap();
        self.store
            .mail_confirmation_ready(owner, (stamp, &inventory, &live))
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

const FROZEN: &[(&str, &[u8], &str)] = &[
    (
        "restrictions",
        include_bytes!("fixtures/restrictions.json"),
        "afd63468c4b699fbc900f4685acf9905eae95927524b1c3463d7982c242770b2",
    ),
    (
        "access",
        include_bytes!("fixtures/access.json"),
        "3ca501d41d09fbd135e5ffa7e5639d8c62bae237df925ac777b5ccb82dfc59fc",
    ),
    (
        "elsewhere",
        include_bytes!("fixtures/access-elsewhere.json"),
        "c34c2400922ce01354b5c390f1a627f98967ae2882a51fb2054a0a20dc15bc2e",
    ),
    (
        "unrestricted",
        include_bytes!("fixtures/access-unrestricted.json"),
        "bd0db0facfd8f1f643f8686114951f4a5a2f06b0b577044ed8e60019554d993c",
    ),
    (
        "page1",
        include_bytes!("fixtures/restrictions-page-1.json"),
        "bf88f95ded47d8d59b463aed6474fffe32dbfb5758959845e3c218a0b40f6d50",
    ),
    (
        "page2",
        include_bytes!("fixtures/restrictions-page-2.json"),
        "bb2aa8f894270283a7334711f63816d87833a5586ce47da5575b866a82387cee",
    ),
    (
        "ack",
        include_bytes!("fixtures/restriction-ack-cerebellum.json"),
        "415c03694e703508e85c11d616f22b31c993752b94ea9d5ca04c5680cae0cc17",
    ),
    (
        "lift",
        include_bytes!("fixtures/restrictions-after-lift.json"),
        "65f9a8a7eaf792cfb61393fcb40a7f669107b27758bf305ceae48a366517ff91",
    ),
    (
        "access-lift",
        include_bytes!("fixtures/access-after-lift.json"),
        "9ece2340d2d0dc72b9aff4aa84830c13d2cb6faa7454f1b5852f0b17354ad8c8",
    ),
    (
        "re-restricted",
        include_bytes!("fixtures/restrictions-re-restricted.json"),
        "e9b3bbf30e3ac09c1cacee64757ec0ad487cbd841fb733c1bdcabdb8da3698fb",
    ),
    (
        "shared",
        include_bytes!("fixtures/restrictions-shared.json"),
        "4d398f92511ef4e6115689447741fcfb0f4108d0eb75ff99d3d9dbde7dfbfaf0",
    ),
    (
        "offline",
        include_bytes!("fixtures/restrictions-offline.json"),
        "e28bce61d12f60778b4153403705989a532361bc2ea0271e174ef3b4aff1034c",
    ),
];

fn recorded(name: &str) -> Value {
    let (_, bytes, digest) = FROZEN.iter().find(|(file, _, _)| *file == name).unwrap();
    assert_eq!(format!("{:x}", Sha256::digest(bytes)), *digest, "{name}");
    serde_json::from_slice(bytes).unwrap()
}

fn recorded_result(name: &str) -> Value {
    recorded(name)["reply"]["result"].clone()
}

fn page(peer: &Peer, params: Value, result: Value) {
    peer.0
        .lock()
        .unwrap()
        .inventory
        .push_back((params, Reply::Body(result)));
}

#[tokio::test]
async fn u4_r1_recordings_opaque_cursor_and_exact_restriction_revision() {
    for (name, _, _) in FROZEN {
        recorded(name);
    }
    for opaque in [false, true] {
        let peer = Peer::default();
        let mut first = recorded("page1");
        let mut second = recorded("page2");
        if opaque {
            let token = json!("lookup:opaque/token");
            first["reply"]["result"]["next_cursor"] = token.clone();
            second["request"]["params"]["cursor"] = token;
        }
        for recording in [first, second] {
            page(
                &peer,
                recording["request"]["params"].clone(),
                recording["reply"]["result"].clone(),
            );
        }
        peer.access(A, recorded_result("access"));
        let rig = Rig::new(peer.clone(), false, Some(ID), Some(1));
        let rows = rig.snapshot().await.unwrap();
        assert_eq!(rows.owners_for_test().len(), 2);
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        rig.persist();
        assert!(rig.ready(A).await);
        peer.access(A, recorded_result("elsewhere"));
        assert!(rig.ready(A).await);
        let mut wrong = recorded_result("access");
        wrong["restriction_revision"] = wrong["assignments"][0]["revision"].clone();
        peer.access(A, wrong);
        assert!(!rig.ready(A).await);
        assert_eq!(peer.count(ACK), 0);
    }
}

#[tokio::test]
async fn u3_u4_only_complete_ordered_current_inventories_are_evidence() {
    let first = |cursor: Value| {
        let mut page = inventory(11, &[(A, 1, true)]);
        page["next_cursor"] = cursor;
        page
    };
    for bad in [
        first(Value::Null),
        first(json!(9)),
        first(json!("")),
        inventory(11, &[(A, 1, true), (B, 1, true)]),
        inventory(11, &[(A, 0, true)]),
        {
            let mut p = first(json!("cursor"));
            p["restrictions"] = json!([]);
            p
        },
        {
            let mut p = first(json!("cursor"));
            p["sync_state"] = json!("stale");
            p
        },
        {
            let mut p = first(json!("cursor"));
            p["restrictions"][0]["restriction_revision"] = json!("01");
            p
        },
    ] {
        let peer = Peer::default();
        page(&peer, json!({"limit":1}), bad);
        assert!(wire::read_inventory(&peer, cutoff(), Some(1))
            .await
            .is_none());
    }
    for bad in [
        inventory(11, &[(A, 1, true)]),
        inventory(11, &[("0", 1, true)]),
    ] {
        let peer = Peer::default();
        page(&peer, json!({"limit":1}), first(json!("cursor")));
        page(&peer, json!({"limit":1,"cursor":"cursor"}), bad);
        assert!(wire::read_inventory(&peer, cutoff(), Some(1))
            .await
            .is_none());
    }
    let peer = Peer::default();
    page(&peer, json!({"limit":1}), first(json!("token")));
    for (previous, owner, token) in [("token", B, "different"), ("different", C, "token")] {
        let mut next = inventory(11, &[(owner, 1, true)]);
        next["next_cursor"] = json!(token);
        page(&peer, json!({"limit":1,"cursor":previous}), next);
    }
    assert!(wire::read_inventory(&peer, cutoff(), Some(1))
        .await
        .is_none());
    let peer = Peer::default();
    page(&peer, json!({"limit":1}), first(json!("cursor")));
    page(
        &peer,
        json!({"limit":1,"cursor":"cursor"}),
        inventory(12, &[(B, 1, true)]),
    );
    page(&peer, json!({"limit":1}), inventory(12, &[(C, 1, true)]));
    let completed = wire::read_inventory(&peer, cutoff(), Some(1))
        .await
        .unwrap();
    assert_eq!(completed.owners_for_test()[0], C);
    assert_eq!(peer.count(RESTRICTIONS), 3);
    assert_eq!(peer.0.lock().unwrap().dropped_routes, 2);
}

#[tokio::test(start_paused = true)]
async fn u5_each_silent_read_closes_its_route_at_the_absolute_budget() {
    let peer = Peer::default();
    {
        let mut script = peer.0.lock().unwrap();
        script.default_inventory = Some(Reply::Silent);
        script.access.insert(A.to_owned(), Reply::Silent);
    }
    let start = Instant::now();
    let deadline = start + CHECK_READ_BUDGET;
    let (inventory, access) = tokio::join!(
        wire::read_inventory(&peer, deadline, None),
        wire::read_access(&peer, A, deadline)
    );
    assert_eq!(Instant::now() - start, CHECK_READ_BUDGET);
    assert!(inventory.is_none() && access.is_none());
    assert_eq!(peer.0.lock().unwrap().dropped_routes, 2);
}

#[tokio::test]
async fn u5_quiet_inventory_is_shared_and_failed_refresh_outlives_the_first_waiter() {
    let peer = Peer::default();
    peer.inventory(inventory(4, &[]));
    peer.access(B, recorded_result("unrestricted"));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    assert!(rig.snapshot().await.is_some());
    assert!(rig.result(B).await.is_ok());
    assert!(rig.result(B).await.is_ok());
    assert_eq!(peer.count(RESTRICTIONS), 1);

    peer.0.lock().unwrap().default_inventory = Some(Reply::Refused);
    assert!(rig.refresh(Update::MarkerChanged).await.is_none());
    let gate = Arc::new(Notify::new());
    peer.0.lock().unwrap().default_inventory =
        Some(Reply::Held(Arc::clone(&gate), inventory(4, &[])));
    let reader = Arc::clone(&rig.reader);
    let waiter = tokio::spawn(async move { reader.lookup(B, cutoff()).await });
    timeout_at(cutoff(), async {
        while peer.count(RESTRICTIONS) < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    waiter.abort();
    gate.notify_one();
    assert!(rig.result(B).await.is_ok());
    assert_eq!(peer.count(RESTRICTIONS), 3);
}

#[tokio::test]
async fn r2_zero_is_only_a_matching_never_listed_owner() {
    for (position, rows, revision, restricted, expected) in [
        (4, vec![], 0, false, None),
        (5, vec![], 0, false, Some(UNKNOWN)),
        (4, vec![(B, 0, false)], 0, false, Some(UNKNOWN)),
        (4, vec![], 2, false, Some(UNKNOWN)),
        (4, vec![], 0, true, Some(UNKNOWN)),
    ] {
        let peer = Peer::default();
        peer.inventory(inventory(position, &rows));
        let mut live = recorded_result("unrestricted");
        live["restriction_revision"] = json!(revision.to_string());
        live["broad_access_restricted"] = json!(restricted);
        peer.access(B, live);
        let rig = Rig::new(peer, true, Some(ID), None);
        assert_eq!(rig.result(B).await.err(), expected);
        rig.persist();
        assert!(!rig.files().exists());
    }
}

#[tokio::test]
async fn u1_u2_u7_identity_residence_assignments_and_restart() {
    for (identity, hardware, residence, expected) in [
        (None, true, "here", HARD),
        (Some("bad"), true, "here", HARD),
        (Some(ID), false, "here", UNKNOWN),
        (Some(ID), true, "elsewhere", HARD),
        (Some(ID), true, "moving", UNKNOWN),
        (Some(ID), true, "unknown", UNKNOWN),
        (Some(ID), true, "not-a-residence", UNKNOWN),
    ] {
        let peer = Peer::default();
        peer.inventory(inventory(4, &[]));
        peer.access(B, access(4, 0, false, residence, 0));
        let rig = Rig::new(peer, hardware, identity, None);
        assert_eq!(rig.result(B).await.err(), Some(expected));
    }
    let peer = Peer::default();
    peer.inventory(inventory(4, &[]));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    for value in [
        Some(json!([{"state":"active"}])),
        Some(json!([{"state":"pending"}])),
        Some(json!({})),
        None,
    ] {
        let mut live = access(4, 0, false, "here", 0);
        if let Some(value) = value {
            live["assignments"] = value;
        } else {
            live.as_object_mut().unwrap().remove("assignments");
        }
        peer.access(B, live);
        assert_eq!(rig.result(B).await.err(), Some(UNKNOWN));
    }
    let peer = Peer::default();
    peer.inventory(inventory(4, &[(A, 2, true)]));
    let mut live = access(4, 2, true, "here", 0);
    live.as_object_mut().unwrap().remove("assignments");
    peer.access(A, live);
    let rig = Rig::new(peer.clone(), false, Some(ID), None);
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
    rig.persist();
    assert!(rig.ready(A).await);
    let restarted = AbilityGrants::at_data_home(rig.home.path(), None);
    restarted.check_mail_files().unwrap();
    assert_eq!(restarted.mail_refusal(A), LIMITED);
}

#[tokio::test]
async fn u8_u9_one_current_true_is_enforced_and_absence_cannot_lift_it() {
    for in_inventory in [false, true] {
        let peer = Peer::default();
        peer.inventory(inventory(4, &[]));
        peer.access(B, access(4, 0, false, "here", 0));
        let rig = Rig::new(peer.clone(), true, Some(ID), None);
        assert!(rig.result(B).await.is_ok());
        rig.persist();
        assert!(!rig.files().exists());
        if in_inventory {
            peer.inventory(inventory(5, &[(A, 2, true)]));
            rig.refresh(Update::MarkerChanged).await.unwrap();
        } else {
            peer.access(A, access(4, 2, true, "here", 0));
        }
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        rig.persist();
        assert_eq!(rig.saved()["decisions"][0]["restriction_revision"], "2");
        for (next, live) in [
            (inventory(6, &[]), access(6, 0, false, "here", 0)),
            (inventory(7, &[]), access(7, 3, false, "here", 0)),
            (
                inventory(8, &[(A, 2, false)]),
                access(8, 2, false, "here", 0),
            ),
            (
                inventory(9, &[(A, 1, false)]),
                access(9, 1, false, "here", 0),
            ),
        ] {
            peer.inventory(next);
            peer.access(A, live);
            rig.refresh(Update::MarkerChanged).await.unwrap();
            assert_eq!(rig.result(A).await.err(), Some(LIMITED));
            assert!(!rig.ready(A).await);
        }
        let reopened = AbilityGrants::at_data_home(rig.home.path(), None);
        reopened.check_mail_files().unwrap();
        assert_eq!(reopened.mail_refusal(A), LIMITED);
    }
}

#[tokio::test]
async fn u10_u11_lower_true_and_unpaired_high_false_retire_earlier_work() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 1, false)]));
    peer.access(A, access(1, 1, false, "here", 0));
    let mut rig = Rig::new(peer.clone(), true, Some(ID), None);
    let original = rig
        .store
        .admit_registry_test(rig.result(A).await.ok().unwrap())
        .ok()
        .unwrap();
    let mut higher = inventory(2, &[(A, 3, false)]);
    let mut access_forcing_refresh = access(2, 1, false, "here", 0);
    peer.inventory(higher.clone());
    peer.access(A, access_forcing_refresh.clone());
    assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
    rig.persist();
    assert_eq!(rig.saved()["decisions"][0]["restriction_revision"], "1");

    peer.inventory(inventory(1, &[(A, 1, false)]));
    peer.access(A, access(1, 1, false, "here", 0));
    assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
    // Drop the retired generation so the actual lift can be published.
    drop(original);
    peer.inventory(higher.clone());
    peer.access(A, access(2, 3, false, "here", 0));
    assert!(rig.result(A).await.is_ok());
    assert!(rig.ready(A).await);

    peer.access(A, access(2, 2, true, "here", 0));
    assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
    rig.persist();
    assert_eq!(rig.saved()["decisions"][0]["restriction_revision"], "3");
    peer.access(A, access(2, 3, false, "here", 0));
    assert!(rig.result(A).await.is_ok());

    // Close the first owner's file handles before the restarted owner can replace the files.
    let home = Arc::clone(&rig.home);
    rig.task.abort();
    let _ = (&mut rig.task).await;
    drop(rig);
    // The restarted grant owner proves its sole row, not a permission from disk.
    let store = Arc::new(AbilityGrants::at_data_home(
        home.path(),
        Some("hardware".into()),
    ));
    store.mail_call_records_opened(true).unwrap();
    let (reader, lease, snapshots) =
        Reader::attach(&store, Arc::new(peer.clone()), Some(ID), None, None).unwrap();
    let handle = tokio::spawn(async move { reader.drive_inventory(snapshots).await });
    lease.update(Update::Opened);
    higher["log_position"] = json!("4");
    access_forcing_refresh["log_position"] = json!("4");
    access_forcing_refresh["broad_access_restricted"] = json!(true);
    peer.inventory(higher);
    peer.access(A, access_forcing_refresh);
    assert_eq!(
        store.fresh_mail_answer(A, cutoff()).await.err(),
        Some(UNKNOWN)
    );
    peer.access(A, access(4, 3, false, "here", 0));
    store.write_mail_registry_state().unwrap();
    assert!(store.fresh_mail_answer(A, cutoff()).await.is_ok());
    handle.abort();
}

#[tokio::test]
async fn u12_residence_conflicts_restrict_without_latching_or_making_a_false_pair() {
    for (residence, revision) in [("here", 1), ("elsewhere", 2)] {
        let peer = Peer::default();
        peer.inventory(inventory(1, &[]));
        peer.access(A, access(1, 0, false, "here", 2));
        let rig = Rig::new(peer.clone(), true, Some(ID), None);
        let original = rig
            .store
            .admit_registry_test(rig.result(A).await.ok().unwrap())
            .ok()
            .unwrap();
        peer.access(A, access(1, 0, false, "moving", 2));
        assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
        peer.access(A, access(1, 0, false, "here", 2));
        let current = rig.result(A).await.ok().unwrap();
        assert_eq!(
            rig.store
                .try_mail_release(&original, &current, "old", |_| unreachable!())
                .err(),
            Some(UNKNOWN)
        );
        peer.access(A, access(1, 1, true, residence, revision));
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        rig.persist();
        assert_eq!(rig.saved()["decisions"][0]["restriction_revision"], "1");
        assert!(!rig.ready(A).await);
    }
}

#[tokio::test]
async fn o1_o2_and_o5_recheck_at_the_synthetic_queue_and_isolate_drains() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    for owner in [A, B] {
        peer.access(owner, access(1, 0, false, "here", 0));
    }
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    let a = rig
        .store
        .admit_registry_test(rig.result(A).await.ok().unwrap())
        .ok()
        .unwrap();
    let b = rig
        .store
        .admit_registry_test(rig.result(B).await.ok().unwrap())
        .ok()
        .unwrap();
    rig.store.fail_first_mail_limits_write(true);
    peer.access(A, access(1, 1, true, "here", 0));
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
    assert!(rig.store.write_mail_registry_state().is_err());
    assert!(rig.files().join("format-floor.json").exists());
    assert!(!rig.files().join("limits.json").exists());
    let (queue, mut sent) = tokio::sync::mpsc::channel(1);
    let before_marker = rig.result(B).await.ok().unwrap();
    rig.store
        .try_mail_release(&b, &before_marker, "allowed", |frame| {
            queue.try_send(frame.ok().unwrap()).unwrap()
        })
        .unwrap()
        .unwrap();
    assert_eq!(sent.try_recv().unwrap(), "allowed");

    rig.store.fail_first_mail_limits_write(false);
    peer.inventory(inventory(2, &[(A, 1, true), (C, 1, true)]));
    peer.access(A, access(2, 1, true, "here", 0));
    peer.access(B, access(2, 0, false, "here", 0));
    peer.access(C, access(2, 1, true, "here", 0));
    for event in [Update::MarkerChanged, Update::KeyDeleted, Update::Reset] {
        rig.refresh(event).await.unwrap();
        assert_eq!(
            rig.store
                .try_mail_release(&b, &before_marker, "stale", |_| unreachable!())
                .err(),
            Some(UNKNOWN)
        );
        let current = rig.result(B).await.ok().unwrap();
        rig.store
            .try_mail_release(&b, &current, "refreshed", |frame| {
                queue.try_send(frame.ok().unwrap()).unwrap()
            })
            .unwrap()
            .unwrap();
        assert_eq!(sent.try_recv().unwrap(), "refreshed");
    }
    rig.persist();
    assert!(!rig.ready(A).await);
    assert!(rig.ready(C).await);
    peer.0
        .lock()
        .unwrap()
        .access
        .insert(A.into(), Reply::Silent);
    let reader = Arc::clone(&rig.reader);
    let slow = tokio::spawn(async move { reader.lookup(A, cutoff()).await });
    assert!(rig.result(B).await.is_ok());
    assert!(rig.ready(C).await);
    slow.abort();
    drop(a);
    peer.access(A, access(2, 1, true, "here", 0));
    assert!(rig.ready(A).await);

    rig.lease.update(Update::Closed);
    assert_eq!(rig.result(B).await.err(), Some(UNKNOWN));
    rig.refresh(Update::Opened).await.unwrap();
    let fresh = rig.result(B).await.ok().unwrap();
    assert_eq!(
        rig.store
            .try_mail_release(&b, &fresh, "retired", |_| unreachable!())
            .err(),
        Some(UNKNOWN)
    );
    drop(b);
    assert_eq!(peer.count(ACK), 0);
}

#[tokio::test]
async fn r1_ack_decoding_has_no_path_back_to_either_verdict() {
    let peer = Peer::default();
    peer.inventory(inventory(11, &[(A, 1, true)]));
    peer.access(A, recorded_result("access"));
    peer.access(B, access(11, 0, false, "here", 0));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();
    for (reply, expected) in [
        (recorded("ack")["reply"].clone(), true),
        (
            json!({"result":{"acked":true,"restriction_revision":"2"}}),
            false,
        ),
        (
            json!({"result":{"acked":"true","restriction_revision":"1"}}),
            false,
        ),
        (
            json!({"result":{"acked":true,"restriction_revision":"01"}}),
            false,
        ),
        (json!({"error":{"code":"unknown_method"}}), false),
        (
            json!({"error":{},"result":{"acked":true,"restriction_revision":"1"}}),
            false,
        ),
    ] {
        assert!(rig.result(B).await.is_ok());
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        let decoded = decode_response(ACK, &serde_json::to_vec(&reply).unwrap());
        assert_eq!(
            decoded.is_ok_and(
                |value| crate::ability_grants::mail_limit::replies::acknowledged(
                    &value,
                    NonZeroU64::MIN
                )
            ),
            expected
        );
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        assert!(rig.result(B).await.is_ok());
    }
    assert_eq!(peer.count(ACK), 0);
}

fn row(owner: &str, revision: u64, restricted: bool) -> (String, NonZeroU64, bool) {
    (
        owner.to_owned(),
        NonZeroU64::new(revision).unwrap(),
        restricted,
    )
}

#[tokio::test]
async fn d3_and_d9_quiet_repair_and_first_writer_identity() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 1, true)]));
    peer.access(A, access(1, 1, true, "here", 0));
    peer.access(B, access(1, 0, false, "here", 0));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.store.fail_first_mail_limits_write(true);
    assert!(rig.store.write_mail_registry_state().is_err());
    assert!(rig.result(B).await.is_ok());
    let floor = rig.files().join("format-floor.json");
    let copy = std::fs::read(&floor).unwrap();
    std::fs::rename(&floor, rig.files().join("old-floor")).unwrap();
    std::fs::write(&floor, copy).unwrap();
    assert_eq!(rig.result(B).await.err(), Some(UNKNOWN));
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
    rig.store.fail_first_mail_limits_write(false);
    rig.persist();
    assert!(rig.result(B).await.is_ok());

    std::fs::remove_file(&floor).unwrap();
    assert_eq!(rig.result(B).await.err(), Some(UNKNOWN));
    let writer = tokio::spawn({
        let reader = Arc::clone(&rig.reader);
        async move { reader.drive_writer().await }
    });
    timeout_at(cutoff(), async {
        while rig.result(B).await.is_err() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(rig.ready(A).await);
    writer.abort();
    let _ = writer.await;
    // Windows disallows renaming the pinned directory. The floor replacement
    // and repair above exercise loss of the file proof there.
    #[cfg(unix)]
    {
        std::fs::rename(rig.files(), rig.home.path().join("old-mail-files")).unwrap();
        assert_eq!(rig.result(B).await.err(), Some(UNKNOWN));
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        rig.persist();
        assert!(rig.result(B).await.is_ok());
    }
    assert_eq!(peer.count(RESTRICTIONS), 1);
    assert_eq!(peer.count(ACK), 0);
}

#[tokio::test]
async fn d11_watch_loss_abandons_a_written_lift_without_forgetting_highest_seen() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 1, true)]));
    peer.access(A, access(1, 1, true, "here", 0));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();

    peer.inventory(inventory(2, &[(A, 4, false)]));
    peer.access(A, access(2, 4, false, "here", 0));
    rig.refresh(Update::MarkerChanged).await.unwrap();
    let (at_sync, paused) = tokio::sync::oneshot::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    rig.store.after_mail_sync_for_test(move || {
        at_sync.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let writer = tokio::spawn({
        let reader = Arc::clone(&rig.reader);
        async move { reader.lookup(A, cutoff()).await }
    });
    timeout_at(cutoff(), paused).await.unwrap().unwrap();
    assert_eq!(rig.saved()["decisions"][0]["restricted"], false);
    rig.lease.update(Update::Closed);
    resume.send(()).unwrap();
    assert_eq!(writer.await.unwrap().err(), Some(LIMITED));
    let reopened = AbilityGrants::at_data_home(rig.home.path(), None);
    reopened.check_mail_files().unwrap();
    assert_eq!(reopened.mail_refusal(A), UNKNOWN);
    // This probe pins its own limits snapshot. Close it before the live owner writes again.
    drop(reopened);

    peer.inventory(inventory(3, &[(A, 3, true)]));
    peer.access(A, access(3, 3, true, "here", 0));
    rig.refresh(Update::Opened).await.unwrap();
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
    rig.persist();
    assert_eq!(rig.saved()["decisions"][0]["restriction_revision"], "3");
    assert_eq!(rig.saved()["decisions"][0]["restricted"], true);
    assert!(!rig.ready(A).await);
}

#[tokio::test]
async fn d12_rebuild_holds_an_unverified_or_undrained_lift_closed() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 1, true), (B, 1, false)]));
    peer.access(A, access(1, 1, true, "here", 0));
    peer.access(B, access(1, 1, false, "here", 0));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    let hold = rig
        .store
        .admit_registry_test(rig.result(B).await.ok().unwrap())
        .ok()
        .unwrap();
    std::fs::remove_file(rig.files().join("limits.json")).unwrap();
    peer.inventory(inventory(2, &[(A, 2, false), (B, 2, false), (C, 1, true)]));
    peer.access(B, access(2, 2, false, "here", 0));
    peer.access(C, access(2, 1, true, "here", 0));
    rig.refresh(Update::MarkerChanged).await.unwrap();
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
    assert_eq!(rig.result(B).await.err(), Some(UNKNOWN));
    rig.persist();
    let before = rig.saved();
    assert_eq!(
        before["decisions"][0],
        json!({"agent_id":A,"restriction_revision":"1","restricted":true})
    );
    assert_eq!(
        before["decisions"][1],
        json!({"agent_id":B,"restriction_revision":"1","restricted":false})
    );
    assert!(rig.ready(C).await);
    assert!(!rig.ready(B).await);
    drop(hold);
    peer.access(A, access(2, 2, false, "here", 0));
    assert!(rig.result(A).await.is_ok());
    assert!(rig.result(B).await.is_ok());
    assert_eq!(rig.saved()["decisions"][0]["restricted"], false);
    assert_eq!(rig.saved()["decisions"][1]["restriction_revision"], "2");
    for (name, bytes) in [
        ("limits.json", b"junk".as_slice()),
        ("format-floor.json", b"{}".as_slice()),
    ] {
        std::fs::write(rig.files().join(name), bytes).unwrap();
        assert_eq!(rig.result(B).await.err(), Some(HARD));
        assert_eq!(rig.result(C).await.err(), Some(LIMITED));
        rig.persist();
        assert_eq!(std::fs::read(rig.files().join(name)).unwrap(), bytes);
    }
}

#[tokio::test]
async fn d15_foreign_rows_never_lift_or_make_a_lower_revision_ready_even_after_reconnect() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 3, true)]));
    peer.access(A, access(1, 3, true, "here", 0));
    peer.access(C, access(1, 0, false, "here", 0));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();
    assert!(rig.ready(A).await);
    let limits = rig.files().join("limits.json");
    for replacement in [
        vec![row(B, 1, true)],
        vec![row(A, 5, false), row(B, 1, true)],
    ] {
        std::fs::write(&limits, AbilityGrants::test_mail_limits_bytes(replacement)).unwrap();
        assert_eq!(rig.result(C).await.err(), Some(UNKNOWN));
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        assert_eq!(rig.result(B).await.err(), Some(LIMITED));
        rig.persist();
        assert_eq!(
            rig.saved()["decisions"][0],
            json!({"agent_id":A,"restriction_revision":"3","restricted":true})
        );
        assert!(rig.result(C).await.is_ok());
    }
    assert!(!rig.ready(A).await);
    rig.lease.update(Update::Closed);
    rig.refresh(Update::Opened).await.unwrap();
    assert!(!rig.ready(A).await);
    let reopened = AbilityGrants::at_data_home(rig.home.path(), None);
    reopened.check_mail_files().unwrap();
    assert_eq!(reopened.mail_refusal(A), LIMITED);
    assert_eq!(peer.count(ACK), 0);
}

#[tokio::test]
async fn u3_answers_started_before_an_invalidation_cannot_install_a_true() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    let gate = Arc::new(Notify::new());
    peer.0.lock().unwrap().access.insert(
        A.into(),
        Reply::Held(Arc::clone(&gate), access(1, 2, true, "here", 0)),
    );
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    let reader = Arc::clone(&rig.reader);
    let delayed = tokio::spawn(async move { reader.lookup(A, cutoff()).await });
    timeout_at(cutoff(), async {
        while peer.count(ACCESS) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    peer.inventory(inventory(2, &[]));
    peer.access(A, access(2, 0, false, "here", 0));
    rig.lease.update(Update::MarkerChanged);
    gate.notify_one();
    assert!(delayed.await.unwrap().is_ok());
    rig.persist();
    assert!(!rig.files().exists());
}

#[tokio::test]
async fn l1_recorded_lift_is_usable_but_mismatched_true_does_not_confirm() {
    let peer = Peer::default();
    peer.inventory(inventory(11, &[(A, 1, true)]));
    peer.access(A, recorded_result("access"));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
    rig.persist();
    peer.inventory(recorded_result("lift"));
    peer.access(A, recorded_result("access-lift"));
    rig.refresh(Update::MarkerChanged).await.unwrap();
    assert!(rig.result(A).await.is_ok());
    assert!(rig.ready(A).await);
    peer.inventory(recorded_result("re-restricted"));
    peer.access(A, recorded_result("access"));
    rig.refresh(Update::MarkerChanged).await.unwrap();
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
    rig.persist();
    assert!(!rig.ready(A).await);
    assert_eq!(rig.saved()["decisions"][0]["restriction_revision"], "3");
    // The true at revision 3 has no matching recording of mail.access.
    peer.access(A, access(11, 3, true, "here", 0));
    assert!(rig.ready(A).await);
}

#[tokio::test]
async fn l2_a_lift_is_applied_and_ready_without_hardware_or_local_residence() {
    for (hardware, residence, refusal) in [(false, "here", UNKNOWN), (true, "elsewhere", HARD)] {
        let peer = Peer::default();
        peer.inventory(inventory(1, &[(A, 1, true)]));
        peer.access(A, access(1, 1, true, residence, 0));
        let rig = Rig::new(peer.clone(), hardware, Some(ID), None);
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        rig.persist();
        peer.inventory(inventory(2, &[(A, 2, false)]));
        rig.refresh(Update::MarkerChanged).await.unwrap();
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        assert_eq!(rig.saved()["decisions"][0]["restricted"], true);
        peer.access(A, access(2, 2, false, residence, 0));
        assert_eq!(rig.result(A).await.err(), Some(refusal));
        assert_eq!(rig.saved()["decisions"][0]["restricted"], false);
        assert!(rig.ready(A).await);
        assert_eq!(peer.count(ACK), 0);
    }
}

#[tokio::test]
async fn d15_a_foreign_false_only_file_does_not_supply_an_applied_decision() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    peer.access(B, access(1, 0, false, "here", 0));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    assert!(rig.result(B).await.is_ok());
    std::fs::create_dir_all(rig.files()).unwrap();
    let limits = rig.files().join("limits.json");
    let floor = rig.files().join("format-floor.json");
    std::fs::write(&floor, br#"{"version":1,"floors":{"mail-restriction":1}}"#).unwrap();
    let foreign = AbilityGrants::test_mail_limits_bytes(vec![row(A, 5, false)]);
    std::fs::write(&limits, &foreign).unwrap();
    assert_eq!(rig.result(B).await.err(), Some(UNKNOWN));
    rig.persist();
    assert_eq!(std::fs::read(&limits).unwrap(), foreign);
    std::fs::remove_file(&limits).unwrap();
    rig.persist();
    assert!(!limits.exists());
    assert_eq!(rig.result(B).await.err(), Some(UNKNOWN));

    peer.inventory(inventory(2, &[(A, 5, false)]));
    peer.access(B, access(2, 0, false, "here", 0));
    rig.refresh(Update::MarkerChanged).await.unwrap();
    rig.persist();
    assert_eq!(rig.saved()["decisions"], json!([]));
    assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
    assert!(rig.result(B).await.is_ok());
    assert_eq!(peer.count(ACK), 0);
}
