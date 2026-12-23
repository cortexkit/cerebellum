use super::*;
use crate::cingulate_client::{
    card::CardKind,
    desk::{FileRegistryStore, RaisedCard, RegistryStore},
    live_call::SessionKey,
    wire,
    worker_vectors::worker_stamp,
    Reply, ScriptedCingulate,
};
use crate::permission_scope::test_support::{describe, live_head};
use crate::private_content_marks_tests::{bind_tool_scope, head_stamp};
use crate::test_support::HANG_GUARD;
use subc_protocol::{scope::ScopeStamp, BindIdentity};
use tokio::sync::mpsc;

const CHANNEL: u16 = 7;
const EPOCH: u32 = 1;

fn tool_facts(principal: Principal, admission: Option<Value>) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "release-admission"),
        Some(principal),
        admission.as_ref(),
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
}

fn classic_fonso() -> AcceptedBindFacts {
    let facts = tool_facts(
        Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        Some(json!({"agentProjectId":AGENT, "sessionKind":"primary",
            "browserControlOperations":["browser.status"]})),
    );
    assert!(facts.agent_project_id_attested);
    assert!(facts.scope.is_none());
    facts
}

pub(crate) fn worker() -> AcceptedBindFacts {
    let stamp = worker_stamp();
    let facts = bind_tool_scope(&stamp);
    assert!(stamp.attributes.agent_id.is_none());
    assert!(!facts.agent_project_id_attested);
    facts
}

pub(crate) fn worker_head() -> Value {
    let mut head = live_head();
    head["scope"]["attributes"]["agent_id"] = json!(AGENT);
    head
}

