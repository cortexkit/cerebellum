use std::{sync::Mutex, time::Duration};

use super::*;
use crate::{
    ability_runtime::{test_guest::BROWSER_GUEST, Failure, Invocation, Progress},
    agent_grants::{AgentGrants, BrowserTarget, GrantHolder, GrantSubject},
    browser_session::{
        BrowserSessionLauncher, CleanupStage, LaunchedBrowser, NavigationDriveError,
        NavigationWait, OwnedBrowserProcess, ProcessControlFailure, SessionCleanup,
        SessionCleanupOutcome, BROWSER_LAUNCH,
    },
    browser_standing_grants::{
        InMemoryStandingGrantStorage, ManualWallClock, StandingBrowserGrants,
    },
    cingulate_client::{answer_time::THIRTY_MINUTES_MS, wire::CONSENT_AWAIT, Reply},
    Frame, FrameType, RouteIdentity, TerminalArbiter, Value,
};
use cerebellum_core::identity::{ProfileDisposition, SessionKind};
use tokio::{sync::Semaphore, time::Instant};

mod boundaries;
mod reach;

#[derive(Default)]
struct Launcher {
    launches: Mutex<Vec<(RouteIdentity, String)>>,
    navigations: Mutex<Vec<(String, String)>>,
    closed: Mutex<Vec<String>>,
    refuse: bool,
    launch_gate: Option<Arc<Semaphore>>,
    navigation_gate: Option<Arc<Semaphore>>,
    killed: tokio::sync::Notify,
    launched: tokio::sync::Notify,
    navigating: tokio::sync::Notify,
    site: reach::SiteFixture,
}

fn pass(gate: &Option<Arc<Semaphore>>) {
    if let Some(gate) = gate {
        tokio::runtime::Handle::current()
            .block_on(gate.acquire())
            .unwrap()
            .forget();
    }
}

impl BrowserSessionLauncher for Arc<Launcher> {
    fn launch(&self, facts: &AcceptedBindFacts, id: &str) -> Result<LaunchedBrowser, Value> {
        let route = facts.identity.conversation_key.clone();
        self.launches
            .lock()
            .unwrap()
            .push((facts.identity.clone(), id.into()));
        self.launched.notify_one();
        pass(&self.launch_gate);
        if self.refuse {
            return Err(
                json!({"outcome":"internal_failure", "stage":"spawn", "browser_session_id":id}),
            );
        }
        Ok(LaunchedBrowser {
            process: Box::new(Driver {
                launcher: self.clone(),
                url: "about:blank".into(),
            }),
            cleanup: Box::new(Cleanup {
                launcher: self.clone(),
                route,
            }),
            executable_identity_checkpoints:
                crate::browser_launch::ExecutableIdentityCheckpoints::AfterExecOnly,
        })
    }
}

struct Driver {
    launcher: Arc<Launcher>,
    url: String,
}

impl OwnedBrowserProcess for Driver {
    fn navigate(
        &mut self,
        route: &str,
        url: &str,
        _: NavigationWait,
        _: u64,
        tracker: &mut crate::browser::Tracker,
    ) -> Result<(), NavigationDriveError> {
        self.launcher
            .navigations
            .lock()
            .unwrap()
            .push((route.into(), url.into()));
        self.launcher.navigating.notify_one();
        pass(&self.launcher.navigation_gate);
        self.url = self.launcher.site.navigation_landing.unwrap_or(url).into();
        tracker.main_frame_navigated(None, url.into());
        tracker.load(std::time::Instant::now());
        Ok(())
    }

    fn committed_document(
        &mut self,
        _: &str,
        _: u64,
    ) -> Result<crate::snapshot_store::CommittedDocument, NavigationDriveError> {
        self.launcher.site.wait_on_live_read();
        Ok(self.launcher.site.committed_document(&self.url))
    }

