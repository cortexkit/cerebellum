use super::*;
use subc_protocol::call_mode::CallMode;
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};

const HEAD: u16 = 12;
const RUN: u16 = 13;
const ALIAS: u16 = 14;
const BROKER: u16 = 15;
const CHAT: &str = "prefrontal-head:s-1:4";
const RUN_SCOPE: &str = "fixture-run";
const RELAY: u16 = 16;
const FLOW: u16 = 17;
const RELAY_CHAT: &str = "relay-chat";

async fn bind(
    planes: &Planes,
    channel: u16,
    module: &str,
    session: &str,
    scope: Option<ScopeStamp>,
    mode: CallMode,
    target: RouteTarget,
) {
    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: Some(mode),
        route_channel: channel,
        epoch: 3,
        target,
        identity: BindIdentity::new("test", session),
        principal: Some(reserved(module)),
        consumer_capabilities: None,
        admission_facts: None,
        scope,
    };
    let reply = bind_reply(planes, bind).await;
    assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
    assert!(planes.routes.accepted_bind_for_test(channel, 3).is_some());
}

async fn bind_reply(planes: &Planes, bind: ModuleControlRequest) -> Frame {
    let request = Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        0,
        0,
        2,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();
    let (writer, mut output) = mpsc::channel(8);
    exchange(planes, &writer, &mut output, request).await
}

fn tools() -> RouteTarget {
    RouteTarget::ToolProvider {
        module_id: "cerebellum".into(),
    }
}

async fn runner_browser() -> Planes {
    launch_runner(runner_planes()).await
}

fn runner_planes() -> Planes {
    permission_support::planes(
        Arc::new(HealthState::new()),
        Some(config()),
        cerebellum::JournalPersistence::Isolated,
    )
}

async fn launch_runner(mut planes: Planes) -> Planes {
    planes.launch_service = Some(Arc::new(RecordingLauncher::default()));
    planes.scopes = Arc::new(cerebellum::scope_watch::ScopeRevocation::with_intervals(
        Duration::from_millis(25),
        HANG_GUARD,
    ));
    bind(
        &planes,
        HEAD,
        "thalamus-harness",
        "raw-runner-session",
        Some(chat_stamp()),
        CallMode::Classic,
        tools(),
    )
    .await;
    launch_on(&planes, HEAD).await;
    assert!(planes.sessions.has_open_session(CHAT));
    planes
}

fn chat_stamp() -> ScopeStamp {
    scope_stamp(4, true).with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some("test-project".into()))
            .with_delegates(true),
    )
}

async fn launch_on(planes: &Planes, channel: u16) {
    let (writer, mut output) = mpsc::channel(8);
    let launched = exchange(
        planes,
        &writer,
        &mut output,
        request_on(channel, 3, "browser_use", json!({"action":"launch"})),
    )
    .await;
    assert_eq!(
        body(&launched)["outcome"],
        "launched",
        "{}",
        body(&launched)
    );
}

async fn bind_raw_alias(planes: &Planes) {
    bind(planes, ALIAS, "aft", CHAT, None, CallMode::Classic, tools()).await;
    let alias = planes.routes.accepted_bind_for_test(ALIAS, 3).unwrap();
    assert!(!alias.admits_session_calls());
}

fn capture(planes: &Planes, channel: u16, scope_ref: &str) -> String {
    let facts = planes.routes.accepted_bind_for_test(channel, 3).unwrap();
    let reply = cerebellum::mint_image_handle_for_test(
        planes,
        &facts,
        scope_ref,
        json!({
            "image": {"mime":"image/png","data_b64":ONE_BY_ONE_PNG_B64}
        }),
    );
    reply["image_handle"].as_str().unwrap().into()
}

#[tokio::test]
async fn unadmitted_raw_label_goodbye_cannot_close_a_runner_browser() {
    let planes = runner_browser().await;
    bind_raw_alias(&planes).await;
    let (writer, _output) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(goodbye(ALIAS), &writer, &planes)
        .await
        .unwrap();
    assert!(planes.routes.accepted_bind_for_test(ALIAS, 3).is_none());
    assert!(
        planes.sessions.has_open_session(CHAT),
        "the label-only route closed the runner's browser"
    );
}

#[tokio::test]
async fn unadmitted_raw_label_does_not_count_as_the_last_runner_route() {
    let planes = runner_browser().await;
    bind_raw_alias(&planes).await;
    let _handle = capture(&planes, HEAD, "s-1");
    assert_eq!(planes.image_handle_store().held(), 1);
    let (writer, mut output) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(goodbye(HEAD), &writer, &planes)
        .await
        .unwrap();
    assert!(planes.routes.accepted_bind_for_test(ALIAS, 3).is_some());
    assert!(
        planes.sessions.has_open_session(CHAT),
        "a scoped transport close is not definitive"
    );
    assert_eq!(
        planes.image_handle_store().held(),
        0,
        "the label-only route kept the chat's in-memory handles alive"
    );
    let question = next_describe(&mut output).await;
    answer_describe(
        &planes,
        &writer,
        &question,
        FrameType::Response,
        describe_answer("live", Some(4), true, true),
    )
    .await;
}

#[tokio::test]
async fn unadmitted_scoped_alias_cannot_register_a_chat_for_epoch_teardown() {
    let planes = runner_browser().await;
    for epoch in [1, 2] {
        let stamp = ScopeStamp::new(reserved("aft"), "fixture-observer", epoch, ScopeKind::Head);
        bind(
            &planes,
            ALIAS,
            "aft",
            CHAT,
            Some(stamp),
            CallMode::Classic,
            tools(),
        )
        .await;
    }
    // A teardown marks the session terminal before its asynchronous cleanup
    // finishes. Ask status instead of racing that cleanup.
    let (writer, mut output) = mpsc::channel(8);
    let status = exchange(
        &planes,
        &writer,
        &mut output,
        request_on(HEAD, 4, "browser_use", json!({"action":"status"})),
    )
    .await;
    assert_eq!(
        body(&status)["outcome"],
        "ready",
        "the observer's epoch change retired the runner's browser: {}",
        body(&status)
    );
}

fn run_stamp(epoch: u64) -> ScopeStamp {
    let owner = reserved("prefrontal");
    ScopeStamp::new(owner.clone(), RUN_SCOPE, epoch, ScopeKind::Ephemeral)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some("test-project".into()))
                .with_run_id(Some(RUN_SCOPE.into())),
        )
        .with_parent(Some(ScopeParent::new(owner, "s-1", 4)))
        .with_parent_state(Some(ParentState::Linked))
}

/// A `live` describe answer carrying the daemon's stamp for exactly `stamp`.
fn live_as(stamp: &ScopeStamp) -> Value {
    let mut answer = describe_answer("live", Some(stamp.scope_epoch), true, true);
    answer["scope"] = json!(stamp);
    answer
}