fn request(corr: u64, body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        CHANNEL,
        EPOCH,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

async fn invoke(planes: &Planes, corr: u64, body: Value) -> (FrameType, Value) {
    let (writer, mut rx) = mpsc::channel(8);
    crate::handle_frame_for_test(request(corr, body), &writer, planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .expect("route did not reply")
        .unwrap();
    assert_eq!(reply.header.corr, corr);
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

/// A reply's frame type and its `reason`.
fn reason((ty, reply): (FrameType, Value)) -> (FrameType, Value) {
    (ty, reply["reason"].clone())
}

async fn prepare_export(planes: &Planes) {
    call(planes, "agent_data.prepare", params()).await;
    call(planes, "agent_data.export", params()).await;
}

async fn release(planes: &Planes) {
    let mut release = params();
    release["archive"] = json!("0123456789abcdef0123456789abcdef");
    assert_eq!(
        call(planes, "agent_data.release", release).await,
        json!({"enforced":true})
    );
}

pub(crate) async fn release_fixture_agent(planes: &Planes) {
    planes.agent_data.set_door(Arc::new(FakeDoor::default()));
    prepare_export(planes).await;
    release(planes).await;
}

fn assert_moved(reply: (FrameType, Value)) {
    assert_eq!(reply.0, FrameType::Error, "{}", reply.1);
    assert_eq!(reply.1["code"], "agent_moved", "{}", reply.1);
}

fn browser_status() -> Value {
    json!({"name":"browser_use", "arguments":{"action":"status"}})
}

fn pending_login(scratch: &Scratch, stamp: &ScopeStamp) -> Arc<FileRegistryStore> {
    let store = Arc::new(FileRegistryStore::new(scratch.0.join("raised.json")));
    store
        .save(&[RaisedCard {
            elicitation_id: "el_pending_login".into(),
            session: SessionKey {
                owner: serde_json::to_string(&stamp.owner).unwrap(),
                scope_ref: stamp.scope_ref.clone(),
                scope_epoch: stamp.scope_epoch,
            },
            kind: CardKind::LoginImport,
            subject: "fixture-login".into(),
            grant_ids: vec!["allow".into()],
            decline_id: "deny".into(),
            next_steps: Default::default(),
            applied: false,
            lifecycle: Default::default(),
        }])
        .unwrap();
    store
}

#[tokio::test]
async fn released_worker_resolves_the_head_but_cannot_read_your_chrome() {
    let planes = planes(&Arc::new(FakeDoor::default())).with_synthetic_browser_dispatch();
    planes.routes.insert(CHANNEL, EPOCH, worker());
    let (_, requests) = describe(&planes, worker_head());
    prepare_export(&planes).await;
    release(&planes).await;

    assert_moved(
        invoke(
            &planes,
            1,
            json!({"name":"browser_use", "arguments":{"browser":"user", "action":"snapshot", "tab":"fixture-tab"}}),
        )
        .await,
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["ref"], "sc_head_alf");
}

#[tokio::test]
async fn release_waits_for_a_worker_already_in_its_consent_drain() {
    let scratch = Scratch::new();
    let worker = worker();
    let service = ScriptedCingulate::new();
    let (called, entered) = tokio::sync::oneshot::channel();
    let (reply, answer) = tokio::sync::oneshot::channel();
    service
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Controlled {
                called,
                reply: answer,
            },
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let store = pending_login(&scratch, worker.scope.as_ref().unwrap());
    let planes = planes(&Arc::new(FakeDoor::default()))
        .with_synthetic_browser_dispatch()
        .with_cingulate(Arc::new(service), store);
    planes.routes.insert(CHANNEL, EPOCH, worker);
    describe(&planes, worker_head());
    prepare_export(&planes).await;

    let in_flight = planes.clone();
    let running = tokio::spawn(async move { invoke(&in_flight, 1, browser_status()).await });
    tokio::time::timeout(HANG_GUARD, entered)
        .await
        .expect("worker did not enter the consent drain")
        .unwrap();

    let (entered, draining) = tokio::sync::oneshot::channel();
    *planes.agent_data.released.before_drain_wait.lock().unwrap() = Some(entered);
    let mut releasing = Box::pin(release(&planes));
    tokio::time::timeout(HANG_GUARD, async {
        tokio::select! {
            biased;
            () = &mut releasing => panic!("release answered over the worker's running call"),
            result = draining => result.expect("release dropped the drain observer"),
        }
    })
    .await
    .expect("release did not reach its drain");
    tokio::select! {
        biased;
        () = &mut releasing => panic!("release answered over the worker's running call"),
        () = std::future::ready(()) => {},
    }
    let head = bind_tool_scope(&head_stamp("release-probe", AGENT));
    assert!(planes.agent_data.admit_call(&head).is_err());
    assert_moved(invoke(&planes, 2, browser_status()).await);

    reply.send(json!({"records":[], "cursor":0})).unwrap();
    let finished = tokio::time::timeout(HANG_GUARD, running)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(finished.0, FrameType::Response, "{}", finished.1);
    tokio::time::timeout(HANG_GUARD, releasing)
        .await
        .expect("release did not answer after its worker finished");
}

#[tokio::test]
async fn worker_catalog_does_not_settle_consent_without_resolving_its_head() {
    let scratch = Scratch::new();
    let worker = worker();
    let store = pending_login(&scratch, worker.scope.as_ref().unwrap());
    let service = ScriptedCingulate::new();
    service
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[{
                "elicitation_id":"el_pending_login", "state":"answered", "answered_choice_id":"allow"
            }], "cursor":1})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let planes = planes(&Arc::new(FakeDoor::default()))
        .with_synthetic_browser_dispatch()
        .with_cingulate(Arc::new(service.clone()), store.clone());
    planes.routes.insert(CHANNEL, EPOCH, worker);
    let (_, descriptions) = describe(&planes, worker_head());
    prepare_export(&planes).await;
    release(&planes).await;

    let (kind, catalog) = invoke(&planes, 1, json!({"name":"tool.catalog", "arguments":{}})).await;
    assert_eq!(kind, FrameType::Response, "{catalog}");
    let (kind, reply) = invoke(
        &planes,
        2,
        json!({"name":"tool.withdraw", "arguments":{
            "call_key":"unknown-worker-call", "carrier":"reserved:prefrontal"
        }}),
    )
    .await;
    assert_eq!(kind, FrameType::Response, "{reply}");
    assert_eq!(reply, json!({"answer":"unknown_call"}));
    assert!(descriptions.lock().unwrap().is_empty());
    assert_eq!(service.opens(), 0, "discovery must not process an answer");
    let card = store.load().unwrap().pop().unwrap();
    assert!(!card.applied && !card.lifecycle.acked);
}

/// A worker known only by its parent, whose agent has moved away while one of
/// the worker's finished calls still waits to be collected and a login
/// question is still unanswered on this computer.
struct MovedWorker {
    planes: Planes,
    service: Arc<ScriptedCingulate>,
    cards: Arc<FileRegistryStore>,
    descriptions: Arc<std::sync::Mutex<Vec<Value>>>,
    grants: Vec<crate::agent_grants::AgentGrant>,
    _scratch: Scratch,
}

const CARRIER: &str = "reserved:prefrontal";
const FINISHED_CALL: &str = "worker-finished-login";

impl MovedWorker {
    async fn new() -> Self {
        use crate::agent_grants::{AgentGrant, BrowserTarget, GrantHolder, GrantSubject};
        use crate::journal::call_records::HandoffEnding;
        let scratch = Scratch::new();
        let worker = worker();
        let stamp = worker.scope.clone().unwrap();
        let cards = pending_login(&scratch, &stamp);
        let service = ScriptedCingulate::new();
        service
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[{
                    "elicitation_id":"el_pending_login", "state":"answered", "answered_choice_id":"allow"
                }], "cursor":1})),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({})));
        let planes = planes(&Arc::new(FakeDoor::default()))
            .with_synthetic_browser_dispatch()
            .with_cingulate(Arc::new(service.clone()), cards.clone());
        let store = planes.management.agent_grants();
        let now = store.now_ms();
        store
            .seed_grant(
                AgentGrant {
                    id: String::new(),
                    holder: GrantHolder::Head {
                        agent_id: AGENT.into(),
                    },
                    subject: GrantSubject::Domain("example.com".into()),
                    browser_target: Some(BrowserTarget::UserBrowser),
                    machine_uuid: store.machine_uuid().unwrap().into(),
                    granted_at_ms: now,
                    expires_at_ms: None,
                    card_ref: Some("fixture-grant".into()),
                    max_level: 3,
                    hazards: vec![],
                    team_id: None,
                    designated_requirement: None,
                },
                now,
            )
            .unwrap();
        let grants = store.live_rows(None, now).unwrap();
        assert_eq!(grants.len(), 1);
        let conversation = worker.identity.conversation_key.clone();
        let scope = crate::journal::call_records::ScopeIdentity::from_stamp(&stamp);
        let started = crate::wall_clock_ms();
        let _ = planes.calls.begin_scoped(
            CARRIER,
            FINISHED_CALL,
            &conversation,
            Some(scope.clone()),
            started,
        );
        planes
            .calls
            .hold_handoff(
                CARRIER,
                FINISHED_CALL,
                &conversation,
                scope,
                "https://login.example",
                started,
            )
            .unwrap();
        planes
            .calls
            .finish_handoff(
                CARRIER,
                FINISHED_CALL,
                HandoffEnding::LoginObserved,
                started,
            )
            .unwrap();
        planes.routes.insert(CHANNEL, EPOCH, worker);
        let (_, descriptions) = describe(&planes, worker_head());
        prepare_export(&planes).await;
        release(&planes).await;
        Self {
            planes,
            service,
            cards,
            descriptions,
            grants,
            _scratch: scratch,
        }
    }

    async fn pull(&self, corr: u64) -> Value {
        let (kind, reply) = invoke(
            &self.planes,
            corr,
            json!({"name":"late_results", "arguments":{"since":null}}),
        )
        .await;
        assert_eq!(kind, FrameType::Response, "{reply}");
        reply
    }

    /// The operation neither looked up the parent nor touched a permission,
    /// and the same route still can't start work for the moved agent.
    async fn assert_nothing_else_happened(&self, corr: u64) {
        assert!(self.descriptions.lock().unwrap().is_empty());
        assert_eq!(self.service.opens(), 0, "the operation reached Approvals");
        let card = self.cards.load().unwrap().pop().unwrap();
        assert!(!card.applied && !card.lifecycle.acked);
        let store = self.planes.management.agent_grants();
        assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), self.grants);
        assert_moved(invoke(&self.planes, corr, browser_status()).await);
        assert_eq!(self.descriptions.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_moved_parent_only_worker_can_still_pull_its_finished_result() {
    let moved = MovedWorker::new().await;
    let first = moved.pull(1).await;
    let entries = first["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{first}");
    assert_eq!(entries[0]["call_key"], FINISHED_CALL, "{first}");
    assert_eq!(entries[0]["result"]["outcome"], "login_observed", "{first}");
    assert_eq!(
        moved.pull(2).await,
        first,
        "a pull must not consume a result"
    );
    moved.assert_nothing_else_happened(3).await;
}

#[tokio::test]
async fn a_moved_parent_only_worker_can_still_acknowledge_its_finished_result() {
    let moved = MovedWorker::new().await;
    let pulled = moved.pull(1).await;
    assert_eq!(pulled["entries"].as_array().unwrap().len(), 1, "{pulled}");
    let (kind, reply) = invoke(
        &moved.planes,
        2,
        json!({"name":"late_results.ack", "arguments":{"through":pulled["cursor"]}}),
    )
    .await;
    assert_eq!(kind, FrameType::Response, "{reply}");
    assert_eq!(reply, json!({}));
    let after = moved.pull(3).await;
    assert_eq!(after["entries"], json!([]), "{after}");
    moved.assert_nothing_else_happened(4).await;
}

#[tokio::test]
async fn discovery_leaves_answers_for_the_next_ordinary_head_call() {
    let scratch = Scratch::new();
    let stamp = head_stamp("discovery-head", AGENT);
    let store = pending_login(&scratch, &stamp);
    let service = ScriptedCingulate::new();
    service
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[], "cursor":0})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let planes = planes(&Arc::new(FakeDoor::default()))
        .with_synthetic_browser_dispatch()
        .with_cingulate(Arc::new(service.clone()), store);
    planes
        .routes
        .insert(CHANNEL, EPOCH, classic_fonso().with_scope(Some(stamp)));
    let (kind, role) = invoke(&planes, 1, json!({"name":"role.describe", "arguments":{}})).await;
    assert_eq!(kind, FrameType::Response, "{role}");
    let (kind, catalog) = invoke(&planes, 2, json!({"name":"tool.catalog", "arguments":{}})).await;
    assert_eq!(kind, FrameType::Response, "{catalog}");
    let catalog: cortexkit_role_tool_provider::catalog::CatalogAnswer =
        serde_json::from_value(catalog).unwrap();
    let pin = catalog
        .tools
        .first()
        .unwrap()
        .schema_pin()
        .encode()
        .unwrap();
    let (kind, views) = invoke(
        &planes,
        3,
        json!({"name":"tool.views", "arguments":{"pins":[pin]}}),
    )
    .await;
    assert_eq!(kind, FrameType::Response, "{views}");
    assert_eq!(service.opens(), 0, "discovery reached Approvals");
    let (kind, reply) = invoke(&planes, 4, browser_status()).await;
    assert_eq!(kind, FrameType::Response, "{reply}");
    assert_eq!(service.opens(), 1);
}

