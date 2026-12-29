//! An answerable Cingulate route for handler tests, shared by consent flows.

use super::*;
use crate::cingulate_client::route::{BoxFuture, CallError, CingulateOpener, CingulateRoute};
use crate::cingulate_client::wire;
use crate::cingulate_client::ScriptedAnswer;
use crate::test_support::HANG_GUARD;
use crate::{Frame, FrameType};
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
use subc_protocol::{Flags, Principal, Priority, PROTOCOL_VERSION};

#[derive(Default)]
struct ServiceState {
    card_picks: bool,
    card_check_setting: bool,
    no_answer_uptime: bool,
    defer_awaits: bool,
    requests: Vec<Value>,
    consumed: usize,
    records: HashMap<String, Value>,
    errors: HashMap<String, CallError>,
    calls: Vec<(String, Value)>,
    /// Whose clock says when an answer was given.
    grants: Option<Arc<crate::agent_grants::AgentGrants>>,
}

/// Holds await calls until the test answers or their requested park elapses.
/// No question is sent through the inbound route's writer.
pub(crate) struct CardService {
    state: Mutex<ServiceState>,
    changed: tokio::sync::Notify,
    hold_receipt: watch::Sender<bool>,
    root: PathBuf,
}

impl CardService {
    pub(crate) fn scratch(&self) -> &std::path::Path {
        &self.root
    }

    fn enable_card_picks(&self) {
        lock(&self.state).card_picks = true;
    }

    /// Let Approvals decide whether everyday cards ask for the device check.
    fn enable_card_check_setting(&self) {
        lock(&self.state).card_check_setting = true;
    }

    pub(crate) fn new() -> Arc<Self> {
        Self::new_in(std::env::temp_dir())
    }

    pub(crate) fn new_in(parent: PathBuf) -> Arc<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = parent.join(format!(
            "computer-cards-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Arc::new(Self {
            state: Mutex::new(ServiceState::default()),
            changed: tokio::sync::Notify::new(),
            hold_receipt: watch::channel(false).0,
            root,
        })
    }

    pub(crate) fn bind_answer_clock(&self, grants: Arc<crate::agent_grants::AgentGrants>) {
        lock(&self.state).grants = Some(grants);
    }

    pub(crate) fn withdraw_card(&self, id: &str) {
        lock(&self.state).records.get_mut(id).unwrap()["state"] = json!("withdrawn");
        self.changed.notify_waiters();
    }

    /// Read a raised card's params. The synthetic frame is only an inspection
    /// wrapper for older tests; it is never sent to a route writer.
    pub(crate) async fn card(&self, channel: u16, epoch: u32) -> Frame {
        self.card_with_timeout(channel, epoch, HANG_GUARD).await
    }

    pub(crate) async fn card_with_timeout(
        &self,
        channel: u16,
        epoch: u32,
        bound: Duration,
    ) -> Frame {
        let end = tokio::time::Instant::now() + bound;
        loop {
            let changed = self.changed.notified();
            let params = {
                let mut state = lock(&self.state);
                let index = state.consumed;
                state.requests.get(index).cloned().map(|params| {
                    state.consumed += 1;
                    (index + 1, params)
                })
            };
            if let Some((corr, params)) = params {
                return Frame::build_with_version(
                    PROTOCOL_VERSION,
                    FrameType::Request,
                    Flags::new(false, Priority::Interactive, false),
                    channel,
                    epoch,
                    corr as u64,
                    serde_json::to_vec(&json!({"id":format!("el_test_{corr}"), "params":params}))
                        .unwrap(),
                )
                .unwrap();
            }
            tokio::time::timeout_at(end, changed)
                .await
                .expect("Cingulate received no card");
        }
    }

    pub(crate) fn answer(&self, corr: u64, outcome: ScriptedAnswer) -> bool {
        self.answer_id(&format!("el_test_{corr}"), outcome)
    }

    pub(crate) fn answer_id(&self, id: &str, outcome: ScriptedAnswer) -> bool {
        let mut state = lock(&self.state);
        if !state.records.contains_key(id) {
            return false;
        }
        match outcome {
            ScriptedAnswer::Answered(body) => {
                let mut record = json!({"elicitation_id":id,"state":"answered","answered_choice_id":body["decision"]});
                if let Some(answered_at) = body.get("answered_at_ms") {
                    record["answered_at_ms"] = answered_at.clone();
                }
                // Approvals names the elapsed reading at which this computer
                // accepted the answer. A test clock starts at 1 ms.
                record["answered_uptime_ms"] = match body.get("answered_uptime_ms") {
                    Some(accepted) => accepted.clone(),
                    None => json!(state
                        .grants
                        .as_ref()
                        .map_or(Some(1), |grants| grants.accepted_uptime_ms())),
                };
                state.records.insert(id.into(), record);
            }
            ScriptedAnswer::NoAnswer => {
                state
                    .records
                    .insert(id.into(), json!({"elicitation_id":id,"state":"expired"}));
            }
            ScriptedAnswer::NotPutToAnyone => {
                state.errors.insert(
                    id.into(),
                    crate::cingulate_client::double::refusal("elicitation_requester_refused"),
                );
            }
            ScriptedAnswer::Undeliverable => {
                state
                    .errors
                    .insert(id.into(), CallError::Transport { code: None });
            }
        }
        drop(state);
        self.changed.notify_waiters();
        true
    }

    pub(crate) fn defer_awaits(&self) {
        lock(&self.state).defer_awaits = true;
    }

    pub(crate) fn calls(&self) -> Vec<(String, Value)> {
        lock(&self.state).calls.clone()
    }
}