    fn snapshot(
        &mut self,
        _: &str,
        _: crate::snapshot_store::SnapshotKind,
        _: u64,
    ) -> Result<crate::browser::navigation::BrowserSnapshotObservation, NavigationDriveError> {
        Ok(crate::browser::navigation::BrowserSnapshotObservation {
            documents: self.launcher.site.documents(&self.url),
            records: self.launcher.site.records(&self.url),
            dom_text: None,
            refs: vec![],
            ax_truncated: false,
            refs_truncated: false,
            facts: Default::default(),
        })
    }

    fn prepare_frame(
        &mut self,
        _: &str,
        expected: &crate::snapshot_store::FrameDocument,
        _: u64,
    ) -> Result<bool, NavigationDriveError> {
        Ok(self.launcher.site.prepare_frame(expected))
    }

    fn click_classified(
        &mut self,
        _: &str,
        _: &crate::snapshot_store::BackendNodeIdentity,
        _: u64,
        _: &str,
        _: Option<&crate::classification::NonTypeClassificationRecord>,
        _: u64,
        input: &mut dyn FnMut(crate::browser_session::BrowserInputEvent),
    ) -> Result<crate::browser_session::BrowserClickOutcome, crate::browser_session::ClickDriveError>
    {
        self.launcher.site.click(input)
    }

    fn press_key_classified(
        &mut self,
        _: &str,
        _: &crate::browser::keys::KeyTarget,
        _: u64,
        _: &mut dyn FnMut(crate::browser_session::BrowserInputEvent),
    ) -> Result<crate::browser_session::BrowserClickOutcome, crate::browser_session::ClickDriveError>
    {
        self.launcher.site.record_input("press_key");
        Err(crate::browser_session::ClickDriveError::ClassificationChanged)
    }

    fn type_classified(
        &mut self,
        _: &str,
        _: &crate::browser_type::TypeDispatch,
        _: &str,
        _: bool,
        _: u64,
    ) -> Result<crate::browser_type::BrowserTypeResult, NavigationDriveError> {
        self.launcher.site.record_input("type");
        Err(NavigationDriveError::Unavailable)
    }

    fn generation_matches(&self) -> bool {
        true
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
    fn shutdown_killer(&self) -> Option<Arc<dyn crate::browser_session::BrowserKiller>> {
        Some(Arc::new(Killer(self.launcher.clone())))
    }
}

struct Killer(Arc<Launcher>);
impl crate::browser_session::BrowserKiller for Killer {
    fn kill_exact_generation(&self) -> crate::browser_session::KillOutcome {
        self.0.killed.notify_one();
        crate::browser_session::KillOutcome::Dead
    }
}

struct Cleanup {
    launcher: Arc<Launcher>,
    route: String,
}

impl SessionCleanup for Cleanup {
    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        self.launcher
            .closed
            .lock()
            .unwrap()
            .push(self.route.clone());
        Ok(SessionCleanupOutcome::Complete)
    }
}

fn request() -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        REQUEST.0,
        REQUEST.1,
        REQUEST.2,
        serde_json::to_vec(&json!({"name":"ability_use"})).unwrap(),
    )
    .unwrap()
}

async fn invoke(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    input: Value,
    module: Vec<u8>,
) -> Result<Value, Failure> {
    let cancel = planes.cancellations.register(REQUEST);
    crate::call_context::ROUTE_GUARD
        .scope(
            Arc::new(planes.health.enter_request()),
            crate::grant_enforcement::scope(
                cancel.handle.clone(),
                Invocation {
                    planes,
                    facts,
                    terminal: Arc::new(TerminalArbiter::new(request())),
                    guard: guard(),
                    cancel: Some(cancel.handle.clone()),
                    deadline: Instant::now() + Duration::from_secs(5),
                    request: REQUEST,
                    acts: true,
                }
                .run(module, "echo".into(), input, &mut Progress::default()),
            ),
        )
        .await
}