#[tokio::test]
async fn released_session_management_leaves_pending_approval_untouched() {
    check_management_approval(head_stamp("management-consent-head", AGENT), true).await;
}

#[tokio::test]
async fn worker_management_leaves_pending_approval_untouched_if_its_head_was_released() {
    check_management_approval(worker_stamp(), true).await;
}

#[tokio::test]
async fn active_session_management_still_settles_pending_approval() {
    check_management_approval(head_stamp("management-consent-head", AGENT), false).await;
}

async fn check_management_approval(stamp: ScopeStamp, released: bool) {
    let scratch = Scratch::new();
    let store = pending_login(&scratch, &stamp);
    let service = ScriptedCingulate::new();
    service
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[{
                "elicitation_id":"el_pending_login", "state":"answered", "answered_choice_id":"allow"
            }], "cursor":1})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let planes = planes(&Arc::new(FakeDoor::default()))
        .with_synthetic_browser_dispatch()
        .with_cingulate(Arc::new(service.clone()), store.clone());
    let descriptions = (stamp.kind == subc_protocol::scope::ScopeKind::Worker)
        .then(|| describe(&planes, worker_head()).1);
    if released {
        prepare_export(&planes).await;
        release(&planes).await;
    }
    let management = |principal| {
        AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "release-admission"),
            Some(principal),
            None,
            None,
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
        )
    };
    // This operator operation is refused at once here, asks nobody and changes
    // nothing. Why it is refused depends on the platform and on the build's keys.
    let clear = json!({"method":crate::management::CLEAR_LAUNCH_RECOVERY,
        "params":{"agent_project_id":"pj-other"}});

    planes
        .routes
        .insert(CHANNEL, EPOCH, management(Principal::Direct));
    let refused = reason(invoke(&planes, 1, clear.clone()).await);
    assert!(
        ["not_ready", "process_table_unreadable"]
            .map(|code| (FrameType::Response, json!(code)))
            .contains(&refused),
        "{refused:?}"
    );
    assert_eq!(service.opens(), 0, "agentless operator reached Approvals");

    let session = management(stamp.owner.clone()).with_scope(Some(stamp.clone()));
    assert_eq!(crate::permission_scope::card_stamp(&session), Some(&stamp));
    planes.routes.insert(CHANNEL, EPOCH, session);
    assert_eq!(reason(invoke(&planes, 2, clear).await), refused);
    if let Some(descriptions) = descriptions {
        let descriptions = descriptions.lock().unwrap();
        assert_eq!(descriptions.len(), 1);
        assert_eq!(descriptions[0]["ref"], "sc_head_alf");
    }
    let card = store.load().unwrap().pop().unwrap();
    if released {
        assert_eq!(service.opens(), 0, "released management reached Approvals");
        assert!(service.methods().is_empty());
        assert!(!planes.consent.has_single_use_approvals());
        assert!(!card.applied && !card.lifecycle.acked);
    } else {
        assert_eq!(service.opens(), 1);
        assert_eq!(
            service.methods(),
            [wire::CONSENT_ANSWERS, wire::CONSENT_ACK]
        );
        assert!(planes.consent.has_single_use_approvals());
        assert!(card.applied && card.lifecycle.acked);
    }
}