impl Drop for CardService {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub(crate) fn stamp(agent: &str) -> ScopeStamp {
    ScopeStamp::new(
        Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        "card-tests",
        1,
        ScopeKind::Head,
    )
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some(agent.into()))
            .with_delegates(true),
    )
    .with_owner_authorized(true)
}

impl CingulateOpener for Arc<CardService> {
    fn open<'a>(
        &'a self,
        _: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async { Ok(Box::new(ServiceRoute(self.clone())) as Box<dyn CingulateRoute>) })
    }
}

struct ServiceRoute(Arc<CardService>);
impl CingulateRoute for ServiceRoute {
    fn features(&self) -> Option<crate::cingulate_client::features::CingulateFeatures> {
        let (card_picks, card_check_setting, no_answer_uptime) = {
            let state = lock(&self.0.state);
            (
                state.card_picks,
                state.card_check_setting,
                state.no_answer_uptime,
            )
        };
        Some(crate::cingulate_client::features::CingulateFeatures {
            option_group: true,
            single_use: false,
            no_expiry: false,
            secret_use_approval: false,
            card_picks,
            card_pick_layers: false,
            card_presence: false,
            transient_preview_once: false,
            option_presence: false,
            deny_revoke_check: false,
            answer_uptime: !no_answer_uptime,
            card_check_setting,
            permissions_sign: false,
            option_grant: false,
            own_cards: false,
            history_removals: None,
            card_words: false,
        })
    }
    fn call<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        Box::pin(async move {
            lock(&self.0.state)
                .calls
                .push((method.into(), params.clone()));
            let id = params["elicitation_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            match method {
                wire::CONSENT_REQUEST => {
                    let id = {
                        let mut state = lock(&self.0.state);
                        let id = format!("el_test_{}", state.requests.len() + 1);
                        state.requests.push(params);
                        state
                            .records
                            .insert(id.clone(), json!({"elicitation_id":id,"state":"pending"}));
                        id
                    };
                    self.0.changed.notify_waiters();
                    let _ = self
                        .0
                        .hold_receipt
                        .subscribe()
                        .wait_for(|held| !*held)
                        .await;
                    Ok(json!({"elicitation_id":id}))
                }
                wire::CONSENT_AWAIT => {
                    let end = tokio::time::Instant::now()
                        + Duration::from_millis(params["timeout_ms"].as_u64().unwrap());
                    loop {
                        let changed = self.0.changed.notified();
                        {
                            let state = lock(&self.0.state);
                            if let Some(error) = state.errors.get(&id) {
                                return Err(error.clone());
                            }
                            let record = state.records[&id].clone();
                            if (!state.defer_awaits && record["state"] != "pending")
                                || tokio::time::Instant::now() >= end
                            {
                                return Ok(record);
                            }
                        }
                        let _ = tokio::time::timeout_at(end, changed).await;
                    }
                }
                wire::CONSENT_GET
                | wire::CONSENT_DETACH
                | wire::CONSENT_WITHDRAW
                | wire::CONSENT_REPORT_EXECUTION => {
                    let mut state = lock(&self.0.state);
                    let record = state.records.get_mut(&id).ok_or_else(|| {
                        crate::cingulate_client::double::refusal("elicitation_not_found")
                    })?;
                    if method == wire::CONSENT_WITHDRAW && record["state"] == "pending" {
                        record["state"] = json!("withdrawn");
                    }
                    let mut reply = record.clone();
                    if method == wire::CONSENT_DETACH && record["state"] == "pending" {
                        reply["detached"] = json!(true);
                    }
                    drop(state);
                    self.0.changed.notify_waiters();
                    Ok(reply)
                }
                wire::CONSENT_ANSWERS => Ok(
                    json!({"records":lock(&self.0.state).records.values().filter(|record| record["state"] == "answered" || record["state"] == "expired").cloned().collect::<Vec<_>>(),"cursor":1}),
                ),
                wire::CONSENT_ACK => Ok(json!({"cursor":1})),
                _ => panic!("unscripted Cingulate method {method}"),
            }
        })
    }
}