async fn bind_run(planes: &Planes) {
    bind_run_at(planes, RUN, 1).await;
}

async fn bind_run_at(planes: &Planes, channel: u16, epoch: u64) {
    bind(
        planes,
        channel,
        "basal",
        "raw-run-session",
        Some(run_stamp(epoch)),
        CallMode::Codemode,
        tools(),
    )
    .await;
    assert_eq!(
        planes
            .routes
            .accepted_bind_for_test(channel, 3)
            .unwrap()
            .identity
            .conversation_key,
        CHAT
    );
}

async fn bind_image_broker(planes: &Planes) {
    bind(
        planes,
        BROKER,
        "broca",
        "privacy-broker",
        None,
        CallMode::Classic,
        RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
    .await;
}

fn resolve_image(stamp: &ScopeStamp, handle: &str) -> Frame {
    let scope = ScopeParent::new(stamp.owner.clone(), &stamp.scope_ref, stamp.scope_epoch);
    let mut params = json!({"scope":scope,"handle":handle});
    if stamp.parent_state == Some(ParentState::Linked) {
        params["parent_scope"] = json!(stamp
            .parent
            .as_ref()
            .expect("a linked fixture has a parent"));
    }
    Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        BROKER,
        3,
        5,
        serde_json::to_vec(&json!({"method":"image.resolve", "params":params})).unwrap(),
    )
    .unwrap()
}

async fn describe_scope(output: &mut mpsc::Receiver<Frame>, scope_ref: &str) -> Frame {
    let query = consent_frame(output).await;
    assert_eq!(
        (query.header.ty, query.header.channel),
        (FrameType::Request, 0),
        "resolve answered before it checked the stamped scope"
    );
    assert_eq!(
        body(&query),
        json!({"op":"scope.describe","owner":reserved("prefrontal"), "ref":scope_ref})
    );
    query
}

#[tokio::test]
async fn replayed_screenshot_cannot_resolve_after_end_even_when_close_was_lost() {
    let planes = runner_browser().await;
    bind_image_broker(&planes).await;
    grant_browser(&planes, "https://requested.example:8443", vec![]).await;
    grant_browser(&planes, "https://landed.example:8443", vec![]).await;
    let (writer, mut output) = mpsc::channel(8);
    let navigated = exchange(
        &planes,
        &writer,
        &mut output,
        request_on(
            HEAD,
            6,
            "browser_use",
            json!({
                "action":"navigate", "url":"https://requested.example:8443/",
                "intent":"open the page for a screenshot", "wait":"settle",
                "severity":{"tier":1, "credential":false, "financial":false},
            }),
        ),
    )
    .await;
    assert_eq!(body(&navigated)["outcome"], "ok", "{}", body(&navigated));

    // Let normal keyed admission record the screenshot and its caller.
    let key = "screenshot-replay";
    let screenshot = |corr| {
        keyed_on(
            HEAD,
            corr,
            "browser_use",
            json!({"action":"screenshot"}),
            key,
        )
    };
    let captured = exchange(&planes, &writer, &mut output, screenshot(7)).await;
    let captured_body = body(&captured);
    assert_eq!(captured_body["outcome"], "ok", "{captured_body}");
    let handle = captured_body["image_handle"]
        .as_str()
        .expect("screenshot has a handle");
    assert!(planes.scopes.control.connect(&writer));
    let replayed = exchange(&planes, &writer, &mut output, screenshot(8)).await;
    assert_eq!(body(&replayed)["image_handle"], handle);

    cerebellum::handle_frame_for_test(resolve_image(&chat_stamp(), handle), &writer, &planes)
        .await
        .unwrap();
    let query = describe_scope(&mut output, "s-1").await;
    answer_describe(
        &planes,
        &writer,
        &query,
        FrameType::Response,
        describe_answer("ended", Some(4), true, true),
    )
    .await;
    let refused = consent_frame(&mut output).await;
    assert!(!refused.header.flags.is_binary());
    assert_eq!(body(&refused)["outcome"], "image_unavailable");
    assert_eq!(
        planes.image_handle_store().held(),
        1,
        "refusal must not rely on a purge"
    );
}

#[tokio::test]
async fn live_linked_run_image_checks_the_capture_and_borrowed_head_epochs() {
    let planes = runner_browser().await;
    bind_run(&planes).await;
    bind_image_broker(&planes).await;
    let (writer, mut output) = mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    let handle = capture(&planes, RUN, RUN_SCOPE);
    for (status, binary) in [("live", true), ("ended", false)] {
        cerebellum::handle_frame_for_test(resolve_image(&run_stamp(1), &handle), &writer, &planes)
            .await
            .unwrap();
        let run = describe_scope(&mut output, RUN_SCOPE).await;
        answer_describe(
            &planes,
            &writer,
            &run,
            FrameType::Response,
            live_as(&run_stamp(1)),
        )
        .await;
        let head = describe_scope(&mut output, "s-1").await;
        let head_answer = if binary {
            live_as(&chat_stamp())
        } else {
            describe_answer(status, Some(4), true, true)
        };
        answer_describe(&planes, &writer, &head, FrameType::Response, head_answer).await;
        let reply = consent_frame(&mut output).await;
        assert_eq!(reply.header.flags.is_binary(), binary);
        if !binary {
            assert_eq!(body(&reply)["outcome"], "image_unavailable");
        }
    }
    assert_eq!(planes.image_handle_store().held(), 1);
    let known_end = exchange(
        &planes,
        &writer,
        &mut output,
        resolve_image(&run_stamp(1), &handle),
    )
    .await;
    assert_eq!(
        body(&known_end)["outcome"],
        "image_unavailable",
        "a known dead head must not be described again"
    );
}

#[tokio::test]
async fn unreadable_scope_answer_refuses_a_held_handle() {
    let planes = runner_browser().await;
    bind_image_broker(&planes).await;
    let handle = capture(&planes, HEAD, "s-1");
    let (writer, mut output) = mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    cerebellum::handle_frame_for_test(resolve_image(&chat_stamp(), &handle), &writer, &planes)
        .await
        .unwrap();
    let query = describe_scope(&mut output, "s-1").await;
    answer_describe(
        &planes,
        &writer,
        &query,
        FrameType::Response,
        json!({"op":"scope.describe","status":true}),
    )
    .await;
    let reply = consent_frame(&mut output).await;
    assert!(!reply.header.flags.is_binary());
    assert_eq!(body(&reply)["outcome"], "image_unavailable");
}

