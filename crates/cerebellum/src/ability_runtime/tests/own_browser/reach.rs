use super::*;
use crate::ability_runtime::{
    bridge::browser_block_for_test, own_browser::BrowserRun, reply::packaged::Answer, PlaneCall,
};
use crate::browser_session::{
    BrowserClickOutcome, BrowserClickPosition, BrowserInputEvent, ClickDriveError, ClickNavigation,
};
use crate::snapshot_store::{
    AxRecord, BackendNodeIdentity, CommittedDocument, FrameDocument, RefRecord, SnapshotKind,
    SnapshotRef,
};

const CHILD_TEXT: &str = "private child text without a ref";
const REDIRECT: &str = "https://example.net/unpicked-landing";

#[derive(Default)]
pub(super) struct SiteFixture {
    pub(super) navigation_landing: Option<&'static str>,
    pub(super) snapshot_text: Option<&'static str>,
    snapshot_title: Option<&'static str>,
    snapshot_child: Option<&'static str>,
    snapshot_top_only: bool,
    click_landing: Option<&'static str>,
    live_url: Mutex<Option<&'static str>>,
    live_read_gate: Option<Arc<Semaphore>>,
    reading_live: tokio::sync::Notify,
    new_frame_loader: Mutex<Option<&'static str>>,
    frame_gate: Option<Arc<Semaphore>>,
    checking_frame: tokio::sync::Notify,
    frames_checked: Mutex<Vec<String>>,
    inputs: Mutex<Vec<&'static str>>,
}

impl SiteFixture {
    pub(super) fn records(&self, url: &str) -> Vec<AxRecord> {
        let record = |depth, role: &str, name: &str| AxRecord {
            depth,
            role: role.into(),
            name: name.into(),
            value: None,
            reference: None,
        };
        let mut records = Vec::new();
        if let Some(title) = self.snapshot_title {
            records.push(record(0, "RootWebArea", title));
        }
        records.push(record(
            records.len() as i64,
            "StaticText",
            self.snapshot_text.unwrap_or(url),
        ));
        records
    }

    pub(super) fn wait_on_live_read(&self) {
        self.reading_live.notify_one();
        pass(&self.live_read_gate);
    }

    pub(super) fn committed_document(&self, url: &str) -> CommittedDocument {
        let url = self.live_url.lock().unwrap().unwrap_or(url);
        let mut document = CommittedDocument::new(url, 1, "fixture-loader");
        document.security_origin =
            crate::classification::canonical_origin_from_url(url).unwrap_or_else(|| "null".into());
        document
    }

    pub(super) fn documents(&self, url: &str) -> Option<Vec<FrameDocument>> {
        let document = self.committed_document(url);
        let mut documents = vec![FrameDocument {
            frame_id: "top".into(),
            parent_id: None,
            loader_id: document.loader_id,
            url: document.url,
            ..child_document(&document.security_origin)
        }];
        if let Some(origin) = self.snapshot_child {
            documents.push(child_document(origin));
        } else if !self.snapshot_top_only {
            return None;
        }
        Some(documents)
    }

    pub(super) fn prepare_frame(&self, expected: &FrameDocument) -> bool {
        self.frames_checked
            .lock()
            .unwrap()
            .push(expected.loader_id.clone());
        self.checking_frame.notify_one();
        pass(&self.frame_gate);
        let loader = self
            .new_frame_loader
            .lock()
            .unwrap()
            .unwrap_or("child-loader");
        expected.loader_id == loader
    }

    pub(super) fn record_input(&self, action: &'static str) {
        self.inputs.lock().unwrap().push(action);
    }

    pub(super) fn click(
        &self,
        input: &mut dyn FnMut(BrowserInputEvent),
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        self.record_input("click");
        let position = BrowserClickPosition {
            x_css: 1.,
            y_css: 1.,
        };
        input(BrowserInputEvent::Press(position));
        input(BrowserInputEvent::Release(position));
        *self.live_url.lock().unwrap() = self.click_landing;
        Ok(BrowserClickOutcome::Clicked {
            position,
            navigation: ClickNavigation::NoneObserved { window_ms: 100 },
        })
    }
}