fn attended_facts() -> AcceptedBindFacts {
    let principal = crate::session_caller_principal_for_test().unwrap();
    let agent = "fixture-ability-agent";
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new(agent, OUTER), Some(principal.clone()),
        Some(&json!({"agentProjectId":agent,"sessionKind":"primary","effectiveCapabilityScope":["*"]})),
        None, &RouteTarget::ToolProvider { module_id: "cerebellum".into() },
    ).with_scope(Some(ScopeStamp::new(principal, "fixture-head", 1, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(ScopeAttributes::new().with_agent_id(Some(agent.into())).with_delegates(true))));
    facts.identity.witness = cerebellum_core::dispatch_witness::DispatchWitness::armed();
    facts
}

/// The approval of a saved login covers a press only for the Fonso itself. An
/// ability's call, an automation and an old-style program run get none.
#[tokio::test]
async fn an_ability_or_automation_call_is_not_the_fonsos_own_chat() {
    use crate::browser::login_press::in_own_chat;
    let own = attended_facts();
    assert!(in_own_chat(&own));

    let mut automation = own.clone();
    automation.flow_id = Some("fixture-flow".into());
    assert!(!in_own_chat(&automation));

    let mut run = own.clone();
    run.call_mode = subc_protocol::call_mode::CallMode::Codemode;
    assert!(!in_own_chat(&run));
    // A program that the Fonso runs in its own chat is bound to that chat.
    assert!(in_own_chat(&run.with_codemode_head(&own)));

    let mut unattested = own.clone();
    unattested.agent_project_id_attested = false;
    assert!(!in_own_chat(&unattested));

    let planes = planes();
    let cancel = planes.cancellations.register(REQUEST);
    crate::grant_enforcement::scope(cancel.handle.clone(), async {
        assert!(in_own_chat(&own));
        crate::grant_enforcement::track_invocation(&guard());
        assert!(!in_own_chat(&own), "an ability's call");
    })
    .await;
}

fn navigate(url: &str, tier: u8) -> Value {
    json!({"action":"navigate","url":url,"intent":"read the fixture page",
        "wait":"none","severity":{"tier":tier,"credential":false,"financial":false}})
}