pub(crate) fn session_key(agent: &str) -> crate::cingulate_client::live_call::SessionKey {
    let stamp = stamp(agent);
    crate::cingulate_client::live_call::SessionKey {
        owner: serde_json::to_string(&stamp.owner).unwrap(),
        scope_ref: stamp.scope_ref,
        scope_epoch: stamp.scope_epoch,
    }
}

pub(crate) async fn with_live<T>(future: impl std::future::Future<Output = T>) -> T {
    let clock = cerebellum_core::clock::FakeClock::new();
    let timing = Arc::new(cerebellum_core::dispatch::DispatchTimingState::new(&clock));
    crate::call_context::ROUTE_GUARD
        .scope(Arc::new(timing.enter(&clock)), future)
        .await
}

pub(crate) fn app_request(corr: u64) -> Frame {
    Frame::build_with_version(PROTOCOL_VERSION, FrameType::Request, Flags::new(false, Priority::Interactive, false), 1, 1, corr, serde_json::to_vec(&json!({"method":"computer.open_target","params":{"bundle_identity":"com.example.Editor"}})).unwrap()).unwrap()
}

pub(crate) async fn until(check: impl FnMut() -> bool) {
    until_with_timeout(check, HANG_GUARD).await;
}

pub(crate) async fn until_with_timeout(mut check: impl FnMut() -> bool, bound: Duration) {
    tokio::time::timeout(bound, async {
        while !check() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the consent operation ran");
}

pub(crate) struct TestCarrier {
    desk: Arc<ConsentDesk>,
    guard: Arc<cerebellum_core::dispatch::InFlightGuard>,
    scope: ScopeStamp,
}
impl TestCarrier {
    pub(crate) fn new(service: &Arc<CardService>) -> Arc<Self> {
        Self::with_scope(service, stamp("test-project"))
    }

    pub(crate) fn with_scope(service: &Arc<CardService>, scope: ScopeStamp) -> Arc<Self> {
        Self::with_desk(
            ConsentDesk::with_store(
                Arc::new(service.clone()),
                Arc::new(crate::cingulate_client::desk::FileRegistryStore::new(
                    service.root.join("direct.json"),
                )),
            ),
            scope,
        )
    }

    fn with_desk(desk: ConsentDesk, scope: ScopeStamp) -> Arc<Self> {
        let clock = cerebellum_core::clock::FakeClock::new();
        let timing = Arc::new(cerebellum_core::dispatch::DispatchTimingState::new(&clock));
        Arc::new(Self {
            desk: Arc::new(desk),
            guard: Arc::new(timing.enter(&clock)),
            scope,
        })
    }
}
impl QuestionCarrier for TestCarrier {
    fn desk(&self) -> Arc<ConsentDesk> {
        self.desk.clone()
    }
    fn live(&self) -> Result<LiveCall, NotLive> {
        LiveCall::from_inbound(Some(&self.scope), &self.guard, Arc::new(AlwaysOpenRoute))
    }
}

pub(crate) fn context(carrier: Arc<dyn QuestionCarrier>) -> ConsentContext {
    let (tx, drain) = watch::channel(false);
    std::mem::forget(tx);
    let mut caller = GrantCaller::new("conversation".into(), "test-project".into(), true);
    caller.scope = Some(crate::scope_watch::ScopeKey::from_stamp(&stamp(
        "test-project",
    )));
    ConsentContext::new(
        caller,
        Some(carrier),
        Arc::new(AlwaysOpenRoute),
        drain,
        None,
    )
}

#[tokio::test]
async fn takeover_holders_elect_one_and_the_drain_winner_makes_holds_true() {
    for drain_wins in [false, true] {
        let service = CardService::new();
        if drain_wins {
            service.defer_awaits();
        }
        let carrier = TestCarrier::new(&service);
        let grants = Arc::new(ComputerGrants::in_memory());
        let call = || {
            let grants = grants.clone();
            let consent = context(carrier.clone());
            tokio::spawn(async move {
                grants
                    .require(&GrantNeed::Takeover, &consent, &CancelHandle::pending())
                    .await
            })
        };
        let first = call();
        let card = service.card(1, 1).await;
        let second = call();
        until(|| {
            service
                .calls()
                .iter()
                .filter(|(method, _)| method == wire::CONSENT_AWAIT)
                .count()
                == 2
        })
        .await;
        assert!(service.answer(
            card.header.corr,
            ScriptedAnswer::Answered(json!({"decision":"computer_30m"}))
        ));
        if drain_wins {
            let drain = crate::consent_drain::ConsentDrain::default();
            grants.register_drain(&drain);
            drain
                .run(&carrier.desk, &carrier.live().unwrap())
                .await
                .unwrap();
        }
        let results = [first.await.unwrap(), second.await.unwrap()];
        assert_eq!(
            results.iter().filter(|result| result.is_ok()).count(),
            usize::from(!drain_wins)
        );
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, Err(ConsentRefusal::GrantedNotExecuted)))
                .count(),
            if drain_wins { 2 } else { 1 }
        );
        assert!(grants.holds(&context(carrier.clone()).caller, &GrantNeed::Takeover));
        assert_eq!(
            service
                .calls()
                .iter()
                .filter(|(method, _)| method == wire::CONSENT_REQUEST)
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn an_allow_once_app_card_never_promises_a_held_grant_to_a_duplicate() {
    let service = CardService::new();
    let carrier = TestCarrier::new(&service);
    let grants = Arc::new(ComputerGrants::in_memory());
    let mut consent = context(carrier.clone());
    consent.caller.holder = None;
    let need = GrantNeed::App {
        bundle_identity: "com.example.Editor".into(),
        display_name: "Editor".into(),
        code: Arc::new(SignedByFixtureTeam),
    };
    let call = || {
        let (grants, need) = (grants.clone(), need.clone());
        let mut consent = context(carrier.clone());
        consent.caller.holder = None;
        tokio::spawn(async move {
            grants
                .require(&need, &consent, &CancelHandle::pending())
                .await
        })
    };
    let first = call();
    let card = service.card(1, 1).await;
    let second = call();
    until(|| {
        service
            .calls()
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_AWAIT)
            .count()
            == 2
    })
    .await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
    ));

    let results = [first.await.unwrap(), second.await.unwrap()];
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let refusal = results
        .into_iter()
        .find_map(Result::err)
        .unwrap()
        .reply(None);
    assert_eq!(refusal["outcome"], "consent_granted_not_executed");
    assert!(
        refusal["remedy"]
            .as_str()
            .unwrap()
            .contains("no grant was saved"),
        "{refusal}"
    );
    assert!(!grants.holds(&consent.caller, &need));
}