fn child_document(origin: &str) -> FrameDocument {
    FrameDocument {
        network: Default::default(),
        navigation_revision: 0,
        frame_id: "child".into(),
        parent_id: Some("top".into()),
        session_id: "fixture-session".into(),
        loader_id: "child-loader".into(),
        url: origin.into(),
        origin: origin.into(),
    }
}

fn assert_site_miss(answer: Answer) {
    let Answer::Abort(ending) = answer else {
        panic!("expected a site reach abort, got {answer:?}");
    };
    assert_eq!(ending.code, "ability_out_of_reach");
    assert_site_failure(ending.failure);
}

fn assert_site_failure(failure: Failure) {
    let Failure::Reply(value) = failure else {
        panic!("expected a terminal site reply, got {failure:?}");
    };
    assert_eq!(
        value,
        json!({"outcome":"ability_out_of_reach","detail":{"kind":"site"}})
    );
}

struct Blocks {
    planes: Planes,
    facts: AcceptedBindFacts,
    browser: BrowserRun,
    guard: Arc<InvocationGuard>,
    terminal: TerminalArbiter,
}

impl Blocks {
    fn new(planes: Planes) -> Self {
        let facts = attended_facts();
        planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
        Self {
            browser: BrowserRun::new(&planes, facts.identity.clone()).unwrap(),
            planes,
            facts,
            guard: guard(),
            terminal: TerminalArbiter::new(request()),
        }
    }

    async fn call(&self, args: Value) -> (Answer, bool, bool) {
        let cancel = self.planes.cancellations.register(REQUEST);
        let mut derived = self.facts.clone();
        derived.identity = self.browser.0.identity.clone();
        derived.identity.witness = self.facts.identity.witness.linked();
        let observation = CallObservation::new();
        let call = PlaneCall {
            conversation_key: OUTER,
            ..PlaneCall::direct(&self.planes, &derived, REQUEST, &observation)
        };
        crate::call_context::ROUTE_GUARD
            .scope(
                Arc::new(self.planes.health.enter_request()),
                crate::grant_enforcement::scope(
                    cancel.handle.clone(),
                    browser_block_for_test(call, &self.guard, &args, &self.browser.0),
                ),
            )
            .await
    }

    async fn open(&self) {
        let (answer, _, _) = self.call(navigate(ORIGIN, 1)).await;
        assert!(matches!(answer, Answer::Ok(_)), "{answer:?}");
    }

    async fn close(self) {
        self.browser.finish(&self.terminal, false).await;
    }
}

fn launcher_planes(site: SiteFixture) -> (Planes, Arc<Launcher>) {
    let mut planes = planes();
    let launcher = Arc::new(Launcher {
        site,
        ..Launcher::default()
    });
    planes.launch_service = Some(Arc::new(launcher.clone()));
    (planes, launcher)
}