#[tokio::test]
async fn own_browser_launch_is_lazy_and_does_not_replace_the_outer_tab() {
    use crate::{
        authorization::{ActionGrant, GrantStore, Severity},
        browser_signed_in::SignedInDomains,
    };
    let mut planes = planes();
    let launcher = Arc::new(Launcher::default());
    planes.launch_service = Some(Arc::new(launcher.clone()));
    let mut facts = attended_facts();
    facts.identity.session_kind = SessionKind::Subagent;
    facts.identity.profile_disposition = ProfileDisposition::Disposable;
    facts.effective_capability_scope = None;
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let outside = "https://example.net";
    planes.browser = Arc::new(
        Arc::try_unwrap(planes.browser)
            .ok()
            .unwrap()
            .with_grants_installed(
                GrantStore::new([ActionGrant::for_conversation(
                    "outer",
                    1,
                    OUTER,
                    Severity::new(1, false, false),
                    [outside],
                )])
                .with_public_web_baseline(planes.signed_in.clone()),
            ),
    );
    let outer =
        crate::tool_dispatch::handle_browser_control(BROWSER_LAUNCH, &json!({}), &facts, &planes)
            .await;
    assert_eq!(outer["outcome"], "launched", "{outer}");
    assert_eq!(
        direct(&planes, 30, navigate(outside, 1)).await["outcome"],
        "ok"
    );

    for (input, outcome) in [
        (json!({"action":"snapshot"}), "ability_out_of_reach"),
        (navigate(outside, 1), "ability_out_of_reach"),
        (
            json!({"action":"navigate","url":ORIGIN,"read_page":"yes"}),
            "ability_request_invalid",
        ),
    ] {
        let Err(Failure::Reply(reply)) =
            invoke(&planes, &facts, input, BROWSER_GUEST.to_vec()).await
        else {
            panic!("expected an ability refusal");
        };
        assert_eq!(reply["outcome"], outcome, "{reply}");
        assert_eq!(launcher.launches.lock().unwrap().len(), 1);
    }

    let reply = invoke(&planes, &facts, navigate(ORIGIN, 1), BROWSER_GUEST.to_vec())
        .await
        .unwrap();
    assert_eq!(reply["url_final"], ORIGIN);
    assert!(!reply.to_string().contains("browser_session_id"));
    let (identity, id) = launcher.launches.lock().unwrap()[1].clone();
    let derived = &identity.conversation_key;
    assert!(derived.starts_with(&format!("{OUTER}/ability/")));
    assert_eq!(
        SignedInDomains::profile_name(&identity),
        format!("disposable:{derived}")
    );
    assert_eq!(
        identity.profile_disposition,
        facts.identity.profile_disposition
    );
    assert_eq!(identity.agent_project_id, facts.identity.agent_project_id);
    assert_eq!(
        launcher.navigations.lock().unwrap().as_slice(),
        &[
            (OUTER.into(), outside.into()),
            (derived.clone(), ORIGIN.into())
        ]
    );
    assert_eq!(
        launcher.closed.lock().unwrap().as_slice(),
        std::slice::from_ref(derived)
    );
    assert!(!planes.sessions.has_open_session(derived));
    assert!(!reply.to_string().contains(&id));
    assert!(planes.sessions.has_open_session(OUTER));
    let snapshot = direct(&planes, 31, json!({"action":"snapshot"})).await;
    assert!(
        snapshot["state_text"]
            .as_str()
            .unwrap_or_default()
            .contains(outside),
        "{snapshot}"
    );

    let outer_profile = SignedInDomains::profile_name(&facts.identity);
    let derived_profile = SignedInDomains::profile_name(&identity);
    for (profile, uuid) in [
        (&outer_profile, "outer-profile"),
        (&derived_profile, "ability-profile"),
    ] {
        planes
            .signed_in
            .initialize_profile(&identity.agent_project_id, profile, uuid, true)
            .unwrap();
    }
    // Both profiles may visit the same site, but login evidence belongs only
    // to the profile that produced the read.
    planes
        .signed_in
        .record(&identity.agent_project_id, &outer_profile, ORIGIN)
        .unwrap();
    let read = json!({"outcome":"ok","state_text":"fixture page","url": ORIGIN});
    let classify = || {
        crate::private_content::classify_delivered(
            &planes,
            &identity,
            ReplyPlane::OwnBrowser,
            &read,
        )
    };
    assert_eq!(classify(), None);
    planes
        .signed_in
        .record(&identity.agent_project_id, &derived_profile, ORIGIN)
        .unwrap();
    assert_eq!(
        classify(),
        Some(crate::private_content::Source::SignedInSite)
    );
}

async fn direct(planes: &Planes, corr: u64, arguments: Value) -> Value {
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        REQUEST.0,
        REQUEST.1,
        corr,
        serde_json::to_vec(&json!({"name":"browser_use","arguments":arguments})).unwrap(),
    )
    .unwrap();
    let (sender, mut replies) = tokio::sync::mpsc::channel(4);
    crate::handle_tool_request_for_test_with_existing_planes(frame, &sender, planes)
        .await
        .unwrap();
    serde_json::from_slice(&replies.recv().await.unwrap().body).unwrap()
}

#[tokio::test]
async fn own_browser_launch_refusal_stops_the_guest_and_keeps_the_host_stage() {
    let mut planes = planes();
    let launcher = Arc::new(Launcher {
        refuse: true,
        ..Launcher::default()
    });
    planes.launch_service = Some(Arc::new(launcher.clone()));
    let facts = attended_facts();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let Err(Failure::Reply(reply)) =
        invoke(&planes, &facts, navigate(ORIGIN, 1), BROWSER_GUEST.to_vec()).await
    else {
        panic!("expected the browser launch failure to end the invocation");
    };
    assert_eq!(reply["outcome"], "internal_failure");
    assert_eq!(reply["detail"]["launch_stage"], "spawn");
    let wire: Value =
        serde_json::from_slice(&crate::tool_result::encode(reply.clone()).unwrap()).unwrap();
    assert_eq!(wire["errorCode"], "internal_failure");
    let text = wire["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains(
            "Browser and Computer Use could not start the browser process for this ability."
        ),
        "{text}"
    );
    assert!(
        text.contains("ask an operator to check Browser and Computer Use health"),
        "{text}"
    );
    assert!(launcher.navigations.lock().unwrap().is_empty());
    let (identity, id) = launcher.launches.lock().unwrap()[0].clone();
    assert_eq!(
        crate::browser_signed_in::SignedInDomains::profile_name(&identity),
        "default"
    );
    assert!(!reply.to_string().contains(&id));
    assert!(!planes.sessions.has_open_session(&identity.conversation_key));
}