#[tokio::test]
async fn late_takeover_allow_once_records_no_grant_and_reports_approved_not_executed() {
    let service = CardService::new();
    let carrier = TestCarrier::new(&service);
    let grants = Arc::new(ComputerGrants::in_memory());
    let consent = context(carrier.clone()).with_park_limit(Duration::from_millis(1));
    let result = tokio::time::timeout(
        HANG_GUARD,
        grants.require(&GrantNeed::Takeover, &consent, &CancelHandle::pending()),
    )
    .await
    .expect("the takeover call must stop waiting before its late answer");
    assert!(matches!(result, Err(ConsentRefusal::Pending { .. })));
    let card = service.card(1, 1).await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
    ));

    let drain = crate::consent_drain::ConsentDrain::default();
    grants.register_drain(&drain);
    let live = carrier.live().unwrap();
    let applied = drain.run(&carrier.desk, &live).await.unwrap();
    assert_eq!(applied.applied, ["el_test_1"]);
    assert!(!grants.holds(&consent.caller, &GrantNeed::Takeover));
    assert!(!carrier.desk.has_single_use_approvals());
    // Opening the next drain flushes the execution report queued by settlement.
    drain.run(&carrier.desk, &live).await.unwrap();
    let reports: Vec<_> = service
        .calls()
        .into_iter()
        .filter(|(method, _)| method == wire::CONSENT_REPORT_EXECUTION)
        .collect();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].1,
        json!({"elicitation_id":"el_test_1","execution":"approved_not_executed"})
    );
}

