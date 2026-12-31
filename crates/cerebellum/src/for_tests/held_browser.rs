use super::browser_consent as tests;
use crate::browser::navigation::BrowserSnapshotObservation;
use crate::browser_session::*;
use crate::classification::{
    classify_click, ElementClassificationInput, NodeIdentityInput, NonTypeClassificationInput,
    TargetKind,
};
use crate::snapshot_store::{
    AxRecord, BackendNodeIdentity, CommittedDocument, RefRecord, SnapshotKind, SnapshotRef,
};
use crate::test_support::HANG_GUARD;
use crate::*;
use cortexkit_role_tool_provider::{result, HELD_REPLY_V1, TOOL_RESULT_V1_CAPABILITY};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};
use subc_protocol::call_mode::CallMode;
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};
use subc_protocol::Priority;

pub(crate) fn request(channel: u16, corr: u64, body: Value) -> Frame {
    Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        channel,
        if channel == 0 { 0 } else { 3 },
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

pub(crate) fn run_stamp() -> ScopeStamp {
    ScopeStamp::new(
        session_caller_principal_for_test().unwrap(),
        "run",
        1,
        ScopeKind::Ephemeral,
    )
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some("test-project".into()))
            .with_run_id(Some("run-test".into())),
    )
    .with_owner_authorized(true)
    .with_parent(Some(ScopeParent::new(
        session_caller_principal_for_test().unwrap(),
        "head",
        7,
    )))
    .with_parent_state(Some(ParentState::Linked))
}

pub(crate) fn run_bind(scope: ScopeStamp) -> ModuleControlRequest {
    ModuleControlRequest::RouteBind {
        route_channel: 9,
        epoch: 3,
        principal: Some(subc_protocol::Principal::Reserved {
            module_id: "basal".into(),
        }),
        identity: subc_protocol::BindIdentity::new("run", "misleading-session"),
        admission_facts: None,
        consumer_capabilities: Some(vec![
            cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into(),
        ]),
        target: subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        scope: Some(scope),
        role_versions: None,
        call_mode: Some(CallMode::Codemode),
    }
}

pub(crate) async fn exchange(planes: &Planes, channel: u16, corr: u64, body: Value) -> Frame {
    let (tx, mut rx) = mpsc::channel(16);
    handle_frame_for_test(request(channel, corr, body), &tx, planes)
        .await
        .unwrap();
    tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .unwrap()
        .unwrap()
}

pub(crate) async fn bind_head(planes: &Planes) {
    let scope = ScopeStamp::new(
        session_caller_principal_for_test().unwrap(),
        "head",
        7,
        ScopeKind::Head,
    )
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some("test-project".into()))
            .with_delegates(true),
    )
    .with_owner_authorized(true);
    let bind = ModuleControlRequest::RouteBind {
        route_channel: 8,
        epoch: 3,
        principal: session_caller_principal_for_test(),
        identity: subc_protocol::BindIdentity::new("test", "head-conversation"),
        admission_facts: None,
        consumer_capabilities: Some(vec!["elicitation".into()]),
        target: subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        scope: Some(scope),
        role_versions: None,
        call_mode: None,
    };
    assert_eq!(
        exchange(planes, 0, 1, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
}

pub(crate) fn attach_consent(mut planes: Planes, consent: &tests::ScriptedConsent) -> Planes {
    planes.management = Arc::new(
        ManagementPlane::new(Arc::new(
            crate::computer_capability::apps::PlatformResolver::new(),
        ))
        .with_agent_grants(Arc::new(
            agent_grants::AgentGrants::in_memory(Some("test-machine".into()))
                .with_lease_clock(planes.lease_clock.clone()),
        )),
    );
    planes.with_synthetic_browser_dispatch().with_cingulate(
        Arc::new(Arc::clone(&consent.script)),
        Arc::new(consent.store()),
    )
}

pub async fn exchange_held(planes: &Planes, channel: u16, corr: u64, body: Value) -> Frame {
    super::browsers::require_browser_planes(planes);
    let (tx, mut rx) = mpsc::channel(16);
    handle_frame_for_test(request(channel, corr, body), &tx, planes)
        .await
        .unwrap();
    tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .expect("the provider must answer; consent may not park for 120 seconds")
        .unwrap()
}

pub(crate) async fn bind_held(planes: &Planes) {
    bind_head(planes).await;
    let mut bind = run_bind(run_stamp());
    if let ModuleControlRequest::RouteBind {
        consumer_capabilities,
        ..
    } = &mut bind
    {
        *consumer_capabilities = Some(vec![TOOL_RESULT_V1_CAPABILITY.into(), HELD_REPLY_V1.into()]);
    }
    assert_eq!(
        exchange_held(planes, 0, 2, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
}

pub fn decode(frame: Frame) -> Value {
    assert_eq!(
        frame.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&frame.body)
    );
    serde_json::from_slice(&frame.body).unwrap()
}

pub fn assert_held(reply: &Value, reason: &str) {
    assert_eq!(reply["held"]["reason"], reason, "{reply}");
    assert_ne!(reply["isError"], true, "{reply}");
    assert!(reply.get("errorCode").is_none(), "{reply}");
    let decoded: result::ToolResult = serde_json::from_value(reply.clone()).unwrap();
    result::validate(&decoded).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), *reply);
}