#[tokio::test]
async fn own_browser_closes_after_a_guest_trap() {
    let mut planes = planes();
    let launcher = Arc::new(Launcher::default());
    planes.launch_service = Some(Arc::new(launcher.clone()));
    let facts = attended_facts();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let mut trapping = BROWSER_GUEST.to_vec();
    // Insert unreachable after ck.call and account for its byte in the
    // invoke function body and code section lengths.
    let code = trapping
        .windows(3)
        .position(|bytes| bytes == [0x0a, 0x1a, 2])
        .unwrap();
    trapping[code + 1] += 1;
    trapping[code + 15] += 1;
    let end = code + 27;
    assert_eq!(&trapping[end - 2..end + 1], &[0x10, 0, 0x0b]);
    trapping.insert(end, 0);
    let Err(Failure::Reply(reply)) = invoke(&planes, &facts, navigate(ORIGIN, 1), trapping).await
    else {
        panic!("expected a trap");
    };
    assert_eq!(reply["outcome"], "ability_trapped", "{reply}");
    let route = launcher.launches.lock().unwrap()[0]
        .0
        .conversation_key
        .clone();
    assert_eq!(launcher.navigations.lock().unwrap().len(), 1);
    assert_eq!(launcher.closed.lock().unwrap().as_slice(), &[route]);
}

#[tokio::test]
async fn own_browser_deadline_replies_before_a_stuck_driver_returns() {
    held_past_grace(false, false).await;
}

#[tokio::test]
async fn own_browser_launch_returning_after_grace_is_closed_without_navigating() {
    held_past_grace(true, false).await;
}

#[tokio::test]
async fn own_browser_revoke_answers_before_the_deadline_and_without_cancel() {
    held_past_grace(false, true).await;
}

#[tokio::test]
async fn own_browser_closes_on_cancel_and_suppression() {
    for cancel in [true, false] {
        let mut planes = planes();
        let gate = Arc::new(Semaphore::new(0));
        let launcher = Arc::new(Launcher {
            navigation_gate: Some(gate.clone()),
            ..Launcher::default()
        });
        planes.launch_service = Some(Arc::new(launcher.clone()));
        let facts = attended_facts();
        planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
        let job = tokio::spawn({
            let planes = planes.clone();
            async move { invoke(&planes, &facts, navigate(ORIGIN, 1), BROWSER_GUEST.to_vec()).await }
        });
        let started =
            tokio::time::timeout(Duration::from_secs(3), launcher.navigating.notified()).await;
        if started.is_ok() {
            if cancel {
                planes.cancellations.get(REQUEST).unwrap().cancel();
            } else {
                planes.routes.remove(REQUEST.0, REQUEST.1);
            }
        }
        gate.add_permits(1);
        started.expect("the fake reaches navigation");
        assert!(matches!(job.await.unwrap(), Err(Failure::Stopped)));
        let route = launcher.launches.lock().unwrap()[0]
            .0
            .conversation_key
            .clone();
        assert!(!planes.sessions.has_open_session(&route));
        assert_eq!(launcher.closed.lock().unwrap().as_slice(), &[route]);
    }
}