#[tokio::test]
async fn install_check_package_reads_title_in_its_own_browser() {
    use std::{fs, path::Path};

    const TITLE: &str = r#"Catalog fixture · "Page title" \n"#;
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../abilities/install-check");
    // Installed packages use the byte loader on these two catalog members.
    let package = cerebellum_ability::package::load_bytes(
        &fs::read(folder.join("ability.json")).unwrap(),
        fs::read(folder.join("module.wasm")).unwrap(),
    )
    .unwrap();
    let operation = "page.title";
    let schemas = package.operation_schemas(operation).unwrap();
    let version = AbilityVersion::from_package(&package);
    assert!(!version.acts);
    assert_eq!(version.reach.sites, [ORIGIN]);

    let (planes, launcher) = launcher_planes(SiteFixture {
        snapshot_title: Some(TITLE),
        snapshot_top_only: true,
        ..SiteFixture::default()
    });
    let mut facts = attended_facts();
    facts.identity.session_kind = SessionKind::Subagent;
    facts.identity.profile_disposition = ProfileDisposition::Disposable;
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let row = GrantRow {
        agent_id: facts.identity.agent_project_id.clone(),
        ability: version.ability.clone(),
        reach: version.reach.clone(),
        reach_digest: version.reach_digest.clone(),
        acts_allowed: version.acts,
        picks: Picks {
            apps: vec![],
            sites: vec![ORIGIN.into()],
            stores: Default::default(),
        },
        granted_at_ms: 1,
        machine_uuid: None,
    };
    let store = Arc::new(AbilityGrants::in_memory());
    let snapshot = || store.snapshot(&row.agent_id, &row.ability).unwrap();
    store
        .compare_and_write(row.clone(), snapshot().stamp)
        .unwrap()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let guard = InvocationGuard::bind(
        &store,
        &row,
        snapshot().stamp,
        version,
        Some(deadline),
        None,
    )
    .unwrap();
    let cancel = planes.cancellations.register(REQUEST);
    let input = json!({});
    schemas.input().validate(&input, None).unwrap();
    let mut progress = Progress::default();
    let reply = crate::call_context::ROUTE_GUARD
        .scope(
            Arc::new(planes.health.enter_request()),
            crate::grant_enforcement::scope(
                cancel.handle.clone(),
                Invocation {
                    planes: &planes,
                    facts: &facts,
                    terminal: Arc::new(TerminalArbiter::new(request())),
                    guard,
                    cancel: Some(cancel.handle.clone()),
                    deadline,
                    request: REQUEST,
                    acts: row.acts_allowed,
                }
                .run(
                    package.module_bytes().unwrap().to_vec(),
                    operation.into(),
                    input,
                    &mut progress,
                ),
            ),
        )
        .await
        .unwrap();
    schemas.output().validate(&reply, None).unwrap();
    assert_eq!(reply, json!({"title": TITLE}));
    assert_eq!(progress.host_calls, 1);
    assert!(!progress.acted);

    let navigations = launcher.navigations.lock().unwrap();
    let [(route, url)] = navigations.as_slice() else {
        panic!("expected one navigation, got {navigations:?}");
    };
    assert!(route.starts_with(&format!("{OUTER}/ability/")));
    assert_eq!(url, ORIGIN);
    assert_eq!(
        launcher.closed.lock().unwrap().as_slice(),
        std::slice::from_ref(route)
    );
}

#[tokio::test]
async fn navigate_uses_live_landing_not_just_reported_url() {
    let (planes, launcher) = launcher_planes(SiteFixture {
        navigation_landing: Some(REDIRECT),
        ..SiteFixture::default()
    });
    let facts = attended_facts();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let failure = invoke(&planes, &facts, navigate(ORIGIN, 1), BROWSER_GUEST.to_vec())
        .await
        .unwrap_err();
    assert_site_failure(failure);
    assert_eq!(launcher.navigations.lock().unwrap()[0].1, ORIGIN);
}

