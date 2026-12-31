use crate::cingulate_client::desk::{FileRegistryStore, RaisedCard, RegistryStore};
use crate::*;
use cerebellum_permissions::test_support::HANG_GUARD;
use subc_protocol::Priority;

fn capture_fixture_planes(
    fixture: &cerebellum_browser::for_tests::capture_fixture::Fixture,
) -> Planes {
    let mut planes = super::browsers::browser_planes(Arc::new(HealthState::default()), None)
        .with_synthetic_browser_dispatch();
    planes.capture = Arc::clone(&fixture.module);
    planes.browser_config = Some(Planes::short_test_browser_config());
    planes
}

/// Planes whose management route declares elicitation, with the capture
/// module running on the fixture's fakes and an in-memory journal.
#[cfg(test)]
pub(crate) fn capture_planes(
    fixture: &cerebellum_browser::for_tests::capture_fixture::Fixture,
) -> Planes {
    let planes = capture_fixture_planes(fixture);
    let admission = json!({
        "agentProjectId": "test-project",
        "sessionKind": "primary",
        "effectiveCapabilityScope": ["*"],
        "browserControlOperations": ["browser.capture_login"],
    });
    planes.routes.insert(
        4,
        1,
        AcceptedBindFacts::from_bind(
            &bind_identity_for_test(),
            session_caller_principal_for_test(),
            Some(&admission),
            Some(&["elicitation".to_string()]),
            &subc_protocol::RouteTarget::ToolProvider {
                module_id: "cerebellum".to_string(),
            },
        ),
    );
    crate::computer_grants_wire_tests::install_cards(planes, 4, 1)
}

pub fn capture_request_frame(correlation: u64, params: Value) -> Frame {
    let mut arguments = params;
    arguments["action"] = json!("capture_login");
    Frame::build_with_version(
        subc_protocol::PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        4,
        1,
        correlation,
        serde_json::to_vec(&json!({
            "name": flat_tools::BROWSER_USE,
            "call_key": format!("pf:capture-{correlation}"),
            "arguments": arguments,
        }))
        .unwrap(),
    )
    .unwrap()
}

pub(crate) fn ollama_capture_params() -> Value {
    json!({
        "credential_domain": "ollama.com",
        "account": "work",
        "fetch_url": "https://ollama.com/settings",
        "login_url": "https://ollama.com/signin",
    })
}

pub(crate) async fn next_frame(rx: &mut mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .expect("the capture answers promptly")
        .expect("the writer stays open")
}

/// One test's Cingulate and consent registry: a scripted Cingulate and a
/// registry file of the test's own, so planes can be built again over the
/// same file and the same Cingulate, as a restarted module would be.
pub struct ScriptedConsent {
    pub script: Arc<cingulate_client::ScriptedCingulate>,
    dir: Arc<ScriptedConsentDir>,
}

struct ScriptedConsentDir(PathBuf);

impl Drop for ScriptedConsentDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct ScriptedConsentStore {
    registry: FileRegistryStore,
    // The planes can keep saving after the test has dropped its script handle.
    _dir: Arc<ScriptedConsentDir>,
}

impl RegistryStore for ScriptedConsentStore {
    fn load(&self) -> Result<Vec<RaisedCard>, String> {
        self.registry.load()
    }

    fn save(&self, cards: &[RaisedCard]) -> Result<(), String> {
        self.registry.save(cards)
    }
}

impl Default for ScriptedConsent {
    fn default() -> Self {
        Self::new()
    }
}