#[tokio::test]
async fn a_moved_call_leaves_pending_consent_untouched() {
    let scratch = Scratch::new();
    let stamp = head_stamp("pending-consent-head", AGENT);
    let store = pending_login(&scratch, &stamp);
    let service = ScriptedCingulate::new();
    service
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[{
            "elicitation_id":"el_pending_login", "state":"answered", "answered_choice_id":"allow"
        }], "cursor":1})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let planes = planes(&Arc::new(FakeDoor::default()))
        .with_synthetic_browser_dispatch()
        .with_cingulate(Arc::new(service.clone()), store.clone());
    planes
        .routes
        .insert(CHANNEL, EPOCH, classic_fonso().with_scope(Some(stamp)));
    prepare_export(&planes).await;
    release(&planes).await;

    assert_moved(invoke(&planes, 1, browser_status()).await);
    assert_eq!(service.opens(), 0, "moved call reached the consent drain");
    let card = store.load().unwrap().pop().unwrap();
    assert!(!card.applied && !card.lifecycle.acked);
}

#[tokio::test]
async fn released_attested_unstamped_fonso_cannot_dispatch_or_replay() {
    use crate::journal::call_records::Lookup;

    let planes = planes(&Arc::new(FakeDoor::default())).with_synthetic_browser_dispatch();
    planes.routes.insert(CHANNEL, EPOCH, classic_fonso());
    let mut keyed = browser_status();
    keyed["call_key"] = json!("settled-before-release");
    let first = invoke(&planes, 1, keyed.clone()).await;
    assert_eq!(first.0, FrameType::Response, "{}", first.1);
    crate::call_record_supervisor::settled_in_order(&planes).await;
    assert!(matches!(
        planes.calls.lookup("reserved:prefrontal", "settled-before-release"),
        Lookup::Own(snapshot) if snapshot.reply.is_some()
    ));
    assert_eq!(invoke(&planes, 2, keyed.clone()).await, first);

    prepare_export(&planes).await;
    release(&planes).await;

    assert_moved(invoke(&planes, 3, browser_status()).await);
    assert_moved(invoke(&planes, 4, keyed).await);
}

