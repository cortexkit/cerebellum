use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cerebellum_core::dispatch::InFlightGuard;
use serde_json::Value;
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
use subc_protocol::Principal;

use super::super::card::fixtures::FixtureCard;
use super::super::double::{vector_result, Reply, DETACH_PENDING};
use super::super::features::CingulateFeatures;
use super::{
    CardKind, DeskSession, Ending, FileRegistryStore, LiveCall, RaisedCard, RegistryStore,
};
use crate::computer_grants::RouteLiveness;

pub fn legacy_card_kinds() -> impl Iterator<Item = CardKind> {
    CardKind::ALL
        .into_iter()
        .filter(|kind| *kind != CardKind::AbilityTurnOn)
}

/// A route a test can close while the inbound call is still in flight.
pub struct TestHold {
    open: AtomicBool,
    // LiveCall retains the route but only holds a weak reference to the guard.
    guard: Arc<InFlightGuard>,
}

impl TestHold {
    pub fn new(open: bool) -> Arc<Self> {
        use cerebellum_core::clock::FakeClock;
        use cerebellum_core::dispatch::DispatchTimingState;

        let clock = FakeClock::default();
        let timing = Arc::new(DispatchTimingState::new(&clock));
        Arc::new(Self {
            open: AtomicBool::new(open),
            guard: Arc::new(timing.enter(&clock)),
        })
    }

    pub fn close(&self) {
        self.open.store(false, Ordering::SeqCst);
    }

    pub fn guard(&self) -> &Arc<InFlightGuard> {
        &self.guard
    }
}

impl RouteLiveness for TestHold {
    fn route_open(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }

    fn conversation_open(&self) -> bool {
        self.route_open()
    }
}

pub fn stamp(scope_ref: &str, agent: Option<&str>) -> ScopeStamp {
    ScopeStamp::new(
        Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        scope_ref,
        3,
        ScopeKind::Head,
    )
    .with_attributes(ScopeAttributes::new().with_agent_id(agent.map(str::to_string)))
    .with_owner_authorized(true)
}

/// A live call on the given session, and the route a test can close to end it.
pub fn live_call(scope_ref: &str) -> (LiveCall, Arc<TestHold>) {
    live_call_for_stamp(&stamp(scope_ref, Some("agent-alf")))
}

pub fn live_call_for_stamp(stamp: &ScopeStamp) -> (LiveCall, Arc<TestHold>) {
    let hold = TestHold::new(true);
    let live = LiveCall::from_inbound(Some(stamp), &hold.guard, hold.clone()).unwrap();
    (live, hold)
}

pub fn answered() -> Value {
    vector_result("cerebellum-ref-answers-reply.json")["records"][0].clone()
}

pub fn pending() -> Value {
    vector_result("cerebellum-ref-await-reply.json")
}

/// Cingulate's served reply to the first `consent.detach` of a pending card.
pub fn detached() -> Value {
    vector_result(DETACH_PENDING)
}

pub fn created() -> Reply {
    Reply::Result(vector_result("cerebellum-ref-reply.json"))
}

/// Send an already built fixture through the desk's normal raise path.
pub async fn raise_fixture(
    session: &mut DeskSession<'_>,
    card: FixtureCard,
    subject: &str,
) -> Result<String, Ending> {
    match card {
        FixtureCard::Grant(card) => {
            let store = crate::agent_grants::AgentGrants::in_memory(Some("machine-test".into()));
            session.raise_grant(card, subject, &store, false).await
        }
        FixtureCard::Ordinary(card) => session.raise(card, subject).await,
    }
}

/// The registry in memory, shared across "restarts", whose saves can be
/// made to fail.
#[derive(Default)]
pub struct MemoryStore {
    cards: Mutex<Vec<RaisedCard>>,
    pub(super) failing: AtomicBool,
    saves: AtomicUsize,
}

impl RegistryStore for MemoryStore {
    fn load(&self) -> Result<Vec<RaisedCard>, String> {
        Ok(self.cards.lock().unwrap().clone())
    }
    fn save(&self, cards: &[RaisedCard]) -> Result<(), String> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        if self.failing.load(Ordering::SeqCst) {
            return Err("disk full".into());
        }
        *self.cards.lock().unwrap() = cards.to_vec();
        Ok(())
    }
}

static SCRATCH_SEQUENCE: AtomicUsize = AtomicUsize::new(1);

/// A fresh directory for one test, outside the operator's data home so the
/// live journal and its format-floor file (the record of which durable
/// formats are on disk) are never touched, removed when the guard drops
/// (also after a failed assertion).
pub struct Scratch(std::path::PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "cerebellum-cingulate-raised-{name}-{}-{}",
            std::process::id(),
            SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).unwrap();
        Self(directory)
    }

    pub fn store(&self) -> FileRegistryStore {
        FileRegistryStore::new(self.0.join("cingulate_raised.json"))
            .with_format_floor(cerebellum_core::format_floor::FormatFloor::at(self.floor()))
    }

    pub fn floor(&self) -> std::path::PathBuf {
        self.0.join("format-floor.json")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn no_expiry_features(enabled: bool) -> CingulateFeatures {
    CingulateFeatures {
        option_group: true,
        single_use: false,
        no_expiry: enabled,
        secret_use_approval: false,
        card_picks: false,
        card_pick_layers: false,
        card_presence: false,
        transient_preview_once: false,
        option_presence: false,
        deny_revoke_check: false,
        answer_uptime: false,
        card_check_setting: false,
        permissions_sign: false,
        option_grant: false,
        own_cards: false,
        history_removals: None,
        history_given: None,
        card_words: false,
        withdraw_person_stopped: false,
    }
}