pub(crate) async fn late(planes: &Planes, channel: u16) -> Value {
    decode(
        exchange_held(
            planes,
            channel,
            50,
            json!({"name":"late_results","arguments":{"since":null}}),
        )
        .await,
    )
}

pub async fn late_key(planes: &Planes, channel: u16, key: &str) -> Value {
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let reply = late(planes, channel).await;
            if reply["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["call_key"] == key)
            {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the original held call settles")
}

pub(crate) struct Cleanup;
impl browser_session::SessionCleanup for Cleanup {
    fn after_reap(
        &mut self,
    ) -> Result<browser_session::SessionCleanupOutcome, browser_session::CleanupStage> {
        Ok(browser_session::SessionCleanupOutcome::Complete)
    }
}

pub async fn read_control_at(
    planes: &Planes,
    origin: &str,
    tag: &str,
    field_attributes: &[&str],
    override_action: Option<&str>,
) -> Value {
    let identity = &planes.routes.get(8, 3).unwrap().identity;
    let field = BackendNodeIdentity::new("target", "frame", 42).unwrap();
    let mut button = json!(["type", "submit"]);
    if let Some(url) = override_action {
        button = json!(["type", "submit", "formaction", url, "formmethod", "get"]);
    }
    let dom = json!({"nodes":[
        {"nodeId":1,"backendNodeId":1,"nodeType":9,"nodeName":"#document","localName":"","nodeValue":""},
        {"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"nodeName":"FORM","localName":"form","attributes":["action","/submit","method","post"]},
        {"nodeId":42,"backendNodeId":42,"parentId":2,"nodeType":1,"nodeName":tag.to_ascii_uppercase(),"localName":tag,"attributes":field_attributes},
        {"nodeId":43,"backendNodeId":43,"parentId":2,"nodeType":1,"nodeName":"BUTTON","localName":"button","attributes":button}
    ]});
    let classification = crate::browser::navigation::classify_flattened_document(
        dom.as_object().unwrap(),
        &field,
        0,
        origin,
    )
    .unwrap();
    let submit = BackendNodeIdentity::new("target", "frame", 43).unwrap();
    let submit_classification = crate::browser::navigation::classify_flattened_document(
        dom.as_object().unwrap(),
        &submit,
        0,
        origin,
    )
    .unwrap();
    let refs = [
        (field, classification, "e1", "textbox"),
        (submit, submit_classification, "e2", "button"),
    ];
    let ax = refs
        .iter()
        .map(|(_, _, reference, role)| AxRecord {
            depth: 0,
            role: (*role).into(),
            name: (*role).into(),
            value: None,
            reference: Some((*reference).into()),
        })
        .collect::<Vec<_>>();
    let refs = refs
        .into_iter()
        .map(|(node, classification, reference, role)| RefRecord {
            frame_document: None,
            captured: SnapshotRef::new(reference, role, role, 0).unwrap(),
            frame_path: vec!["frame".into()],
            backend_identity: Some(node),
            raw_role: None,
            raw_name: None,
            shown: None,
            classification: Ok(Box::new(classification)),
        })
        .collect();
    planes
        .browser
        .retain_text_snapshot(
            identity,
            SnapshotKind::Ax,
            &ax,
            None,
            refs,
            4096,
            Some(CommittedDocument::new(origin, 1, "loader")),
        )
        .await
        .unwrap()
}

pub fn key(read: &Value, reference: &str, key: &str, call: &str) -> Value {
    json!({"name":"browser_use","call_key":call,"arguments":{"action":"press_key","ref":reference,"snapshot_id":read["snapshot_id"],"key":key}})
}

pub fn model_body(reply: &Value) -> &Value {
    reply.get("structuredContent").unwrap_or(reply)
}
pub(crate) const PAGE_TEXT: &str = "held-page-text-must-never-reach-call-records-8d741";
#[cfg(test)]
pub(crate) const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

#[derive(Default)]
pub struct Page {
    pub(crate) navigation_attempts: AtomicUsize,
    pub(crate) navigations: AtomicUsize,
    pub(crate) inputs: AtomicUsize,
    pub(crate) submits: AtomicUsize,
    pub(crate) document_replaced: AtomicUsize,
    pub(crate) private_redirect: std::sync::atomic::AtomicBool,
    pub(crate) crashed: std::sync::atomic::AtomicBool,
    pub(crate) gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    pub(crate) navigation_started: tokio::sync::Notify,
    pub(crate) url: Mutex<String>,
    pub(crate) peer: Mutex<Option<std::net::IpAddr>>,
}

impl Page {
    pub fn url(&self) -> String {
        self.url.lock().unwrap().clone()
    }

    pub fn set_url(&self, url: &str) {
        *self.url.lock().unwrap() = url.into();
    }

    pub fn set_peer(&self, peer: Option<std::net::IpAddr>) {
        *self.peer.lock().unwrap() = peer;
    }

    pub fn inputs(&self) -> usize {
        self.inputs.load(Ordering::SeqCst)
    }

    pub fn navigations(&self) -> usize {
        self.navigations.load(Ordering::SeqCst)
    }

    pub fn submits(&self) -> usize {
        self.submits.load(Ordering::SeqCst)
    }
}

pub(crate) struct Browser(pub(crate) Arc<Page>);

pub(crate) fn classification(epoch: u64) -> crate::classification::NonTypeClassificationRecord {
    classify_click(&NonTypeClassificationInput::new(
        epoch,
        ElementClassificationInput::new(
            NodeIdentityInput::new("target", "frame", 42),
            TargetKind::Button,
        ),
        "https://example.com",
    ))
    .unwrap()
}

impl OwnedBrowserProcess for Browser {
    fn navigate(
        &mut self,
        _: &str,
        url: &str,
        _: NavigationWait,
        _: u64,
        tracker: &mut browser::Tracker,
    ) -> Result<(), NavigationDriveError> {
        self.0.navigation_attempts.fetch_add(1, Ordering::SeqCst);
        let gate = self.0.gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            self.0.navigation_started.notify_one();
            tokio::runtime::Handle::current()
                .block_on(gate.acquire())
                .unwrap()
                .forget();
        }
        // As the real driver does before its command goes out.
        assert!(crate::browser_session::pass_effect_gate_for_test());
        self.0.navigations.fetch_add(1, Ordering::SeqCst);
        *self.0.url.lock().unwrap() = url.into();
        tracker.url_final = Some(url.into());
        if self.0.private_redirect.load(Ordering::SeqCst) {
            tracker.url_final = Some("https://127.0.0.1/private".into());
            tracker.main_frame_network.private_origin_seen = true;
        }
        tracker.load_observed = true;
        Ok(())
    }
    fn committed_document(
        &mut self,
        _: &str,
        _: u64,
    ) -> Result<CommittedDocument, NavigationDriveError> {
        let mut document = CommittedDocument::new(
            self.0.url.lock().unwrap().clone(),
            1,
            if self.0.document_replaced.load(Ordering::SeqCst) == 0 {
                "loader"
            } else {
                "new-loader"
            },
        );
        document.network.remote_ip_address = *self.0.peer.lock().unwrap();
        Ok(document)
    }
    fn snapshot(
        &mut self,
        _: &str,
        _: SnapshotKind,
        _: u64,
    ) -> Result<BrowserSnapshotObservation, NavigationDriveError> {
        Ok(BrowserSnapshotObservation {
            documents: None,
            records: vec![AxRecord {
                depth: 0,
                role: "document".into(),
                name: PAGE_TEXT.into(),
                value: None,
                reference: None,
            }],
            dom_text: Some(PAGE_TEXT.into()),
            refs: vec![],
            ax_truncated: false,
            refs_truncated: false,
            facts: Default::default(),
        })
    }
    fn classify_point(
        &mut self,
        _: &str,
        _: BrowserClickPosition,
        epoch: u64,
        _: &str,
        _: u64,
    ) -> Result<
        Result<
            crate::classification::NonTypeClassificationRecord,
            crate::classification::ClassificationUnavailable,
        >,
        NavigationDriveError,
    > {
        Ok(Ok(classification(epoch)))
    }
    fn click_point_classified(
        &mut self,
        _: &str,
        _: BrowserClickPosition,
        _: u64,
        _: &str,
        _: &crate::classification::NonTypeClassificationRecord,
        _: u64,
        _: &mut dyn FnMut(BrowserInputEvent),
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        self.0.inputs.fetch_add(1, Ordering::SeqCst);
        panic!("a held coordinate click must not dispatch")
    }
    fn click_classified(
        &mut self,
        _: &str,
        _: &BackendNodeIdentity,
        _: u64,
        _: &str,
        _: crate::browser_session::ClickExpectation<'_>,
        _: u64,
        _: &mut dyn FnMut(BrowserInputEvent),
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        self.0.inputs.fetch_add(1, Ordering::SeqCst);
        panic!("a stale held ref must not dispatch")
    }
    fn press_key_classified(
        &mut self,
        _: &str,
        target: &crate::browser::keys::KeyTarget,
        _: u64,
        input: &mut dyn FnMut(BrowserInputEvent),
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        self.0.inputs.fetch_add(1, Ordering::SeqCst);
        input(BrowserInputEvent::KeyPress);
        input(BrowserInputEvent::KeyRelease);
        let navigation = if cerebellum_browser::for_tests::enter_submits_form(target) {
            self.0.submits.fetch_add(1, Ordering::SeqCst);
            let mut url = self.0.url.lock().unwrap();
            let origin = crate::classification::canonical_origin_from_url(&url).unwrap();
            *url = format!("{origin}/submitted");
            let mut tracker = browser::Tracker::default();
            tracker.url_final = Some(url.clone());
            tracker.load_observed = true;
            ClickNavigation::MainFrame(Box::new(tracker))
        } else {
            ClickNavigation::NoneObserved { window_ms: 100 }
        };
        Ok(BrowserClickOutcome::KeyPressed {
            navigation,
            dialogs: Vec::new(),
        })
    }
    fn generation_matches(&self) -> bool {
        !self.0.crashed.load(Ordering::SeqCst)
    }
    fn request_graceful_termination(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }
    fn wait_for_exit(&mut self, _: Duration) -> Result<bool, ProcessControlFailure> {
        Ok(true)
    }
    fn force_terminate(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }
    fn wait_until_reaped(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }
}

#[cfg(test)]
pub(crate) async fn fixture() -> (
    Planes,
    tests::ScriptedConsent,
    Arc<Page>,
    journal::call_records::InMemoryCallRecordStorage,
) {
    fixture_with_consent(Planes::short_test_browser_config()).await
}

#[cfg(test)]
pub(crate) async fn fixture_with_consent(
    config: BrowserConfig,
) -> (
    Planes,
    tests::ScriptedConsent,
    Arc<Page>,
    journal::call_records::InMemoryCallRecordStorage,
) {
    let consent = tests::ScriptedConsent::new();
    consent.script.advertise_answer_uptime();
    consent.raises("browser-card");
    let (planes, page, storage) = fixture_service(&consent, config, None).await;
    (planes, consent, page, storage)
}

pub async fn fixture_service(
    consent: &tests::ScriptedConsent,
    config: BrowserConfig,
    grants: Option<Arc<agent_grants::AgentGrants>>,
) -> (
    Planes,
    Arc<Page>,
    journal::call_records::InMemoryCallRecordStorage,
) {
    let mut planes = super::browsers::browser_planes(Arc::new(HealthState::new()), Some(config));
    // The consent desk timestamps each answer on the grant store's clock.
    // Install the final store before the desk captures that clock.
    planes = if let Some(grants) = grants {
        let mut management = ManagementPlane::new(Arc::new(
            crate::computer_capability::apps::PlatformResolver::new(),
        ));
        management.websites = management
            .websites
            .with_signed_in_domains(Arc::clone(&planes.signed_in));
        planes.management = Arc::new(management.with_agent_grants(grants));
        planes.with_synthetic_browser_dispatch().with_cingulate(
            Arc::new(Arc::clone(&consent.script)),
            Arc::new(consent.store()),
        )
    } else {
        attach_consent(planes, consent)
    };
    let storage = journal::call_records::InMemoryCallRecordStorage::new();
    planes.calls = Arc::new(journal::call_records::CallRecords::open(
        Box::new(storage.clone()),
        wall_clock_ms(),
    ));
    planes.browser = Arc::new(
        Arc::try_unwrap(planes.browser)
            .ok()
            .unwrap()
            .with_shared_grants(planes.management.websites.browser_grants()),
    );
    bind_held(&planes).await;
    let page = Arc::new(Page::default());
    *page.url.lock().unwrap() = "https://example.com".into();
    assert!(matches!(
        planes.sessions.acquire_launch_slot("head-conversation"),
        LaunchSlot::Acquired { .. }
    ));
    planes
        .sessions
        .establish_ready(
            "head-conversation",
            ProfileDisposition::Disposable,
            planes.browser_config.as_ref().unwrap(),
            planes.lease_clock.as_ref(),
            Box::new(Browser(page.clone())),
            Box::new(Cleanup),
        )
        .unwrap();
    let identity = &planes.routes.get(8, 3).unwrap().identity;
    planes.browser.open_context(identity.clone()).await.unwrap();
    (planes, page, storage)
}