#[tokio::test]
async fn release_does_not_affect_an_agentless_operator() {
    let planes = planes(&Arc::new(FakeDoor::default())).with_synthetic_browser_dispatch();
    let mut direct = tool_facts(Principal::Direct, None);
    // A project label without a daemon attestation cannot identify a caller.
    direct.identity.agent_project_id = AGENT.into();
    assert!(!direct.agent_project_id_attested);
    planes.routes.insert(CHANNEL, EPOCH, direct);
    let catalog = json!({"name":"tool.catalog", "arguments":{}});
    let before = invoke(&planes, 1, browser_status()).await;
    assert_eq!(before.0, FrameType::Error, "{}", before.1);
    assert_eq!(before.1["code"], "session_caller_not_admitted");
    let catalog_before = invoke(&planes, 2, catalog.clone()).await;
    assert_eq!(
        catalog_before.0,
        FrameType::Response,
        "{}",
        catalog_before.1
    );

    prepare_export(&planes).await;
    release(&planes).await;

    assert_eq!(invoke(&planes, 3, browser_status()).await, before);
    assert_eq!(invoke(&planes, 4, catalog).await, catalog_before);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn moved_computer_use_is_refused_with_a_warm_catalog_and_no_dispatch() {
    use cerebellum_computer::{
        app_state::source::{
            AppStateReadError, AppStateSource, RawAppState, ReadBounds, RunningApp,
        },
        platform::ProcessGrant,
    };
    use cortexkit_role_tool_provider::catalog::CatalogAnswer;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Inventory(AtomicUsize);

    impl AppStateSource for Inventory {
        fn read_app_state(
            &self,
            _: &ProcessGrant,
            _: ReadBounds,
        ) -> Result<RawAppState, AppStateReadError> {
            Err(AppStateReadError::Unreadable)
        }

        fn running_apps(&self) -> Result<Vec<RunningApp>, AppStateReadError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
    }

    let mut planes = planes(&Arc::new(FakeDoor::default()));
    let inventory = Arc::new(Inventory::default());
    let audit =
        crate::computer_capability::computer_audit(crate::JournalPersistence::Isolated).unwrap();
    planes.computer = Ok(Arc::new(
        crate::computer_capability::ComputerPlane::with_synthetic_driver(audit, || {
            panic!("the list_apps fixture must never open a native driver")
        })
        .with_permission_liveness(crate::computer_capability::live_for_test())
        .with_session_lock_for_test(Some(false))
        .with_app_state_source(inventory.clone()),
    ));
    planes.computer_admitted = Arc::new(["computer.list_apps".to_owned()].into());
    planes.routes.insert(CHANNEL, EPOCH, classic_fonso());

    let (ty, catalog) = invoke(&planes, 1, json!({"name":"tool.catalog", "arguments":{}})).await;
    assert_eq!(ty, FrameType::Response, "{catalog}");
    let catalog: CatalogAnswer = serde_json::from_value(catalog).unwrap();
    let tool = catalog
        .tools
        .iter()
        .find(|tool| tool.name == "computer_use")
        .unwrap();
    let pin = tool.schema_pin().encode().unwrap();
    let body = json!({"name":"computer_use", "schema_pin":pin, "arguments":{"action":"list_apps"}});
    let (ty, before) = invoke(&planes, 2, body.clone()).await;
    assert_eq!(ty, FrameType::Response, "{before}");
    assert_eq!(before["outcome"], "completed", "{before}");
    assert_eq!(inventory.0.swap(0, Ordering::SeqCst), 1);

    prepare_export(&planes).await;
    release(&planes).await;

    assert_moved(invoke(&planes, 3, body).await);
    assert_eq!(inventory.0.load(Ordering::SeqCst), 0);
}