#[test]
fn navigate_waiting_for_a_launch_worker_cannot_launch_after_its_deadline() {
    use std::{
        future::{poll_fn, Future},
        task::Poll,
    };

    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(async {
            let (planes, launcher) = launcher_planes(SiteFixture::default());
            let mut blocks = Blocks::new(planes);
            let store = Arc::new(AbilityGrants::in_memory());
            let deadline = Instant::now() + Duration::from_secs(1);
            blocks.guard = bind_site_guard(&store, Some(deadline));
            let (ready, worker_held) = tokio::sync::oneshot::channel();
            let (release, queued) = std::sync::mpsc::channel::<()>();
            let worker = tokio::task::spawn_blocking(move || {
                ready.send(()).unwrap();
                let _ = queued.recv();
            });
            worker_held.await.unwrap();
            let call = blocks.call(navigate(ORIGIN, 1));
            tokio::pin!(call);
            poll_fn(|cx| {
                assert!(call.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            let status = blocks.planes.sessions.status(
                &blocks.browser.0.identity.conversation_key,
                blocks.planes.lease_clock.as_ref(),
                std::time::SystemTime::now(),
            );
            assert_ne!(
                status["outcome"], "no_session",
                "a launch slot was reserved: {status}"
            );
            tokio::time::advance(Duration::from_secs(2)).await;
            release.send(()).unwrap();
            worker.await.unwrap();
            let (answer, dispatched, delivered) = call.await;
            assert!(
                matches!(answer, Answer::Error(ref error) if error["code"] == "launch_cancelled"),
                "{answer:?}"
            );
            assert!(!dispatched && !delivered);
            assert!(launcher.launches.lock().unwrap().is_empty());
        });
}

#[tokio::test]
async fn route_loss_during_the_post_action_read_suppresses_the_reply() {
    let gate = Arc::new(Semaphore::new(0));
    let (planes, launcher) = launcher_planes(SiteFixture {
        live_read_gate: Some(gate.clone()),
        ..SiteFixture::default()
    });
    let blocks = Blocks::new(planes);
    let unbind = async {
        let reached = tokio::time::timeout(
            Duration::from_secs(3),
            launcher.site.reading_live.notified(),
        )
        .await;
        blocks.planes.routes.remove(REQUEST.0, REQUEST.1);
        gate.add_permits(1);
        reached.expect("the action reached the post-dispatch document read");
    };
    let ((answer, dispatched, delivered), ()) =
        tokio::join!(blocks.call(navigate(ORIGIN, 1)), unbind);
    let Answer::Abort(ending) = answer else {
        panic!("expected a suppressed reply, got {answer:?}");
    };
    assert_eq!(ending.code, "ability_suppressed");
    assert!(dispatched && !delivered);
    blocks.close().await;
}

#[tokio::test]
async fn snapshot_and_read_page_withhold_text_only_unpicked_document() {
    for (child, proven, reaches) in [
        (Some(UNPICKED_SITE), false, false),
        (None, false, false),
        (Some(ORIGIN), false, true),
        (None, true, true),
    ] {
        let (planes, _) = launcher_planes(SiteFixture {
            snapshot_child: child,
            snapshot_top_only: proven,
            snapshot_text: Some(CHILD_TEXT),
            ..SiteFixture::default()
        });
        let facts = attended_facts();
        planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
        let mut read = navigate(ORIGIN, 1);
        read["read_page"] = json!(true);
        match invoke(&planes, &facts, read, BROWSER_GUEST.to_vec()).await {
            Ok(reply) if reaches => assert_child_text(&reply),
            Err(failure) if !reaches => assert_site_failure(failure),
            result => panic!("unexpected navigate with read_page: {result:?}"),
        }

        let blocks = Blocks::new(planes);
        blocks.open().await;
        let (answer, _, delivered) = blocks.call(json!({"action":"snapshot"})).await;
        assert_eq!(reaches, delivered, "{answer:?}");
        match answer {
            Answer::Ok(reply) if reaches => assert_child_text(&reply),
            answer if !reaches => assert_site_miss(answer),
            answer => panic!("unexpected snapshot: {answer:?}"),
        }
        blocks.close().await;
    }
}

fn assert_child_text(reply: &Value) {
    assert!(
        reply["state_text"]
            .as_str()
            .unwrap_or_default()
            .contains(CHILD_TEXT),
        "{reply}"
    );
}

fn with_standing_sites(mut planes: Planes) -> Planes {
    use crate::{
        authorization::GrantStore,
        browser_standing_grants::{
            InMemoryStandingGrantStorage, StandingBrowserGrants, StandingSubject,
        },
    };
    let standing = Arc::new(StandingBrowserGrants::open(
        Arc::new(InMemoryStandingGrantStorage::new()),
        Some("fixture-site-grant".into()),
    ));
    for origin in [ORIGIN, UNPICKED_SITE] {
        standing
            .record(
                "fixture-ability-agent",
                StandingSubject::Origin(origin.into()),
                4,
                vec![],
                None,
                "fixture-consent",
            )
            .unwrap();
    }
    planes.browser = Arc::new(
        Arc::try_unwrap(planes.browser)
            .ok()
            .unwrap()
            .with_grants_installed(GrantStore::default().with_standing_grants(standing)),
    );
    planes
}

async fn retain_target(blocks: &Blocks, site: &SiteFixture, origin: &str) -> Value {
    use crate::classification::{
        classify_non_type, ElementClassificationInput, NodeIdentityInput,
        NonTypeClassificationInput, TargetKind,
    };
    let reference = RefRecord {
        frame_document: Some(child_document(origin)),
        captured: SnapshotRef::new("e1", "textbox", "the child field", 0).unwrap(),
        frame_path: vec!["top".into(), "child".into()],
        backend_identity: Some(BackendNodeIdentity::new("target", "child", 42).unwrap()),
        raw_role: None,
        raw_name: None,
        classification: Ok(Box::new(
            classify_non_type(&NonTypeClassificationInput::new(
                1,
                ElementClassificationInput::new(
                    NodeIdentityInput::new("target", "child", 42),
                    TargetKind::Input,
                )
                .input_type("text"),
                origin,
            ))
            .unwrap(),
        )),
    };
    blocks
        .planes
        .browser
        .retain_text_snapshot(
            &blocks.browser.0.identity,
            SnapshotKind::Actionable,
            &[AxRecord {
                depth: 0,
                role: "textbox".into(),
                name: "the child field".into(),
                value: None,
                reference: Some("e1".into()),
            }],
            None,
            vec![reference],
            8192,
            Some(site.committed_document(ORIGIN)),
        )
        .await
        .unwrap()["snapshot_id"]
        .clone()
}

fn click(snapshot_id: &Value) -> Value {
    json!({"action":"click","snapshot_id":snapshot_id,"ref":"e1","intent":"focus the fixture field",
        "severity":{"tier":2,"credential":false,"financial":false}})
}

#[tokio::test]
async fn click_type_and_press_key_cannot_use_an_unpicked_frame_with_standing_grant() {
    let (planes, launcher) = launcher_planes(SiteFixture::default());
    let blocks = Blocks::new(with_standing_sites(planes));
    blocks.open().await;
    // Inject the retained ref directly: the guarded snapshot path would
    // already withhold it. The input boundary must not rely on that check.
    let target = retain_target(&blocks, &launcher.site, UNPICKED_SITE).await;
    for action in [
        click(&target),
        json!({"action":"type","snapshot_id":target,"ref":"e1","text":"test"}),
        json!({"action":"press_key","snapshot_id":target,"ref":"e1","key":"escape"}),
    ] {
        let (answer, dispatched, delivered) = blocks.call(action).await;
        assert_site_miss(answer);
        assert!(!dispatched && !delivered);
    }
    assert!(launcher.site.frames_checked.lock().unwrap().is_empty());
    assert!(launcher.site.inputs.lock().unwrap().is_empty());
    blocks.close().await;
}

#[tokio::test]
async fn a_picked_frame_replaced_after_resolution_receives_no_input() {
    let gate = Arc::new(Semaphore::new(0));
    let (planes, launcher) = launcher_planes(SiteFixture {
        frame_gate: Some(gate.clone()),
        ..SiteFixture::default()
    });
    let blocks = Blocks::new(with_standing_sites(planes));
    blocks.open().await;
    let target = retain_target(&blocks, &launcher.site, ORIGIN).await;
    let replace = async {
        let reached = tokio::time::timeout(
            Duration::from_secs(3),
            launcher.site.checking_frame.notified(),
        )
        .await;
        *launcher.site.new_frame_loader.lock().unwrap() = Some("replacement-loader");
        gate.add_permits(1);
        reached.expect("the resolved ref reached the driver");
    };
    let ((answer, _, _), ()) = tokio::join!(blocks.call(click(&target)), replace);
    let Answer::Error(error) = answer else {
        panic!("expected a stale ref, got {answer:?}");
    };
    assert_eq!(error["code"], "stale_snapshot", "{error}");
    assert_eq!(
        launcher.site.frames_checked.lock().unwrap().as_slice(),
        &["child-loader"]
    );
    assert!(launcher.site.inputs.lock().unwrap().is_empty());
    blocks.close().await;
}

#[tokio::test]
async fn a_redirect_after_click_withholds_the_reply_but_counts_the_input() {
    let (planes, launcher) = launcher_planes(SiteFixture {
        click_landing: Some(REDIRECT),
        ..SiteFixture::default()
    });
    let blocks = Blocks::new(with_standing_sites(planes));
    blocks.open().await;
    let target = retain_target(&blocks, &launcher.site, ORIGIN).await;
    let (answer, dispatched, delivered) = blocks.call(click(&target)).await;
    assert_site_miss(answer);
    assert!(dispatched && !delivered);
    assert_eq!(launcher.site.inputs.lock().unwrap().as_slice(), &["click"]);
    blocks.close().await;
}

#[tokio::test]
async fn non_navigation_uses_the_live_top_page_before_dispatch() {
    let (planes, launcher) = launcher_planes(SiteFixture::default());
    let blocks = Blocks::new(with_standing_sites(planes));
    blocks.open().await;
    *launcher.site.live_url.lock().unwrap() = Some(REDIRECT);
    for action in [
        json!({"action":"snapshot"}),
        json!({"action":"scroll","direction":"down"}),
    ] {
        let (answer, dispatched, delivered) = blocks.call(action).await;
        assert_site_miss(answer);
        assert!(!dispatched && !delivered);
    }
    blocks.close().await;
}

#[tokio::test]
async fn a_site_consent_wait_does_not_resume_a_click_on_an_unpicked_top_page() {
    use crate::cingulate_client::{wire::CONSENT_AWAIT, Reply};
    let consent = crate::tests::ScriptedConsent::new();
    let (planes, launcher) = consent_planes(&consent, true);
    let blocks = Blocks::new(planes);
    blocks.open().await;
    let target = retain_target(&blocks, &launcher.site, ORIGIN).await;
    let (called, call_started) = tokio::sync::oneshot::channel();
    let (answer, approval) = tokio::sync::oneshot::channel();
    consent.raises("held-site");
    consent.script.then(
        CONSENT_AWAIT,
        Reply::Controlled {
            called,
            reply: approval,
        },
    );
    let mut args = click(&target);
    args["severity"]["tier"] = json!(3);
    let (result, dispatched, delivered) = {
        let call = blocks.call(args);
        tokio::pin!(call);
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::select! {
                started = call_started => started.expect("the click asked for consent"),
                result = &mut call => panic!("the click completed before asking for consent: {result:?}"),
            }
        }).await.expect("the click must reach the consent wait");
        *launcher.site.live_url.lock().unwrap() = Some(REDIRECT);
        answer
            .send(json!({"elicitation_id":"held-site","state":"answered",
            "answered_choice_id":"allow_30m"}))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), &mut call)
            .await
            .expect("the held click and its approval must settle")
    };
    assert_site_miss(result);
    assert!(!dispatched && !delivered);
    assert!(launcher.site.frames_checked.lock().unwrap().is_empty());
    assert!(launcher.site.inputs.lock().unwrap().is_empty());
    blocks.close().await;
}