#[tokio::test]
async fn unanswered_scope_describe_refuses_a_held_handle() {
    let mut planes = runner_browser().await;
    planes.scopes = Arc::new(cerebellum::scope_watch::ScopeRevocation::with_intervals(
        HANG_GUARD,
        Duration::from_millis(25),
    ));
    bind_image_broker(&planes).await;
    let handle = capture(&planes, HEAD, "s-1");
    let (writer, mut output) = mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    cerebellum::handle_frame_for_test(resolve_image(&chat_stamp(), &handle), &writer, &planes)
        .await
        .unwrap();
    let _unanswered = describe_scope(&mut output, "s-1").await;
    let reply = consent_frame(&mut output).await;
    assert!(!reply.header.flags.is_binary());
    assert_eq!(body(&reply)["outcome"], "image_unavailable");
    assert_eq!(planes.scopes.control.outstanding(), 0);
}

#[tokio::test]
async fn an_epoch_advance_during_describe_cannot_authorize_the_old_handle() {
    let planes = runner_browser().await;
    bind_image_broker(&planes).await;
    let handle = capture(&planes, HEAD, "s-1");
    let (writer, mut output) = mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    cerebellum::handle_frame_for_test(resolve_image(&chat_stamp(), &handle), &writer, &planes)
        .await
        .unwrap();
    let query = describe_scope(&mut output, "s-1").await;
    // Advance only the register: a late positive answer must be refused even
    // before the bind handler's asynchronous cleanup has purged this key.
    assert!(matches!(
        planes.scopes.note_bind(&scope_stamp(5, true), None),
        cerebellum::scope_watch::BindEpoch::Advanced { .. }
    ));
    answer_describe(
        &planes,
        &writer,
        &query,
        FrameType::Response,
        live_as(&chat_stamp()),
    )
    .await;
    let reply = consent_frame(&mut output).await;
    assert!(!reply.header.flags.is_binary());
    assert_eq!(body(&reply)["outcome"], "image_unavailable");
    assert_eq!(planes.image_handle_store().held(), 1);
}