async fn held_past_grace(hold_launch: bool, revoke: bool) {
    let mut planes = planes();
    let gate = Arc::new(Semaphore::new(0));
    let launcher = Arc::new(Launcher {
        launch_gate: hold_launch.then(|| gate.clone()),
        navigation_gate: (!hold_launch).then(|| gate.clone()),
        ..Launcher::default()
    });
    planes.launch_service = Some(Arc::new(launcher.clone()));
    let facts = attended_facts();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let frame = request();
    let version = frame.header.ver;
    let terminal = Arc::new(TerminalArbiter::new(frame));
    let deadline = Instant::now() + Duration::from_secs(if revoke { 5 } else { 1 });
    let store = Arc::new(AbilityGrants::in_memory());
    let guard = bind_site_guard(&store, Some(deadline));
    let cancellation = planes.cancellations.register(REQUEST);
    let cancel = cancellation.handle.clone();
    let call_cancel = cancel.clone();
    let (writer, mut replies) = tokio::sync::mpsc::channel(4);
    let (proxy, worker_rx) = tokio::sync::mpsc::channel(4);
    let worker_planes = planes.clone();
    let worker_terminal = terminal.clone();
    let worker = async move {
        worker_terminal.register_packaged_invocation();
        let result = crate::grant_enforcement::scope(
            call_cancel.clone(),
            Invocation {
                planes: &worker_planes,
                facts: &facts,
                terminal: worker_terminal,
                guard,
                cancel: Some(call_cancel),
                deadline,
                request: REQUEST,
                acts: true,
            }
            .run(
                BROWSER_GUEST.to_vec(),
                "echo".into(),
                navigate(ORIGIN, 1),
                &mut Progress::default(),
            ),
        )
        .await;
        let Err(Failure::Reply(reply)) = result else {
            panic!("expected an ability refusal: {result:?}");
        };
        crate::send_tool_response(&proxy, version, REQUEST.0, REQUEST.1, REQUEST.2, reply).await
    };
    let arbiter = tokio::spawn(crate::terminal_arbiter::run_arbitrated_route(
        worker,
        worker_rx,
        writer,
        planes.clone(),
        cancellation,
        Arc::new(planes.health.enter_request()),
        terminal,
        deadline,
        deadline + Duration::from_secs(10),
    ));
    let checked = tokio::time::timeout(Duration::from_secs(6), async {
        if hold_launch {
            launcher.launched.notified().await;
        } else {
            launcher.navigating.notified().await;
        }
        if revoke {
            store
                .revoke("fixture-ability-agent", "@fixture/read-test")
                .unwrap()
                .unwrap();
        }
        let reply: Value = serde_json::from_slice(&replies.recv().await.unwrap().body).unwrap();
        if !hold_launch {
            launcher.killed.notified().await;
        }
        reply
    })
    .await;
    let answered_at = Instant::now();
    if revoke && checked.is_ok() {
        // Keep the plane stuck beyond the admitted deadline, even though its
        // parked guest slot already got the grant refusal.
        tokio::time::sleep_until(deadline).await;
    }
    // Let the blocking fake return even if the bounded check above failed.
    gate.add_permits(1);
    let reply = checked.expect("the reply and quarantined kill cannot wait for the blocking fake");
    if revoke {
        assert!(
            answered_at < deadline,
            "revoke must not wait for the deadline"
        );
        assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
        assert!(!cancel.is_cancelled(), "the outer call was not cancelled");
    } else {
        assert_eq!(reply["outcome"], "ability_deadline", "{reply}");
    }
    arbiter.await.unwrap();
    let route = launcher.launches.lock().unwrap()[0]
        .0
        .conversation_key
        .clone();
    tokio::time::timeout(Duration::from_secs(3), async {
        while planes.sessions.has_open_session(&route) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(launcher.closed.lock().unwrap().as_slice(), &[route]);
    if hold_launch {
        assert!(launcher.navigations.lock().unwrap().is_empty());
    }
}

fn consent_planes(consent: &crate::tests::ScriptedConsent) -> (Planes, Arc<Launcher>) {
    let grants = AgentGrants::in_memory(Some("ability-browser-fixture".into()))
        .with_clock(Arc::new(ManualWallClock::at(1_000)))
        .with_test_website_clock();
    consent.script.advertise_answer_uptime();
    consent_planes_with_grants(consent, Some(grants))
}

fn consent_planes_with_grants(
    consent: &crate::tests::ScriptedConsent,
    grants: Option<AgentGrants>,
) -> (Planes, Arc<Launcher>) {
    let mut planes = planes();
    let launcher = Arc::new(Launcher::default());
    planes.launch_service = Some(Arc::new(launcher.clone()));
    let management =
        crate::ManagementPlane::new(Arc::new(crate::management::PlatformResolver::new()))
            .with_isolated_storage(true);
    planes.management = Arc::new(match grants {
        Some(grants) => management.with_agent_grants(Arc::new(grants)),
        // The legacy store passes the initial offerability check. Freezing the
        // offer must still fail because there is no unified store to settle it.
        None => management.with_standing_browser_grants(Arc::new(StandingBrowserGrants::open(
            Arc::new(InMemoryStandingGrantStorage::new()),
            Some("legacy-site-fixture".into()),
        ))),
    });
    planes.browser = Arc::new(
        Arc::try_unwrap(planes.browser)
            .ok()
            .unwrap()
            .with_shared_grants(planes.management.browser_grants()),
    );
    let planes = planes.with_cingulate(Arc::new(consent.script.clone()), Arc::new(consent.store()));
    (planes, launcher)
}

fn accepted_website_answer(planes: &Planes, id: &str, choice: &str) -> Value {
    let store = planes.management.unified_agent_grants().unwrap();
    // The test desk and grant store share the same fixed suspend-inclusive clock.
    json!({
        "elicitation_id": id,
        "state": "answered",
        "answered_choice_id": choice,
        "answered_at_ms": store.now_ms(),
        "answered_uptime_ms": store.accepted_uptime_ms().unwrap(),
    })
}

async fn ask(planes: &Planes, facts: &AcceptedBindFacts) -> Result<Value, Failure> {
    crate::tool_dispatch::BROWSER_CONSENT_PARK_LIMIT
        .scope(
            Duration::from_secs(1),
            invoke(planes, facts, navigate(ORIGIN, 3), BROWSER_GUEST.to_vec()),
        )
        .await
}

fn assert_pending(result: Result<Value, Failure>, id: &str) {
    let Err(Failure::Reply(reply)) = result else {
        panic!("expected consent pending, got {result:?}");
    };
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    assert_eq!(reply["ask_id"], id);
    assert!(!reply.to_string().contains("browser_session_id"));
}

#[tokio::test]
async fn own_browser_in_call_site_approval_resumes_the_derived_navigation() {
    let consent = crate::tests::ScriptedConsent::new();
    let (planes, launcher) = consent_planes(&consent);
    consent.raises("in-call-site").script.then(
        CONSENT_AWAIT,
        Reply::Result(accepted_website_answer(
            &planes,
            "in-call-site",
            "allow_30m",
        )),
    );
    let facts = attended_facts();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let reply = ask(&planes, &facts).await.unwrap();
    assert_eq!(reply["url_final"], ORIGIN);
    let route = launcher.launches.lock().unwrap()[0]
        .0
        .conversation_key
        .clone();
    assert_ne!(route, facts.identity.conversation_key);
    let store = planes.management.unified_agent_grants().unwrap();
    let now = store.now_ms();
    let grants = store.live_rows(None, now).unwrap();
    assert_eq!(grants.len(), 1);
    let grant = &grants[0];
    assert_eq!(
        grant.holder,
        GrantHolder::Head {
            agent_id: facts.identity.agent_project_id.clone(),
        }
    );
    assert_eq!(grant.browser_target, Some(BrowserTarget::AgentProfile));
    assert_eq!(grant.subject, GrantSubject::Origin(ORIGIN.into()));
    assert_eq!(grant.expires_at_ms, Some(now + THIRTY_MINUTES_MS));
    assert_eq!(grant.card_ref.as_deref(), Some("in-call-site"));
    assert_eq!(
        launcher.navigations.lock().unwrap().as_slice(),
        &[(route.clone(), ORIGIN.into())]
    );
    assert_eq!(launcher.closed.lock().unwrap().as_slice(), &[route]);
}

#[tokio::test]
async fn own_browser_refuses_to_offer_site_consent_without_unified_grants() {
    let consent = crate::tests::ScriptedConsent::new();
    let (planes, launcher) = consent_planes_with_grants(&consent, None);
    let facts = attended_facts();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());

    let result = ask(&planes, &facts).await;
    let Err(Failure::Reply(reply)) = result else {
        panic!("expected a site consent refusal without a unified grant store, got {result:?}");
    };
    assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
    assert_eq!(
        reply["remedy"],
        crate::tool_dispatch::in_call_grant_remedy("undeliverable").unwrap(),
        "{reply}"
    );
    assert!(consent.cards().is_empty());
    assert!(launcher.navigations.lock().unwrap().is_empty());
    assert_eq!(launcher.closed.lock().unwrap().len(), 1);
    assert!(planes
        .management
        .browser_grants()
        .lock()
        .await
        .current_grants()
        .next()
        .is_none());
}

#[tokio::test]
async fn own_browser_late_site_answers_only_reuse_persisting_grants() {
    for (legacy, choice) in [(false, "allow_origin_always"), (true, "allow_30m")] {
        let consent = crate::tests::ScriptedConsent::new();
        consent.raises("first-site").unanswered("first-site");
        let (planes, launcher) = consent_planes(&consent);
        let facts = attended_facts();
        planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
        assert_pending(ask(&planes, &facts).await, "first-site");
        assert_eq!(launcher.closed.lock().unwrap().len(), 1);
        assert!(launcher.navigations.lock().unwrap().is_empty());

        let answer = if legacy {
            // A legacy answer without acceptance stamps cannot settle a frozen offer.
            json!({"elicitation_id":"first-site","state":"answered","answered_choice_id":choice})
        } else {
            accepted_website_answer(&planes, "first-site", choice)
        };
        consent.feed(json!([answer]));
        crate::call_context::ROUTE_GUARD
            .scope(Arc::new(planes.health.enter_request()), async {
                let live = crate::consent_drain::live_call(&request(), &facts, &planes).unwrap();
                planes
                    .consent_drain
                    .run(&planes.consent, &live)
                    .await
                    .unwrap();
            })
            .await;
        if legacy {
            consent.raises("second-site").unanswered("second-site");
            assert_pending(ask(&planes, &facts).await, "second-site");
            assert!(launcher.navigations.lock().unwrap().is_empty());
            assert_eq!(consent.cards().len(), 2);
        } else {
            let reply = ask(&planes, &facts).await.unwrap();
            assert_eq!(reply["url_final"], ORIGIN);
            assert_eq!(launcher.navigations.lock().unwrap().len(), 1);
            assert_eq!(consent.cards().len(), 1);
        }
        let launches = launcher.launches.lock().unwrap();
        assert_ne!(
            launches[0].0.conversation_key,
            launches[1].0.conversation_key
        );
        assert_eq!(launcher.closed.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn own_browser_codemode_detaches_site_consent_without_awaiting() {
    let consent = crate::tests::ScriptedConsent::new();
    consent.raises("detached-site");
    consent.script.then(
        crate::cingulate_client::wire::CONSENT_DETACH,
        crate::cingulate_client::Reply::Result(
            json!({"elicitation_id":"detached-site","state":"pending","detached":true}),
        ),
    );
    let (planes, launcher) = consent_planes(&consent);
    let head = attended_facts();
    let mut facts = head.clone().with_codemode_head(&head);
    facts.call_mode = subc_protocol::call_mode::CallMode::Codemode;
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    assert_pending(ask(&planes, &facts).await, "detached-site");
    let methods = consent.methods();
    assert!(methods
        .iter()
        .any(|method| method == crate::cingulate_client::wire::CONSENT_DETACH));
    assert!(!methods
        .iter()
        .any(|method| method == crate::cingulate_client::wire::CONSENT_AWAIT));
    assert!(launcher.navigations.lock().unwrap().is_empty());
    assert_eq!(launcher.closed.lock().unwrap().len(), 1);
}