#[tokio::test]
async fn execution_reports_cover_definite_nonexecution_and_indeterminate_results() {
    let service = CardService::new();
    let carrier: Arc<dyn QuestionCarrier> = TestCarrier::new(&service);
    lock(&service.state).records.insert(
        "el_taken".into(),
        json!({"elicitation_id":"el_taken","state":"answered","answered_choice_id":"allow"}),
    );
    let answer = LoginAnswer {
        ending: CardEnding::Granted {
            choice_id: "allow".into(),
        },
        elicitation_id: Some("el_taken".into()),
        taken_approval: true,
    };
    for (reply, expected) in [
        (json!({"outcome":"cancelled"}), "approved_not_executed"),
        (json!({"outcome":"expired"}), "approved_not_executed"),
        (
            json!({"outcome":"capture_not_stored","reason":"vault_unreachable"}),
            "approved_not_executed",
        ),
        (
            json!({"outcome":"capture_not_stored","reason":"vault_call_failed"}),
            "outcome_unknown",
        ),
        (
            json!({"outcome":"capture_not_stored","reason":"vault_deadline_exceeded","remedy":"may or may not be stored"}),
            "outcome_unknown",
        ),
        (json!({"outcome":"captured"}), "executed"),
    ] {
        assert_eq!(
            login_execution_outcome(&reply, "captured").0.as_str(),
            expected
        );
    }
    let before = service.calls().len();
    let not_taken = LoginAnswer {
        taken_approval: false,
        ..answer
    };
    report_login_execution(
        &carrier,
        &not_taken,
        &json!({"outcome":"captured"}),
        "captured",
    )
    .await;
    assert_eq!(
        service.calls().len(),
        before,
        "an approval never taken has no execution to report"
    );
}

struct BlockingStore {
    started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    released: Mutex<bool>,
    changed: std::sync::Condvar,
}
impl GrantStorage for BlockingStore {
    fn load(&self) -> Result<GrantStoreState, GrantStoreError> {
        Ok(GrantStoreState::default())
    }
    fn save(&self, _: &GrantStoreState) -> Result<(), GrantStoreError> {
        if let Some(started) = lock(&self.started).take() {
            let _ = started.send(());
        }
        let mut released = lock(&self.released);
        while !*released {
            released = self.changed.wait(released).unwrap();
        }
        Ok(())
    }
}