impl ScriptedConsent {
    pub fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self::in_temp_dir(&std::env::temp_dir(), &NEXT)
    }

    pub(crate) fn in_temp_dir(root: &std::path::Path, next: &std::sync::atomic::AtomicU64) -> Self {
        // A previous test process can leave files behind and its PID can be
        // reused. Never open a registry in a directory we didn't create.
        loop {
            let dir = root.join(format!(
                "scripted-consent-{}-{}",
                std::process::id(),
                next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            match std::fs::create_dir(&dir) {
                Ok(()) => {
                    return Self {
                        script: cingulate_client::ScriptedCingulate::new()
                            .accept_execution_reports(),
                        dir: Arc::new(ScriptedConsentDir(dir)),
                    };
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create {}: {error}", dir.display()),
            }
        }
    }

    pub(crate) fn dir(&self) -> &std::path::Path {
        &self.dir.0
    }

    pub fn store(&self) -> ScriptedConsentStore {
        ScriptedConsentStore {
            registry: FileRegistryStore::new(self.dir().join("cingulate_raised.json")),
            _dir: Arc::clone(&self.dir),
        }
    }

    /// `planes` with their consent desk raising cards with the script and
    /// keeping its registry in the test's file, and the route at
    /// `channel` bound to an admitted agent session.
    pub fn wire(&self, planes: Planes, channel: u16, epoch: u32) -> Planes {
        super::browsers::require_browser_planes(&planes);
        let planes =
            planes.with_cingulate(Arc::new(Arc::clone(&self.script)), Arc::new(self.store()));
        let facts = planes.routes.get(channel, epoch).unwrap();
        planes.routes.insert(
            channel,
            epoch,
            facts.with_scope(Some(computer_grants::tests::stamp("test-project"))),
        );
        planes
    }

    /// Planes running the fixture's capture module behind the production
    /// frame dispatcher, on the route at channel 4. Each call builds them
    /// anew over the same registry.
    pub fn planes(
        &self,
        fixture: &cerebellum_browser::for_tests::capture_fixture::Fixture,
    ) -> Planes {
        let planes = capture_fixture_planes(fixture);
        let admission = json!({
            "agentProjectId": "test-project",
            "sessionKind": "primary",
            "effectiveCapabilityScope": ["*"],
            "browserControlOperations": ["browser.capture_login"],
        });
        planes.routes.insert(
            4,
            1,
            AcceptedBindFacts::from_bind(
                &bind_identity_for_test(),
                session_caller_principal_for_test(),
                Some(&admission),
                None,
                &subc_protocol::RouteTarget::ToolProvider {
                    module_id: "cerebellum".to_string(),
                },
            ),
        );
        self.wire(planes, 4, 1)
    }

    /// Cingulate raises the next card under `id`.
    pub fn raises(&self, id: &str) -> &Self {
        self.script.then(
            cingulate_client::wire::CONSENT_REQUEST,
            cingulate_client::Reply::Result(json!({"elicitation_id": id})),
        );
        self
    }

    /// The person answers `choice` while the call holds card `id`.
    pub fn answered_in_call(&self, id: &str, choice: &str) -> &Self {
        self.script.then(
            cingulate_client::wire::CONSENT_AWAIT,
            cingulate_client::Reply::Result(
                json!({"elicitation_id": id, "state": "answered", "answered_choice_id": choice}),
            ),
        );
        self
    }

    /// Card `id` is still open when the call stops holding it, and is
    /// detached.
    pub fn unanswered(&self, id: &str) -> &Self {
        self.script
            .then(
                cingulate_client::wire::CONSENT_AWAIT,
                cingulate_client::Reply::Result(json!({"elicitation_id": id, "state": "pending"})),
            )
            .then(
                cingulate_client::wire::CONSENT_DETACH,
                cingulate_client::Reply::Result(
                    json!({"elicitation_id": id, "state": "pending", "detached": true}),
                ),
            );
        self
    }

    /// The session's next call reads `records` from the answers feed and
    /// acknowledges them.
    pub fn feed(&self, records: Value) -> &Self {
        self.script
            .then(
                cingulate_client::wire::CONSENT_ANSWERS,
                cingulate_client::Reply::Result(json!({"records": records, "cursor": 1})),
            )
            .then(
                cingulate_client::wire::CONSENT_ACK,
                cingulate_client::Reply::Result(json!({"cursor": 1})),
            );
        self
    }

    /// Cingulate takes a report of what became of approved card `id`.
    pub fn takes_report(&self, id: &str) -> &Self {
        self.script.then(
            cingulate_client::wire::CONSENT_REPORT_EXECUTION,
            cingulate_client::Reply::Result(
                json!({"elicitation_id": id, "state": "answered", "answered_choice_id": "allow"}),
            ),
        );
        self
    }

    pub fn methods(&self) -> Vec<String> {
        self.script.methods()
    }

    /// The cards raised so far, as `consent.request` params.
    pub fn cards(&self) -> Vec<Value> {
        self.script
            .calls()
            .into_iter()
            .filter(|(method, _)| method == cingulate_client::wire::CONSENT_REQUEST)
            .map(|(_, params)| params)
            .collect()
    }
}

#[cfg(test)]
pub(crate) fn late_answer(id: &str, choice: &str) -> Value {
    json!([{"elicitation_id": id, "state": "answered", "answered_choice_id": choice}])
}

/// Consent uses Cingulate's card service, not the incoming request route;
/// that route receives only the initial reply, not the later settlement.
pub async fn capture_initial_reply(
    planes: &Planes,
    writer: &mpsc::Sender<Frame>,
    rx: &mut mpsc::Receiver<Frame>,
    corr: u64,
    params: Value,
) -> Value {
    super::browsers::require_browser_planes(planes);
    handle_frame(capture_request_frame(corr, params), writer, planes)
        .await
        .unwrap();
    let frame = next_frame(rx).await;
    let body: Value = serde_json::from_slice(&frame.body).unwrap();
    assert_eq!(
        frame.header.ty,
        FrameType::Response,
        "a frame other than the reply reached the route: {body}"
    );
    assert_eq!(frame.header.corr, corr);
    body
}

pub(crate) async fn capture_provider_op(
    planes: &Planes,
    channel: u16,
    name: &str,
    arguments: Value,
) -> Value {
    let mut arguments = arguments;
    if name == "late_results" {
        arguments["since"] = Value::Null;
    }
    let mut frame = capture_request_frame(90_000, ollama_capture_params());
    frame.header.channel = channel;
    frame.body = serde_json::to_vec(&json!({"name":name,"arguments":arguments})).unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(frame, &tx, planes).await.unwrap();
    let reply = next_frame(&mut rx).await;
    assert_eq!(reply.header.ty, FrameType::Response);
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    reply.get("structuredContent").cloned().unwrap_or(reply)
}

pub async fn capture_late(planes: &Planes, corr: u64) -> Value {
    super::browsers::require_browser_planes(planes);
    capture_stored_late(planes, corr).await;
    let reply = capture_provider_op(planes, 4, "late_results", json!({})).await;
    reply["entries"]
        .as_array()
        .expect("late-results serves entries")
        .iter()
        .find(|entry| entry["call_key"] == format!("pf:capture-{corr}"))
        .expect("the provider serves the stored settlement")
        .clone()
}

pub(crate) async fn capture_stored_late(planes: &Planes, corr: u64) -> Value {
    let principal =
        journal::call_records::principal_label(planes.routes.get(4, 1).unwrap().principal.as_ref());
    // Wait on CallRecords first: a late_results request also reads the
    // consent answer feed, which must not race the scripted Cingulate
    // report that a consumed approval was executed.
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let reply = planes
                .calls
                .late_results(
                    &principal,
                    &cortexkit_role_tool_provider::late_results::LateResultsRequest::new(),
                    wall_clock_ms(),
                )
                .unwrap();
            let reply = serde_json::to_value(reply).unwrap();
            if let Some(entry) = reply["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["call_key"] == format!("pf:capture-{corr}"))
            {
                break entry.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the handed-over capture settles")
}

pub fn bind_identity_for_test() -> subc_protocol::BindIdentity {
    subc_protocol::BindIdentity::new("test", "test-session".to_string())
}
/// Trigger the production next-call drain without taking a login approval.
pub async fn drain_call(planes: &Planes, channel: u16, epoch: u32) {
    super::browsers::require_browser_planes(planes);
    let mut facts = planes.routes.get(channel, epoch).unwrap();
    facts.surface = cerebellum_core::identity::RouteSurface::Management;
    let drain_channel = channel + 100;
    planes.routes.insert(drain_channel, epoch, facts);
    let request = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        drain_channel,
        epoch,
        9876,
        serde_json::to_vec(&json!({"method":"test.unknown","params":{}})).unwrap(),
    )
    .unwrap();
    let (writer, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame(request, &writer, planes).await.unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.header.ty, FrameType::Error);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["code"], "unknown_method");
    assert_eq!(reply.header.corr, 9876);
    assert!(rx.try_recv().is_err(), "a drain sent a reverse-lane frame");
    planes.routes.remove(drain_channel, epoch);
}

/// Re-create an older detached consent card without giving the caller a live call.
pub async fn detach_saved_website_offer(
    planes: &Planes,
    offered: &RaisedCard,
    store: &crate::agent_grants::AgentGrants,
    channel: u16,
    deadline: std::time::Duration,
) {
    super::browsers::require_browser_planes(planes);
    let intent = offered.lifecycle.user_browser_grant.as_ref().unwrap();
    let id = &offered.elicitation_id;
    let desk = &planes.consent;
    use crate::cingulate_client::desk::Detach;
    crate::computer_grants::tests::with_live(async {
        let facts = planes.routes.get(channel, 1).unwrap();
        let live = crate::browser_consent::live(&facts, &planes.routes, channel, 1).unwrap();
        assert_eq!(live.session(), &offered.session);
        let mut session = desk.session(&live).await.unwrap();
        let lock = desk.settlement_lock(live.session());
        let _settlement = lock.lock().await;
        let observation = desk
            .begin_website_raise(
                live.session(),
                &offered.subject,
                &offered.grant_ids,
                intent,
                store,
            )
            .unwrap();
        // Recreate the saved choices, not today's menu. Some older cards
        // offered a single answer that a current menu never offers alone.
        let mut options = offered
            .grant_ids
            .iter()
            .map(|id| json!({"id": id, "label": id, "effect": "grant"}))
            .collect::<Vec<_>>();
        options.push(json!({"id": offered.decline_id, "label": "Deny", "effect": "decline"}));
        let body = json!({"params": {
            "kind": "consent", "target": {"kind": "site", "label": intent.origin},
            "scope": {"browser": "user", "origins": [&intent.origin],
                "severity_tier": intent.severity.tier, "hazards": intent.hazards},
            "options": options, "default": offered.decline_id, "on_expiry": "deny"
        }});
        let request = crate::cingulate_client::card::GrantCardRequest::user_browser_site(
            &body, deadline, None, None,
        )
        .unwrap();
        assert_eq!(request.grant_ids, offered.grant_ids);
        assert_eq!(request.decline_id, offered.decline_id);
        assert_eq!(request.next_steps, offered.next_steps);
        let request_id = session
            .raise_grant(request, &offered.subject, store, false)
            .await
            .unwrap();
        assert_eq!(&request_id, id);
        let registered = observation
            .register(&desk.raised(id).unwrap(), store)
            .unwrap();
        let Detach::Detached(reply) = session.detach(id).await.unwrap() else {
            panic!("the scripted card did not detach");
        };
        desk.record_website_detach(&registered, &reply).unwrap();
    })
    .await;
}
