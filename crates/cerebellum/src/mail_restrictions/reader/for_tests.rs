use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    future::pending,
    num::NonZeroU64,
    sync::Mutex,
    time::Duration,
};
use tokio::time::timeout_at;

use crate::{
    ability_catalog::{
        reader::{CallError, CatalogOpener, CatalogReadReply, CatalogReadRoute},
        route::{decode_response, OpenedAck, OpenedRoute, PreparedAck},
    },
    mail_restrictions::{ACCESS, ACK, RESTRICTIONS},
};

use super::*;

mod offline;
pub(crate) use offline::{
    live_reply, mark_file, marked_rig_at, membership, offline, reached, seed_read, MEMBER,
};
mod source_support;
pub(crate) use source_support::SourceRegistry;

pub(crate) const ID: &str = "01010101010101010101010101010101";
pub(crate) const A: &str = "agent_0123456789abcdef";
pub(crate) const B: &str = "agent_2123456789abcdef";
pub(crate) const C: &str = "agent_3123456789abcdef";
pub(crate) const UNKNOWN: GuardRefusal = GuardRefusal::MailLimitUnknown { retryable: true };
pub(crate) const HARD: GuardRefusal = GuardRefusal::MailLimitUnknown { retryable: false };
pub(crate) const LIMITED: GuardRefusal = GuardRefusal::MailLimited;

#[derive(Clone)]
pub(crate) enum Reply {
    Body(Value),
    Refused,
    HubNotReady,
    Silent,
    Held(Arc<Notify>, Value),
    Lost,
    Envelope(Value),
}

#[derive(Default)]
pub(crate) struct Script {
    pub(crate) inventory: VecDeque<(Value, Reply)>,
    pub(crate) default_inventory: Option<Reply>,
    pub(crate) access: BTreeMap<String, Reply>,
    pub(crate) next_access: BTreeMap<String, VecDeque<Reply>>,
    pub(crate) ack: BTreeMap<String, Reply>,
    pub(crate) ack_open_gate: Option<Arc<Notify>>,
    pub(crate) ack_opened: usize,
    pub(crate) calls: Vec<(&'static str, Value)>,
    pub(crate) dropped_routes: usize,
}

#[derive(Clone, Default)]
pub(crate) struct Peer(pub(crate) Arc<Mutex<Script>>);

impl Peer {
    pub(crate) fn inventory(&self, inventory: Value) {
        self.0.lock().unwrap().default_inventory = Some(Reply::Body(inventory));
    }

    pub(crate) fn access(&self, owner: &str, reply: Value) {
        self.0
            .lock()
            .unwrap()
            .access
            .insert(owner.to_owned(), Reply::Body(reply));
    }

    pub(crate) fn count(&self, method: &str) -> usize {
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

pub(crate) fn inventory(position: u64, rows: &[(&str, u64, bool)]) -> Value {
    let rows: Vec<_> = rows.iter().map(|(owner, revision, restricted)| json!({
        "agent_id": owner, "restriction_revision": revision.to_string(), "broad_access_restricted": restricted,
    })).collect();
    json!({"restrictions": rows, "log_position": position.to_string(), "sync_state": "current"})
}

pub(crate) fn access(
    position: u64,
    revision: u64,
    restricted: bool,
    residence: &str,
    counter: u64,
) -> Value {
    json!({"log_position": position.to_string(), "restriction_revision": revision.to_string(),
        "broad_access_restricted": restricted, "residence": residence, "residence_revision": counter.to_string(),
        "sync_state": "current", "assignments": []})
}

pub(crate) fn cutoff() -> Instant {
    Instant::now() + Duration::from_secs(3)
}

pub(crate) struct Rig {
    pub(crate) home: Arc<ScratchDir>,
    pub(crate) store: Arc<AbilityGrants>,
    pub(super) reader: Arc<Reader>,
    pub(super) lease: Lease,
    pub(super) task: tokio::task::JoinHandle<()>,
}

impl Rig {
    pub(crate) fn new(
        peer: Peer,
        hardware: bool,
        identity: Option<&str>,
        limit: Option<usize>,
    ) -> Self {
        Self::with_records(peer, hardware, identity, limit, true)
    }

    pub(crate) fn with_records(
        peer: Peer,
        hardware: bool,
        identity: Option<&str>,
        limit: Option<usize>,
        records_opened: bool,
    ) -> Self {
        let home = Arc::new(ScratchDir::new("mail-reader"));
        Self::at_home(home, peer, hardware, identity, limit, records_opened)
    }

    pub(crate) fn at_home(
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

    pub(crate) fn attach(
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

    pub(crate) async fn result(&self, owner: &str) -> Result<Permit, GuardRefusal> {
        self.store.fresh_mail_answer(owner, cutoff()).await
    }

    #[cfg(all(app_commands_reviewed, mail_reviewed))]
    pub(crate) async fn confirm(&self, owner: &str) {
        let stamp = *self.reader.lease.borrow();
        self.reader.confirm_owner(stamp, owner, cutoff()).await;
    }

    #[cfg(all(app_commands_reviewed, mail_reviewed))]
    pub(crate) fn start_writer(&self) -> tokio::task::JoinHandle<()> {
        let reader = self.reader.clone();
        tokio::spawn(async move { reader.drive_writer().await })
    }

    #[cfg(all(app_commands_reviewed, mail_reviewed))]
    pub(crate) fn marker_update(&self) -> impl Fn() + Send + Sync + 'static {
        let lease = Lease(self.lease.0.clone());
        move || lease.update(Update::MarkerChanged)
    }

    #[cfg(all(app_commands_reviewed, mail_reviewed))]
    pub(crate) fn watch_updater(&self) -> impl Fn(Update) + Send + Sync + 'static {
        // The rig owns the watch; dropping the updater must not end it.
        let lease = Arc::clone(&self.lease.0);
        move |update| lease.update(update)
    }

    #[cfg(all(app_commands_reviewed, mail_reviewed))]
    pub(crate) async fn refresh_marker(&self) -> Option<()> {
        self.refresh(Update::MarkerChanged).await.map(|_| ())
    }

    pub(super) async fn refresh(&self, event: Update) -> Option<Arc<Inventory>> {
        self.lease.update(event);
        self.snapshot().await
    }

    pub(super) async fn snapshot(&self) -> Option<Arc<Inventory>> {
        let stamp = *self.reader.lease.borrow();
        timeout_at(cutoff(), self.reader.get_inventory(stamp, None))
            .await
            .unwrap()
    }

    pub(crate) fn persist(&self) {
        self.store.write_mail_registry_state().unwrap();
    }

    pub(crate) fn files(&self) -> std::path::PathBuf {
        cerebellum_core::format_floor::module_directory(self.home.path()).join("mail-restrictions")
    }

    pub(crate) fn saved(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.files().join("limits.json")).unwrap()).unwrap()
    }

    pub(crate) async fn ready(&self, owner: &str) -> bool {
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