impl crate::agent_grants::AgentGrantStorage for BlockingStore {
    fn load(
        &self,
    ) -> Result<
        Option<crate::agent_grants::AgentGrantStoreState>,
        crate::agent_grants::AgentGrantStoreError,
    > {
        Ok(Some(crate::agent_grants::AgentGrantStoreState::default()))
    }
    fn save(
        &self,
        _: &crate::agent_grants::AgentGrantStoreState,
    ) -> Result<(), crate::agent_grants::AgentGrantStoreError> {
        <Self as GrantStorage>::save(self, &GrantStoreState::default()).map_err(|error| {
            crate::agent_grants::AgentGrantStoreError::WriteFailed {
                detail: error.to_string(),
            }
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_losing_holder_cannot_reply_before_the_winner_stores_the_effect() {
    let service = CardService::new();
    let carrier = TestCarrier::new(&service);
    let (started, saved) = tokio::sync::oneshot::channel();
    let storage = Arc::new(BlockingStore {
        started: Mutex::new(Some(started)),
        released: Mutex::new(false),
        changed: std::sync::Condvar::new(),
    });
    let grants = Arc::new(
        ComputerGrants::open(storage.clone(), Some("fixture-machine".into())).with_agent_grants(
            Arc::new(crate::agent_grants::AgentGrants::open(
                storage.clone(),
                &crate::agent_grants::LegacyGrantStores {
                    apps: Arc::new(InMemoryGrantStorage::new()),
                    browser: Arc::new(
                        crate::browser_standing_grants::InMemoryStandingGrantStorage::new(),
                    ),
                    user_browser: Arc::new(
                        crate::browser_standing_grants::InMemoryStandingGrantStorage::new(),
                    ),
                },
                Some("fixture-machine".into()),
            )),
        ),
    );
    let call = || {
        let grants = grants.clone();
        let consent = context(carrier.clone());
        tokio::spawn(async move {
            grants
                .require(
                    &GrantNeed::App {
                        bundle_identity: "com.example.Editor".into(),
                        display_name: "Editor".into(),
                        code: Arc::new(SignedByFixtureTeam),
                    },
                    &consent,
                    &CancelHandle::pending(),
                )
                .await
        })
    };
    let first = call();
    let card = service.card(1, 1).await;
    until(|| {
        service
            .calls()
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_AWAIT)
            .count()
            == 1
    })
    .await;
    let second = call();
    until(|| {
        service
            .calls()
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_AWAIT)
            .count()
            == 2
    })
    .await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_always"}))
    ));
    tokio::time::timeout(HANG_GUARD, saved)
        .await
        .expect("the agent grant store write began")
        .unwrap();
    let drain = crate::consent_drain::ConsentDrain::default();
    grants.register_drain(&drain);
    let report = drain
        .run(&carrier.desk, &carrier.live().unwrap())
        .await
        .unwrap();
    let acknowledged_before_save = report.acked.is_some();
    let applied_before_save = carrier
        .desk
        .raised("el_test_1")
        .is_some_and(|card| card.applied);
    // Release the blocking writer even when the control finds a premature reply,
    // so a deliberately broken ordering produces a failure rather than a hang.
    let premature = tokio::time::timeout(Duration::from_millis(20), async {
        while !first.is_finished() && !second.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .is_ok();
    *lock(&storage.released) = true;
    storage.changed.notify_all();
    let results = [first.await.unwrap(), second.await.unwrap()];
    assert!(
        !premature,
        "the loser replied before the grant store completed"
    );
    assert!(
        !acknowledged_before_save,
        "the drain acknowledged a write still in progress"
    );
    assert!(
        !applied_before_save,
        "the grant was marked applied before its write finished"
    );
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(ConsentRefusal::GrantedNotExecuted)))
            .count(),
        1
    );
    assert!(carrier.desk.raised("el_test_1").unwrap().applied);
}

#[tokio::test]
async fn a_raising_card_is_not_swept_before_its_memory_record_is_registered() {
    let service = CardService::new();
    let carrier = TestCarrier::new(&service);
    let grants = Arc::new(ComputerGrants::in_memory());
    let need = GrantNeed::Takeover;
    let caller = context(carrier.clone()).caller;
    let key = Subject::of(&caller, &need).desk_subject();
    lock(&grants.state).creating.insert(key.clone());
    let live = carrier.live().unwrap();
    let mut session = carrier.desk.session(&live).await.unwrap();
    let card = GrantCardRequest::takeover(
        &question_body(&need, &[ALLOW_ONCE, DENY], false, None),
        TAKEOVER_QUESTION_DEADLINE,
        None,
        None,
    )
    .unwrap();
    let id = session
        .raise_grant(card, &key, grants.agent_grants(), false)
        .await
        .unwrap();
    // The service and registry know the card, but the raising caller has not
    // yet installed its completion watch in the memory-only pending map.
    assert!(!grants.question_open(&id));
    let drain = crate::consent_drain::ConsentDrain::default();
    grants.register_drain(&drain);
    drain.run(&carrier.desk, &live).await.unwrap();
    assert!(
        carrier.desk.raised(&id).is_some(),
        "an in-progress raise is not a record lost on restart"
    );
    assert!(!service
        .calls()
        .iter()
        .any(|(method, _)| method == wire::CONSENT_WITHDRAW));
}

#[cfg(target_os = "linux")]
mod accessibility_switch;
mod agent_app_ops;
pub(crate) mod cards;
pub(crate) mod terminal_apps;
pub(crate) mod windows_package_signer;