#[tokio::test]
async fn definitive_head_end_retires_a_linked_runs_handle_before_rebind() {
    let planes = runner_browser().await;
    bind_run(&planes).await;
    let handle = capture(&planes, RUN, RUN_SCOPE);
    bind_image_broker(&planes).await;
    let (writer, mut output) = mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    cerebellum::handle_frame_for_test(resolve_image(&run_stamp(1), &handle), &writer, &planes)
        .await
        .unwrap();
    for stamp in [run_stamp(1), chat_stamp()] {
        let query = describe_scope(&mut output, &stamp.scope_ref).await;
        answer_describe(
            &planes,
            &writer,
            &query,
            FrameType::Response,
            live_as(&stamp),
        )
        .await;
    }
    let before = consent_frame(&mut output).await;
    assert!(
        before.header.flags.is_binary(),
        "the broker should resolve the run's image while the head is live"
    );

    cerebellum::handle_frame_for_test(goodbye(HEAD), &writer, &planes)
        .await
        .unwrap();
    let question = next_describe(&mut output).await;
    assert_eq!(
        planes.image_handle_store().held(),
        1,
        "the still-bound run holds the head conversation until a definitive end"
    );
    answer_describe(
        &planes,
        &writer,
        &question,
        FrameType::Response,
        describe_answer("ended", Some(4), true, true),
    )
    .await;
    tokio::time::timeout(HANG_GUARD, async {
        while planes.sessions.has_open_session(CHAT) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the watcher had not processed the definitive head end");
    assert!(
        planes.routes.accepted_bind_for_test(RUN, 3).is_some(),
        "the test must not rely on ordered closing of the run"
    );
    let after = exchange(
        &planes,
        &writer,
        &mut output,
        resolve_image(&run_stamp(1), &handle),
    )
    .await;
    assert!(
        !after.header.flags.is_binary(),
        "the old screenshot was still resolvable"
    );
    assert_eq!(body(&after)["outcome"], "image_unavailable");
}

async fn bind_mixed_head(planes: &Planes) {
    // The run must first choose the runner's conversation, not the relay's.
    bind_run(planes).await;
    bind(
        planes,
        RELAY,
        "prefrontal",
        RELAY_CHAT,
        Some(chat_stamp()),
        CallMode::Classic,
        tools(),
    )
    .await;
    launch_on(planes, RELAY).await;
    assert!(planes.sessions.has_open_session(RELAY_CHAT));
}

#[tokio::test]
async fn live_head_watch_continues_while_a_closed_runner_key_has_images() {
    let planes = runner_browser().await;
    bind_mixed_head(&planes).await;
    let _handle = capture(&planes, RUN, RUN_SCOPE);
    let (writer, mut output) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(goodbye(HEAD), &writer, &planes)
        .await
        .unwrap();
    let first = next_describe(&mut output).await;
    answer_describe(
        &planes,
        &writer,
        &first,
        FrameType::Response,
        describe_answer("live", Some(4), true, true),
    )
    .await;
    assert!(planes.routes.accepted_bind_for_test(RELAY, 3).is_some());
    assert_eq!(planes.image_handle_store().held(), 1);
    let second = tokio::time::timeout(Duration::from_secs(2), next_describe(&mut output))
        .await
        .expect("the live answer must not stop observation while the runner image is held");
    answer_describe(
        &planes,
        &writer,
        &second,
        FrameType::Response,
        describe_answer("ended", Some(4), true, true),
    )
    .await;
    tokio::time::timeout(HANG_GUARD, async {
        while planes.sessions.has_open_session(CHAT) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(planes.image_handle_store().held(), 0);
}

// Keep the browser's agent permissions. For cleanup we also need a grant
// that ends with the conversation. ManagementPlane::new records that kind
// of grant, while with_agent_grants records answers for the whole agent.
fn use_conversation_questions(planes: &mut Planes) {
    use cerebellum::browser_standing_grants::{
        InMemoryStandingGrantStorage, StandingBrowserGrants,
    };
    let resolver = cerebellum::computer_capability::apps::PlatformResolver::new();
    let standing = StandingBrowserGrants::open(
        Arc::new(InMemoryStandingGrantStorage::new()),
        Some("test-machine".into()),
    );
    Arc::get_mut(&mut planes.management).unwrap().websites =
        cerebellum::management::ManagementPlane::new(Arc::new(resolver))
            .websites
            .with_standing_browser_grants(Arc::new(standing));
}

async fn allow_site(planes: &Planes, conversation: &str) {
    use cerebellum::cingulate_client::desk::Ending;
    use cerebellum::website_grants::{BrowserGrantChoice, BrowserGrantSettlement};
    // This models the earlier interactive answer, not the unattended flow
    // whose cleanup is about to be exercised.
    let facts = cerebellum_core::identity::AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", conversation),
        Some(reserved("prefrontal")),
        Some(&json!({"agentProjectId":"test-project","sessionKind":"primary"})),
        None,
        &management(),
    );
    let sites = &planes.management.websites;
    let question = sites
        .browser_grant_question_for_test(&facts, vec!["https://granted.example".into()], vec![])
        .await;
    let choice = BrowserGrantChoice::SiteThirtyMinutes;
    let answer = Ending::Granted {
        choice_id: choice.option_id().into(),
    };
    assert_eq!(
        sites
            .settle_browser_grant_outcome(&question.ask_id, Some(&answer))
            .await,
        BrowserGrantSettlement::Granted(choice)
    );
    assert!(
        sites
            .holds_conversation_browser_grant_for_test(conversation)
            .await
    );
}

#[tokio::test]
async fn definitive_head_end_purges_images_for_a_key_the_watch_had_forgotten() {
    let mut planes = runner_planes();
    use_conversation_questions(&mut planes);
    let planes = launch_runner(planes).await;
    bind_mixed_head(&planes).await;
    // The runner's chat holds a browser, a live browser grant and an open grant
    // question; none may outlive the scope's end just because its own watcher
    // stopped early.
    allow_site(&planes, CHAT).await;
    let question = planes
        .management
        .websites
        .browser_grant_question_for_test(
            &planes.routes.accepted_bind_for_test(HEAD, 3).unwrap(),
            vec!["https://example.com".into()],
            vec![],
        )
        .await;
    let (writer, mut output) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(goodbye(HEAD), &writer, &planes)
        .await
        .unwrap();
    let first = next_describe(&mut output).await;
    answer_describe(
        &planes,
        &writer,
        &first,
        FrameType::Response,
        describe_answer("live", Some(4), true, true),
    )
    .await;
    let key = cerebellum::scope_watch::ScopeKey::from_stamp(&chat_stamp());
    tokio::time::timeout(HANG_GUARD, async {
        while planes.scopes.is_watching(&key) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the relay is open and there are no images to keep the first watch alive");
    assert!(
        planes.sessions.has_open_session(CHAT),
        "a live answer must leave the runner's browser open"
    );
    assert!(
        planes
            .management
            .websites
            .browser_grant_question_open(&question.ask_id)
            .await
    );
    assert!(
        planes
            .management
            .websites
            .holds_conversation_browser_grant_for_test(CHAT)
            .await,
        "a live answer must leave the runner's grant in place"
    );

    // Supply a capture to the store under the still-bound run's conversation
    // after the first watcher has dropped its closed-key set.
    let handle = capture(&planes, RUN, RUN_SCOPE);
    cerebellum::handle_frame_for_test(goodbye(RELAY), &writer, &planes)
        .await
        .unwrap();
    let second = next_describe(&mut output).await;
    assert_eq!(planes.image_handle_store().held(), 1);
    answer_describe(
        &planes,
        &writer,
        &second,
        FrameType::Response,
        describe_answer("ended", Some(4), true, true),
    )
    .await;
    tokio::time::timeout(HANG_GUARD, async {
        while planes.sessions.has_open_session(RELAY_CHAT) || planes.sessions.has_open_session(CHAT)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the definitive watcher closed the relay's and the earlier runner's browsers");
    assert!(
        !planes
            .management
            .websites
            .holds_conversation_browser_grant_for_test(CHAT)
            .await,
        "the earlier runner's browser grant survived its scope's end"
    );
    assert!(
        !planes
            .management
            .websites
            .browser_grant_question_open(&question.ask_id)
            .await,
        "the earlier runner's grant question survived its scope's end"
    );
    assert!(
        !planes
            .management
            .websites
            .settle_browser_grant(&question.ask_id, Some(&json!({"decision": "allow_30m"})))
            .await,
        "a late answer to the ended runner's question still granted"
    );
    assert!(planes.routes.accepted_bind_for_test(RUN, 3).is_some());
    assert!(
        planes
            .image_handle_store()
            .resolve_for_test(&handle, &[RUN_SCOPE], cerebellum::wall_clock_ms_for_test())
            .is_none(),
        "the ended epoch left a historical runner-key image resolvable"
    );
}

#[tokio::test]
async fn admitted_flow_label_cannot_purge_a_runner_chats_handles() {
    let planes = runner_browser().await;
    let handle = capture(&planes, HEAD, "s-1");
    for epoch in [1, 2] {
        let stamp = ScopeStamp::new(
            reserved("prefrontal"),
            "fixture-flow-scope",
            epoch,
            ScopeKind::Ephemeral,
        )
        .with_owner_authorized(true)
        .with_attributes(ScopeAttributes::new().with_flow_id(Some("fixture-flow".into())));
        bind(
            &planes,
            FLOW,
            "basal",
            CHAT,
            Some(stamp),
            CallMode::Flow,
            tools(),
        )
        .await;
    }
    assert!(
        planes
            .image_handle_store()
            .resolve_for_test(&handle, &["s-1"], cerebellum::wall_clock_ms_for_test())
            .is_some(),
        "the flow's epoch change purged the live runner's image"
    );
    let flow = planes.routes.accepted_bind_for_test(FLOW, 3).unwrap();
    assert!(flow.admits_session_calls());
    assert_ne!(flow.identity.conversation_key, CHAT);
}

fn management() -> RouteTarget {
    RouteTarget::ManagementSurface {
        module_id: "cerebellum".into(),
    }
}

/// Parent links a flow may not bind under: unverified, ended, or a state and a
/// parent that do not agree.
fn unavailable_parent_links() -> Vec<(Option<ScopeParent>, Option<ParentState>)> {
    let parent = ScopeParent::new(reserved("prefrontal"), "parent-chat", 4);
    vec![
        (Some(parent.clone()), Some(ParentState::Ended)),
        (Some(parent.clone()), Some(ParentState::Pending)),
        (Some(parent), None),
        (None, Some(ParentState::Linked)),
    ]
}

/// The bind is refused with the same reason a call on such a route gets at
/// dispatch, and nothing is bound.
fn assert_parent_not_linked_bind(planes: &Planes, bind: &Frame, state: Option<ParentState>) {
    assert_eq!(
        bind.header.ty,
        FrameType::Error,
        "{state:?}: {}",
        body(bind)
    );
    assert_eq!(body(bind)["code"], "run_parent_not_linked", "{state:?}");
    assert_eq!(
        body(bind)["message"],
        "the run requires a linked parent head scope",
        "{state:?}"
    );
    assert!(planes.routes.accepted_bind_for_test(9, 3).is_none());
}

#[tokio::test]
async fn flow_parent_admission_refuses_bind_before_execution() {
    for (link, state) in unavailable_parent_links() {
        let (planes, launcher) = flow_planes();
        seed_standing_grant_for(&planes, basal_flow_scope::AGENT);
        let stamp = installed_flow_stamp("basal", false)
            .with_parent(link)
            .with_parent_state(state);
        let bind = bind_flow_wire_reply(&planes, Some(stamp), reserved("basal"), tools()).await;
        let launch = flow_browser_launch_reply(&planes).await;
        assert_eq!(
            *launcher.launches.lock().unwrap(),
            0,
            "{state:?}: bind={}, call={}",
            body(&bind),
            body(&launch),
        );
        assert_parent_not_linked_bind(&planes, &bind, state);
        assert_eq!(launch.header.ty, FrameType::Error, "{}", body(&launch));
        assert_eq!(body(&launch)["code"], "route_not_bound");
        assert!(launcher.effects.lock().unwrap().is_empty());
    }
}

/// A standing-grant question the agent's grant answers `yes`, so a served
/// query is told apart from a refused one by its verdict.
fn flow_would_ask_params() -> Value {
    json!({"agent_id":basal_flow_scope::AGENT,"flow_id":basal_flow_scope::FLOW_ID,
        "items":[{"tool":"browser_use","target":"https://page.example:8443","level":2}]})
}

#[tokio::test]
async fn flow_parent_admission_refuses_management_bind_before_any_read() {
    for (link, state) in unavailable_parent_links() {
        let (planes, _) = flow_planes();
        seed_standing_grant_for(&planes, basal_flow_scope::AGENT);
        let stamp = installed_flow_stamp("basal", false)
            .with_parent(link)
            .with_parent_state(state);
        let bind =
            bind_flow_wire_reply(&planes, Some(stamp), reserved("basal"), management()).await;
        assert_parent_not_linked_bind(&planes, &bind, state);
        let query = flow_permission_query(&planes, 2, flow_would_ask_params()).await;
        assert_eq!(query["code"], "route_not_bound", "{state:?}: {query}");
    }
}

#[tokio::test]
async fn flow_parent_admission_binds_management_without_or_with_a_linked_parent() {
    for parent_owner in [None, Some("basal"), Some("prefrontal")] {
        let (planes, _) = flow_planes();
        seed_standing_grant_for(&planes, basal_flow_scope::AGENT);
        let mut stamp = installed_flow_stamp("basal", false);
        if let Some(owner) = parent_owner {
            stamp = stamp
                .with_parent(Some(ScopeParent::new(reserved(owner), "parent-chat", 4)))
                .with_parent_state(Some(ParentState::Linked));
        }
        bind_flow_wire_target(&planes, Some(stamp), reserved("basal"), management()).await;
        let query = flow_permission_query(&planes, 2, flow_would_ask_params()).await;
        assert_eq!(
            query["items"][0]["verdict"], "yes",
            "{parent_owner:?}: {query}"
        );
    }
}

async fn flow_browser_launch_reply(planes: &Planes) -> Frame {
    let (writer, mut output) = mpsc::channel(8);
    let reply = exchange(
        planes,
        &writer,
        &mut output,
        request(2, "browser_use", json!({"action":"launch"})),
    )
    .await;
    assert!(output.try_recv().is_err(), "unexpected reverse request");
    reply
}

#[tokio::test]
async fn flow_parent_admission_refuses_new_dispatch_on_an_ended_link() {
    let (planes, launcher) = flow_planes();
    seed_standing_grant_for(&planes, basal_flow_scope::AGENT);
    let stamp = installed_flow_stamp("basal", false)
        .with_parent(Some(ScopeParent::new(
            reserved("prefrontal"),
            "parent-chat",
            4,
        )))
        .with_parent_state(Some(ParentState::Linked));
    bind_flow_wire(&planes, Some(stamp), reserved("basal")).await;
    let mut facts = planes.routes.accepted_bind_for_test(9, 3).unwrap();
    assert!(facts.flow_id.is_some());
    // Keep the accepted identity intact so the dispatch check cannot rely on
    // the bind having filtered out an ended parent.
    facts.scope.as_mut().unwrap().parent_state = Some(ParentState::Ended);
    planes.routes.insert_for_test(9, 3, facts);

    let launch = flow_browser_launch_reply(&planes).await;
    assert_eq!(*launcher.launches.lock().unwrap(), 0, "{}", body(&launch));
    assert_eq!(launch.header.ty, FrameType::Response);
    assert_eq!(body(&launch)["outcome"], "consent_unavailable");
    assert_eq!(body(&launch)["detail"]["reason"], "run_parent_not_linked");
    assert_eq!(
        body(&launch)["remedy"],
        "the run requires a linked parent head scope"
    );
    assert!(launcher.effects.lock().unwrap().is_empty());
}

/// Bind admits a management route while its flow parent is linked. Once the
/// parent ends, a management call on that route is refused at dispatch, with
/// the reason bind would have given, before any grant is read.
#[tokio::test]
async fn flow_parent_admission_refuses_management_dispatch_on_an_ended_link() {
    let (planes, _) = flow_planes();
    seed_standing_grant_for(&planes, basal_flow_scope::AGENT);
    let stamp = installed_flow_stamp("basal", false)
        .with_parent(Some(ScopeParent::new(
            reserved("prefrontal"),
            "parent-chat",
            4,
        )))
        .with_parent_state(Some(ParentState::Linked));
    bind_flow_wire_target(&planes, Some(stamp), reserved("basal"), management()).await;
    let linked = flow_permission_query(&planes, 2, flow_would_ask_params()).await;
    assert_eq!(linked["items"][0]["verdict"], "yes", "{linked}");
    let mut facts = planes.routes.accepted_bind_for_test(9, 3).unwrap();
    // Keep the accepted identity intact so the dispatch check cannot rely on
    // the bind having filtered out an ended parent.
    facts.scope.as_mut().unwrap().parent_state = Some(ParentState::Ended);
    planes.routes.insert_for_test(9, 3, facts);

    let ended = flow_permission_query(&planes, 3, flow_would_ask_params()).await;
    assert_eq!(ended["outcome"], "consent_unavailable", "{ended}");
    assert_eq!(ended["detail"]["reason"], "run_parent_not_linked");
    assert_eq!(
        ended["remedy"],
        "the run requires a linked parent head scope"
    );
    assert!(ended.get("items").is_none(), "{ended}");
}

/// A management call on route 9, epoch 3, answered by its reply body.
async fn flow_management_call(planes: &Planes, corr: u64, method: &str, params: Value) -> Value {
    let mut frame = request(corr, "unused", json!({}));
    frame.body = serde_json::to_vec(&json!({"method":method,"params":params})).unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(frame, &tx, planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(rx.try_recv().is_err());
    serde_json::from_slice(&reply.body).unwrap()
}

/// The ability-access list is served before the management surface's session
/// admission, so it is the parent check placed above every operation branch,
/// not the one in session admission, that refuses it once the parent ends.
#[tokio::test]
async fn flow_parent_admission_refuses_an_early_management_branch_on_an_ended_link() {
    let (planes, _) = flow_planes();
    let stamp = installed_flow_stamp("basal", false)
        .with_parent(Some(ScopeParent::new(
            reserved("prefrontal"),
            "parent-chat",
            4,
        )))
        .with_parent_state(Some(ParentState::Linked));
    bind_flow_wire_target(&planes, Some(stamp), reserved("basal"), management()).await;
    let params = json!({"agent_id": basal_flow_scope::AGENT});
    let linked = flow_management_call(&planes, 2, "ability_access.list", params.clone()).await;
    assert!(linked["result"]["abilities"].is_array(), "{linked}");
    let mut facts = planes.routes.accepted_bind_for_test(9, 3).unwrap();
    facts.scope.as_mut().unwrap().parent_state = Some(ParentState::Ended);
    planes.routes.insert_for_test(9, 3, facts);

    let ended = flow_management_call(&planes, 3, "ability_access.list", params).await;
    assert_eq!(
        ended,
        json!({"outcome": "consent_unavailable",
            "detail": {"reason": "run_parent_not_linked"},
            "remedy": "the run requires a linked parent head scope"}),
    );
}

#[tokio::test]
async fn flow_parent_admission_keeps_own_scope_and_standing_grant() {
    for parent_owner in [None, Some("basal"), Some("prefrontal")] {
        let (planes, launcher) = flow_planes();
        seed_standing_grant_for(&planes, basal_flow_scope::AGENT);
        let mut stamp = installed_flow_stamp("basal", false);
        if let Some(owner) = parent_owner {
            stamp = stamp
                .with_parent(Some(ScopeParent::new(reserved(owner), "parent-chat", 4)))
                .with_parent_state(Some(ParentState::Linked));
        }
        bind_flow_wire(&planes, Some(stamp.clone()), reserved("basal")).await;
        let launch = flow_browser_launch_reply(&planes).await;
        assert_eq!(body(&launch)["outcome"], "launched", "{}", body(&launch));
        let accepted = launcher.accepted_launches.lock().unwrap()[0].clone();
        assert_eq!(accepted.scope.as_ref(), Some(&stamp));
        assert_eq!(accepted.identity.agent_project_id, basal_flow_scope::AGENT);
        assert_eq!(
            accepted.identity.conversation_key,
            format!(
                "flow:1:5:basal:32:{}:6:flow-x:agent:10:{}",
                stamp.scope_ref,
                basal_flow_scope::AGENT
            ),
        );
        let result = flow_wire_call(
            &planes,
            3,
            json!({"action":"navigate","url":"https://page.example:8443/page","intent":"read the page","severity":{"tier":2,"credential":false,"financial":false}}),
        )
        .await;
        assert_eq!(result["outcome"], "ok", "{parent_owner:?}: {result}");
        assert!(launcher.effects.lock().unwrap().contains(&"navigate"));
    }
}

#[tokio::test]
async fn flow_epoch_cleanup_closes_only_the_advanced_owners_browser() {
    let (planes, launcher) = flow_planes();
    seed_standing_grant_for(&planes, basal_flow_scope::AGENT);
    let mut keys = Vec::new();
    for (channel, owner) in [(FLOW, "basal"), (FLOW + 1, "prefrontal")] {
        bind(
            &planes,
            channel,
            "basal",
            "same-opener-label",
            Some(installed_flow_stamp(owner, false)),
            CallMode::Flow,
            tools(),
        )
        .await;
        launch_on(&planes, channel).await;
        let facts = planes.routes.accepted_bind_for_test(channel, 3).unwrap();
        keys.push(facts.identity.conversation_key);
    }
    assert_ne!(keys[0], keys[1]);
    assert_eq!(*launcher.launches.lock().unwrap(), 2);
    assert!(keys.iter().all(|key| planes.sessions.has_open_session(key)));

    let mut next = installed_flow_stamp("basal", false);
    next.scope_epoch += 1;
    bind(
        &planes,
        FLOW + 2,
        "basal",
        "same-opener-label",
        Some(next),
        CallMode::Flow,
        tools(),
    )
    .await;
    tokio::time::timeout(HANG_GUARD, async {
        while planes.sessions.has_open_session(&keys[0]) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the previous Basal epoch's browser was not closed");
    assert!(planes.sessions.has_open_session(&keys[1]));
}

/// The daemon can change a live flow scope's agent or delegation without
/// advancing its epoch, and the flow's browser outlives the routes it drains.
/// A route bound after the change must get its own browser under the new
/// agent's profile, never the one launched for the previous agent.
#[tokio::test]
async fn flow_agent_change_in_one_epoch_never_reaches_the_previous_agents_browser() {
    const OTHER_AGENT: &str = "ag_other";
    let (planes, launcher) = flow_planes();
    seed_standing_grant_for(&planes, basal_flow_scope::AGENT);
    seed_standing_grant_for(&planes, OTHER_AGENT);
    let first = installed_flow_stamp("basal", false);
    let mut other_agent = first.clone();
    other_agent.attributes.agent_id = Some(OTHER_AGENT.into());
    let mut undelegated = first.clone();
    undelegated.attributes.delegates = false;
    let mut keys = Vec::new();
    for (channel, stamp) in [
        (FLOW, first),
        (FLOW + 1, other_agent),
        (FLOW + 2, undelegated),
    ] {
        bind(
            &planes,
            channel,
            "basal",
            "same-opener-label",
            Some(stamp),
            CallMode::Flow,
            tools(),
        )
        .await;
        let facts = planes.routes.accepted_bind_for_test(channel, 3).unwrap();
        keys.push(facts.identity.conversation_key);
    }
    launch_on(&planes, FLOW).await;
    // Before the agent was part of the key, this launch answered
    // `browser_session_exists` with the first agent's browser.
    launch_on(&planes, FLOW + 1).await;
    let launches = launcher.accepted_launches.lock().unwrap().clone();
    assert_eq!(launches.len(), 2);
    for (launch, agent) in launches.iter().zip([basal_flow_scope::AGENT, OTHER_AGENT]) {
        assert_eq!(
            launch.identity.logical_profile_key(),
            Some((agent.into(), "default".into()))
        );
    }
    assert_ne!(keys[0], keys[1]);
    // A flow that stops delegating acts for no agent and reaches neither
    // agent's browser.
    assert!(keys[2] != keys[0] && keys[2] != keys[1]);
    assert!(planes.sessions.has_open_session(&keys[0]));
    assert!(planes.sessions.has_open_session(&keys[1]));
    assert!(!planes.sessions.has_open_session(&keys[2]));
}

async fn flow_navigate_on(planes: &Planes, channel: u16, corr: u64) -> Value {
    let (writer, mut output) = mpsc::channel(8);
    let reply = exchange(
        planes,
        &writer,
        &mut output,
        request_on(
            channel,
            corr,
            "browser_use",
            json!({"action":"navigate","url":"https://page.example:8443/page","intent":"read the page","severity":{"tier":2,"credential":false,"financial":false}}),
        ),
    )
    .await;
    body(&reply)
}

/// Whether `conversation_key` still holds a browser grant, and still remembers
/// a refusal of `app`.
async fn conversation_answers_held(
    planes: &Planes,
    conversation_key: &str,
    app: &str,
) -> (bool, bool) {
    (
        planes
            .management
            .websites
            .holds_conversation_browser_grant_for_test(conversation_key)
            .await,
        planes
            .management
            .apps
            .computer_grants()
            .remembers_conversation_app_deny_for_test(conversation_key, app),
    )
}

/// After the daemon points a live flow at another agent within one epoch, the
/// first route bound under the new stamp closes the browser launched for the
/// previous agent, which no route of the flow acts for any more, and ends the
/// browser grants and "this conversation" answers its conversation held. The
/// new agent launches its own browser under its own profile. Another bind
/// acting for the same agent ends nothing.
#[tokio::test]
async fn flow_agent_change_in_one_epoch_closes_the_previous_agents_browser() {
    const OTHER_AGENT: &str = "ag_other";
    let (mut planes, launcher) = flow_planes();
    use_conversation_questions(&mut planes);
    seed_standing_grant_for(&planes, basal_flow_scope::AGENT);
    seed_standing_grant_for(&planes, OTHER_AGENT);
    let first = installed_flow_stamp("basal", false);
    let mut repointed = first.clone();
    repointed.attributes.agent_id = Some(OTHER_AGENT.into());
    let first_again = first.clone();
    for (channel, stamp) in [(FLOW, first.clone()), (FLOW + 1, first)] {
        bind(
            &planes,
            channel,
            "basal",
            "same-opener-label",
            Some(stamp),
            CallMode::Flow,
            tools(),
        )
        .await;
        if channel == FLOW {
            launch_on(&planes, FLOW).await;
        }
    }
    let previous = planes
        .routes
        .accepted_bind_for_test(FLOW, 3)
        .unwrap()
        .identity
        .conversation_key;
    // A browser marked for teardown admits no call, so a served call shows
    // that the second bind for the same agent left it alone.
    let served = flow_navigate_on(&planes, FLOW, 4).await;
    assert_eq!(served["outcome"], "ok", "{served}");
    // What the person allowed or refused in the previous agent's flow
    // conversation: a browser grant for a site, and a "deny for this
    // conversation" answer for an app.
    const DENIED_APP: &str = "com.example.denied";
    allow_site(&planes, &previous).await;
    planes
        .management
        .apps
        .computer_grants()
        .remember_conversation_app_deny_for_test(&previous, DENIED_APP);
    bind(
        &planes,
        FLOW + 3,
        "basal",
        "same-opener-label",
        Some(first_again),
        CallMode::Flow,
        tools(),
    )
    .await;
    assert_eq!(
        conversation_answers_held(&planes, &previous, DENIED_APP).await,
        (true, true),
        "another bind for the same agent ended its conversation"
    );

    bind(
        &planes,
        FLOW + 2,
        "basal",
        "same-opener-label",
        Some(repointed),
        CallMode::Flow,
        tools(),
    )
    .await;
    tokio::time::timeout(HANG_GUARD, async {
        while planes.sessions.has_open_session(&previous) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the previous agent's flow browser was not closed");
    // The bind ends these before it is answered. Both are read before either
    // is asserted, so a failure names every one that survived.
    assert_eq!(
        conversation_answers_held(&planes, &previous, DENIED_APP).await,
        (false, false),
        "(browser grant, conversation app deny) survived the re-point"
    );

    launch_on(&planes, FLOW + 2).await;
    let current = planes
        .routes
        .accepted_bind_for_test(FLOW + 2, 3)
        .unwrap()
        .identity
        .conversation_key;
    assert_ne!(current, previous);
    assert!(planes.sessions.has_open_session(&current));
    let launches = launcher.accepted_launches.lock().unwrap().clone();
    assert_eq!(launches.len(), 2);
    assert_eq!(
        launches[1].identity.logical_profile_key(),
        Some((OTHER_AGENT.into(), "default".into()))
    );
}

#[tokio::test]
async fn refused_flow_switch_with_pending_parent_preserves_previous_conversation() {
    assert_refused_flow_switch_preserves_previous_conversation(
        |stamp| {
            stamp
                .with_parent(Some(ScopeParent::new(
                    reserved("prefrontal"),
                    "parent-chat",
                    4,
                )))
                .with_parent_state(Some(ParentState::Pending))
        },
        None,
        "run_parent_not_linked",
    )
    .await;
}

#[tokio::test]
async fn refused_flow_switch_with_malformed_admission_facts_preserves_previous_conversation() {
    assert_refused_flow_switch_preserves_previous_conversation(
        |stamp| stamp,
        Some(json!({"effectiveCapabilityScope": false})),
        "admission_fact_malformed",
    )
    .await;
}

async fn assert_refused_flow_switch_preserves_previous_conversation(
    rejected_stamp: impl FnOnce(ScopeStamp) -> ScopeStamp,
    admission_facts: Option<Value>,
    code: &str,
) {
    use cerebellum::cingulate_client::{
        card::CardKind,
        desk::{FileRegistryStore, RaisedCard, RegistryStore},
        live_call::SessionKey,
        ScriptedCingulate,
    };

    const CARD: &str = "el_previous_flow";
    const DENIED_APP: &str = "com.example.denied";
    let scratch = cortexkit_test_support::ScratchDir::new("refused-flow-switch");
    let (mut planes, launcher) = flow_planes();
    use_conversation_questions(&mut planes);
    let first = installed_flow_stamp("basal", false);
    let mut second = first.clone();
    second.attributes.agent_id = Some("ag_other".into());
    let store = Arc::new(FileRegistryStore::new(scratch.path().join("raised.json")));
    store
        .save(&[RaisedCard {
            elicitation_id: CARD.into(),
            session: SessionKey {
                owner: serde_json::to_string(&first.owner).unwrap(),
                scope_ref: first.scope_ref.clone(),
                scope_epoch: first.scope_epoch,
            },
            kind: CardKind::AppControl,
            subject: DENIED_APP.into(),
            grant_ids: vec!["allow".into()],
            decline_id: "deny".into(),
            next_steps: Default::default(),
            applied: false,
            lifecycle: Default::default(),
        }])
        .unwrap();
    let planes = planes.with_cingulate(Arc::new(ScriptedCingulate::new()), store);
    seed_standing_grant_for(&planes, basal_flow_scope::AGENT);
    bind(
        &planes,
        FLOW,
        "basal",
        "same-opener-label",
        Some(first),
        CallMode::Flow,
        tools(),
    )
    .await;
    launch_on(&planes, FLOW).await;
    let previous = planes
        .routes
        .accepted_bind_for_test(FLOW, 3)
        .unwrap()
        .identity
        .conversation_key;
    allow_site(&planes, &previous).await;
    let computer_grants = planes.management.apps.computer_grants();
    computer_grants.remember_conversation_app_deny_for_test(&previous, DENIED_APP);
    assert!(planes.consent.raised(CARD).is_some());

    let refused = bind_reply(
        &planes,
        ModuleControlRequest::RouteBind {
            role_versions: None,
            call_mode: Some(CallMode::Flow),
            route_channel: FLOW + 1,
            epoch: 3,
            target: tools(),
            identity: BindIdentity::new("test", "same-opener-label"),
            principal: Some(reserved("basal")),
            consumer_capabilities: None,
            admission_facts,
            scope: Some(rejected_stamp(second.clone())),
        },
    )
    .await;
    assert_eq!(refused.header.ty, FrameType::Error, "{}", body(&refused));
    assert_eq!(body(&refused)["code"], code);
    assert!(planes.routes.accepted_bind_for_test(FLOW + 1, 3).is_none());
    let served = flow_navigate_on(&planes, FLOW, 4).await;
    assert_eq!(
        (
            conversation_answers_held(&planes, &previous, DENIED_APP).await,
            planes.consent.raised(CARD).is_some(),
            served["outcome"].as_str(),
        ),
        ((true, true), true, Some("ok")),
        "refused bind ended the previous agent's conversation: {served}"
    );
    assert_eq!(
        *launcher.launches.lock().unwrap(),
        1,
        "refused bind forced the previous browser to relaunch"
    );

    bind(
        &planes,
        FLOW + 1,
        "basal",
        "same-opener-label",
        Some(second.clone()),
        CallMode::Flow,
        tools(),
    )
    .await;
    assert_eq!(
        conversation_answers_held(&planes, &previous, DENIED_APP).await,
        (false, false)
    );
    assert!(planes.consent.raised(CARD).is_none());
    tokio::time::timeout(HANG_GUARD, async {
        while planes.sessions.has_open_session(&previous) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the accepted switch did not close the previous agent's browser");

    // A repeat bind for the new agent must not revoke the previous conversation
    // again. Install a fresh answer to detect a duplicate teardown even after
    // the browser has already been reaped.
    computer_grants.remember_conversation_app_deny_for_test(&previous, DENIED_APP);
    bind(
        &planes,
        FLOW + 2,
        "basal",
        "same-opener-label",
        Some(second),
        CallMode::Flow,
        tools(),
    )
    .await;
    assert!(computer_grants.remembers_conversation_app_deny_for_test(&previous, DENIED_APP));
    let effects = launcher.effects.lock().unwrap();
    assert_eq!(
        effects.iter().filter(|&&effect| effect == "reap").count(),
        1
    );
}

/// Daemons before 0.61.4 answer `live` for a scope whose deadline has passed
/// until their periodic sweep ends it. The stamp's own `expires_at_ms` decides.
#[tokio::test]
async fn a_live_answer_whose_stamp_has_expired_refuses_a_held_handle() {
    let planes = runner_browser().await;
    bind_image_broker(&planes).await;
    let handle = capture(&planes, HEAD, "s-1");
    let (writer, mut output) = mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    let past = cerebellum::wall_clock_ms_for_test() - 1;
    for (expires_at_ms, binary) in [(None, true), (Some(past), false)] {
        cerebellum::handle_frame_for_test(resolve_image(&chat_stamp(), &handle), &writer, &planes)
            .await
            .unwrap();
        let query = describe_scope(&mut output, "s-1").await;
        let mut stamp = chat_stamp();
        stamp.expires_at_ms = expires_at_ms;
        answer_describe(
            &planes,
            &writer,
            &query,
            FrameType::Response,
            live_as(&stamp),
        )
        .await;
        let reply = consent_frame(&mut output).await;
        assert_eq!(reply.header.flags.is_binary(), binary, "{expires_at_ms:?}");
    }
    assert_eq!(planes.image_handle_store().held(), 1);
}

/// A `live` answer must carry the daemon's stamp for exactly the captured
/// scope: no stamp, or one naming another owner spelling, ref or epoch,
/// confirms nothing.
#[tokio::test]
async fn a_live_answer_without_the_exact_stamp_refuses_a_held_handle() {
    let planes = runner_browser().await;
    bind_image_broker(&planes).await;
    let handle = capture(&planes, HEAD, "s-1");
    let (writer, mut output) = mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    let mut legacy_owner = chat_stamp();
    legacy_owner.owner = reserved("prefrontal-core");
    let mut other_ref = chat_stamp();
    other_ref.scope_ref = "s-2".into();
    let mut other_epoch = live_as(&chat_stamp());
    other_epoch["scope"]["scope_epoch"] = json!(5);
    for answer in [
        describe_answer("live", Some(4), true, true),
        live_as(&legacy_owner),
        live_as(&other_ref),
        other_epoch,
    ] {
        cerebellum::handle_frame_for_test(resolve_image(&chat_stamp(), &handle), &writer, &planes)
            .await
            .unwrap();
        let query = describe_scope(&mut output, "s-1").await;
        answer_describe(
            &planes,
            &writer,
            &query,
            FrameType::Response,
            answer.clone(),
        )
        .await;
        let reply = consent_frame(&mut output).await;
        assert!(!reply.header.flags.is_binary(), "{answer}");
        assert_eq!(body(&reply)["outcome"], "image_unavailable", "{answer}");
    }
    assert_eq!(planes.image_handle_store().held(), 1);
}

/// A run bound again at a higher epoch ends the earlier run session here at
/// once: a resolve of the earlier run's screenshot whose describe already read
/// `live` must not return the bytes once the new run's bind is recorded.
#[tokio::test]
async fn a_run_bind_at_a_higher_epoch_refuses_an_in_flight_resolve_of_the_old_run() {
    const NEXT_RUN: u16 = 18;
    let planes = runner_browser().await;
    bind_run(&planes).await;
    bind_image_broker(&planes).await;
    let handle = capture(&planes, RUN, RUN_SCOPE);
    let (writer, mut output) = mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    cerebellum::handle_frame_for_test(resolve_image(&run_stamp(1), &handle), &writer, &planes)
        .await
        .unwrap();
    let run = describe_scope(&mut output, RUN_SCOPE).await;
    answer_describe(
        &planes,
        &writer,
        &run,
        FrameType::Response,
        live_as(&run_stamp(1)),
    )
    .await;
    let head = describe_scope(&mut output, "s-1").await;
    bind_run_at(&planes, NEXT_RUN, 2).await;
    answer_describe(
        &planes,
        &writer,
        &head,
        FrameType::Response,
        live_as(&chat_stamp()),
    )
    .await;
    let reply = consent_frame(&mut output).await;
    assert!(
        !reply.header.flags.is_binary(),
        "the replaced run's screenshot resolved after the new run bound"
    );
    assert_eq!(body(&reply)["outcome"], "image_unavailable");
    assert_eq!(planes.image_handle_store().held(), 1);
}
