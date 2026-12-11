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
    let reply = exchange(planes, &writer, &mut output, request).await;
    assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
    assert!(planes.routes.accepted_bind_for_test(channel, 3).is_some());
}

fn tools() -> RouteTarget {
    RouteTarget::ToolProvider {
        module_id: "cerebellum".into(),
    }
}

async fn runner_browser() -> Planes {
    let mut planes = permission_support::planes(
        Arc::new(HealthState::new()),
        Some(config()),
        cerebellum::JournalPersistence::Isolated,
    );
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

async fn bind_run(planes: &Planes) {
    let owner = reserved("prefrontal");
    let run = ScopeStamp::new(owner.clone(), RUN_SCOPE, 1, ScopeKind::Ephemeral)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some("test-project".into()))
                .with_run_id(Some(RUN_SCOPE.into())),
        )
        .with_parent(Some(ScopeParent::new(owner, "s-1", 4)))
        .with_parent_state(Some(ParentState::Linked));
    bind(
        planes,
        RUN,
        "basal",
        "raw-run-session",
        Some(run),
        CallMode::Codemode,
        tools(),
    )
    .await;
    assert_eq!(
        planes
            .routes
            .accepted_bind_for_test(RUN, 3)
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

fn resolve_image(scope_ref: &str, handle: &str) -> Frame {
    Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        BROKER,
        3,
        5,
        serde_json::to_vec(
            &json!({"method":"image.resolve", "params":{"scope_ref":scope_ref,"handle":handle}}),
        )
        .unwrap(),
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
    use cerebellum::journal::call_records::{Begin, DispatchEvidence, ScopeIdentity, Settlement};

    let planes = runner_browser().await;
    bind_image_broker(&planes).await;
    let handle = capture(&planes, HEAD, "s-1");
    // Keep an actual keyed-reply entry so the caller can replay the handle
    // after the daemon ends the scope, but before any local close/purge.
    let facts = planes.routes.accepted_bind_for_test(HEAD, 3).unwrap();
    let now = cerebellum::wall_clock_ms_for_test();
    let key = "screenshot-replay";
    let Begin::Execute(ticket) = planes.calls.begin_scoped(
        "reserved:thalamus-harness",
        key,
        CHAT,
        Some(ScopeIdentity::from_stamp(facts.scope.as_ref().unwrap())),
        now,
    ) else {
        panic!("a new call key must execute");
    };
    let reply = Frame::build(
        FrameType::Response,
        cerebellum::control_flags(),
        HEAD,
        3,
        7,
        serde_json::to_vec(&json!({"outcome":"ok", "image_handle":handle})).unwrap(),
    )
    .unwrap();
    planes.calls.settle(
        ticket,
        Settlement::from_reply(
            &reply,
            DispatchEvidence {
                committed: true,
                ..Default::default()
            },
        ),
        now,
    );
    let (writer, mut output) = mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    let replayed = exchange(
        &planes,
        &writer,
        &mut output,
        keyed_on(HEAD, 8, "browser_use", json!({"action":"screenshot"}), key),
    )
    .await;
    assert_eq!(body(&replayed)["image_handle"], handle);

    cerebellum::handle_frame_for_test(resolve_image("s-1", &handle), &writer, &planes)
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
        cerebellum::handle_frame_for_test(resolve_image(RUN_SCOPE, &handle), &writer, &planes)
            .await
            .unwrap();
        let run = describe_scope(&mut output, RUN_SCOPE).await;
        answer_describe(
            &planes,
            &writer,
            &run,
            FrameType::Response,
            describe_answer("live", Some(1), true, true),
        )
        .await;
        let head = describe_scope(&mut output, "s-1").await;
        answer_describe(
            &planes,
            &writer,
            &head,
            FrameType::Response,
            describe_answer(status, Some(4), true, true),
        )
        .await;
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
        resolve_image(RUN_SCOPE, &handle),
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
    cerebellum::handle_frame_for_test(resolve_image("s-1", &handle), &writer, &planes)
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
    cerebellum::handle_frame_for_test(resolve_image("s-1", &handle), &writer, &planes)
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
    cerebellum::handle_frame_for_test(resolve_image("s-1", &handle), &writer, &planes)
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
        describe_answer("live", Some(4), true, true),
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
    cerebellum::handle_frame_for_test(resolve_image(RUN_SCOPE, &handle), &writer, &planes)
        .await
        .unwrap();
    for (scope, epoch) in [(RUN_SCOPE, 1), ("s-1", 4)] {
        let query = describe_scope(&mut output, scope).await;
        answer_describe(
            &planes,
            &writer,
            &query,
            FrameType::Response,
            describe_answer("live", Some(epoch), true, true),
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
        resolve_image(RUN_SCOPE, &handle),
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

#[tokio::test]
async fn definitive_head_end_purges_images_for_a_key_the_watch_had_forgotten() {
    let planes = runner_browser().await;
    bind_mixed_head(&planes).await;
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
        while planes.sessions.has_open_session(RELAY_CHAT) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the definitive watcher completed its relay teardown");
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
