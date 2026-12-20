use super::*;
use crate::agent_grants::{AgentGrant, AgentGrants, BrowserTarget, GrantHolder, GrantSubject};

const ROOT: &str = "https://example.com";
const CHILD: &str = "https://ungranted.example";
const LEASE: u64 = 1_800_000;

fn fixture() -> (
    Fixture,
    Arc<AgentGrants>,
    Arc<crate::agent_grants::TestWebsiteClock>,
) {
    let clock = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into())).with_lease_clock(clock.clone()),
    );
    let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
    (fixture, store, clock)
}

fn seed(store: &AgentGrants, origin: &str, lease: Option<u64>) -> AgentGrant {
    let now = store.now_ms();
    let mut row = AgentGrant {
        id: String::new(),
        holder: GrantHolder::Head {
            agent_id: "test-project".into(),
        },
        subject: GrantSubject::Origin(origin.into()),
        browser_target: Some(BrowserTarget::UserBrowser),
        machine_uuid: "test-machine".into(),
        granted_at_ms: now,
        expires_at_ms: lease.map(|ms| now + ms),
        card_ref: Some("fixture-card".into()),
        max_level: 3,
        hazards: vec![],
        team_id: None,
        designated_requirement: None,
    };
    row.id = store.seed_grant(row.clone(), now).unwrap();
    row
}

fn requests(fixture: &Fixture) -> (usize, usize) {
    (
        fixture.state.lock().unwrap().commands.len(),
        fixture.site.cards.lock().unwrap().len(),
    )
}

async fn run(fixture: &Fixture, args: Value, key: &str) -> Value {
    fixture.finish(start_run(fixture, args, Some(key))).await
}

#[tokio::test]
async fn keyed_page_retry_requires_the_original_embedded_site_lease() {
    let (fixture, store, clock) = fixture();
    fixture.state.lock().unwrap().child_url_override = Some(format!("{CHILD}/secret"));
    let root = seed(&store, ROOT, Some(LEASE));
    let child = seed(&store, CHILD, Some(100));
    let tab = fixture.claim(1).await;
    bind_run(&fixture, false).await;
    let args = snapshot_args(&tab);
    let original = run(&fixture, args.clone(), "multisite").await;
    assert!(
        structured(&original)["state_text"]
            .as_str()
            .unwrap()
            .contains("Child message"),
        "{original}"
    );
    let before = requests(&fixture);
    let changed = json!({"browser":"user","action":"status"});
    assert_eq!(
        structured(&run(&fixture, changed.clone(), "multisite").await),
        structured(&original)
    );
    assert_eq!(requests(&fixture), before);

    clock.suspend_ms(100);
    assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), [root]);
    let retry = run(&fixture, changed, "multisite").await;
    assert_eq!(retry["code"], "call_result_not_retained", "{retry}");
    assert!(!retry.to_string().contains("Child message"));
    assert_eq!(requests(&fixture), before);

    let fresh = run(&fixture, args, "fresh").await;
    let text = structured(&fresh)["state_text"].as_str().unwrap();
    assert!(!text.contains("Child message"), "{fresh}");
    assert!(requests(&fixture).0 > before.0);
    assert_eq!(requests(&fixture).1, before.1);
    assert_eq!(
        store.live_rows(None, store.now_ms()).unwrap().len(),
        1,
        "{} ended",
        child.id
    );
}

#[tokio::test]
async fn keyed_page_retry_does_not_follow_an_identical_permanent_reissue() {
    let (fixture, store, _) = fixture();
    fixture.state.lock().unwrap().top_level_only = true;
    let row = seed(&store, ROOT, None);
    let tab = fixture.claim(1).await;
    bind_run(&fixture, false).await;
    let args = snapshot_args(&tab);
    let first = run(&fixture, args.clone(), "permanent").await;
    assert_eq!(structured(&first)["outcome"], "ok", "{first}");
    let before = requests(&fixture);
    assert_eq!(run(&fixture, args.clone(), "permanent").await, first);

    assert_eq!(
        store.seed_grant(row.clone(), store.now_ms()).unwrap(),
        row.id
    );
    let retry = run(&fixture, args.clone(), "permanent").await;
    assert_eq!(retry["code"], "call_result_not_retained", "{retry}");
    assert_eq!(requests(&fixture), before);
    assert_eq!(
        structured(&run(&fixture, args, "fresh").await)["outcome"],
        "ok"
    );
}

async fn request(fixture: &Fixture, channel: u16, body: Value) -> Value {
    let corr = fixture.corr.fetch_add(1, Ordering::Relaxed);
    let frame = Frame::build(
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        channel,
        1,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap();
    let (writer, mut replies) = mpsc::channel(4);
    crate::handle_frame_for_test(frame, &writer, &fixture.planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, replies.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.header.corr, corr);
    serde_json::from_slice(&reply.body).unwrap()
}

#[tokio::test]
async fn direct_screenshot_retry_and_withdraw_omit_the_entire_revoked_reply() {
    let (fixture, store, _) = fixture();
    fixture.state.lock().unwrap().top_level_only = true;
    let row = seed(&store, ROOT, None);
    let tab = fixture.claim(1).await;
    let call = json!({"name":"browser_use","call_key":"picture","arguments":{
        "browser":"user","action":"screenshot","tab":tab}});
    let original = request(&fixture, 1, call.clone()).await;
    assert_eq!(original["outcome"], "ok", "{original}");
    assert!(original.to_string().contains("iVBOR"), "{original}");
    let handle = original["image_handle"]
        .as_str()
        .expect("minted image handle");
    let navigate = json!({"name":"browser_use","call_key":"navigate","arguments":{
        "browser":"user","action":"navigate","tab":tab,"url":"https://example.com/start",
        "intent":"read the fixture page","severity":{"tier":1,"credential":false,"financial":false},"read_page":true}});
    let navigated = request(&fixture, 1, navigate).await;
    assert!(
        navigated["read_page"]["state_text"]
            .as_str()
            .unwrap()
            .contains("button Go"),
        "{navigated}"
    );
    let withdraw = json!({"name":"tool.withdraw","arguments":{"call_key":"navigate"}});
    let before = requests(&fixture);
    assert_eq!(request(&fixture, 1, call.clone()).await, original);
    let live = request(&fixture, 1, withdraw.clone()).await;
    assert_eq!(live["answer"], "completed", "{live}");
    assert_eq!(live["result_retained"], true, "{live}");
    assert_eq!(live["result"], navigated);

    let legacy_facts = fixture.planes.routes.get(1, 1).unwrap();
    let mut rendered_facts = legacy_facts.clone();
    rendered_facts.consumer_capabilities =
        vec![cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into()];
    fixture.planes.routes.insert(1, 1, rendered_facts);
    let rendered = request(&fixture, 1, call.clone()).await;
    assert_eq!(structured(&rendered)["image_handle"], handle);

    assert!(store.revoke(&row.id, store.now_ms()).unwrap());
    assert_eq!(
        request(&fixture, 1, withdraw).await,
        json!({"answer":"completed","outcome":"ok","result_retained":false})
    );
    let rendered_retry = request(&fixture, 1, call.clone()).await;
    fixture.planes.routes.insert(1, 1, legacy_facts);
    for retry in [rendered_retry, request(&fixture, 1, call).await] {
        assert_eq!(retry["code"], "call_result_not_retained", "{retry}");
        assert!(!retry.to_string().contains("iVBOR"));
        assert!(!retry.to_string().contains(handle));
    }
    assert_eq!(requests(&fixture), before);

    for action in ["status", "close"] {
        let call = json!({"name":"browser_use","call_key":action,"arguments":{"browser":"user","action":action}});
        let metadata = request(&fixture, 1, call.clone()).await;
        assert!(metadata.get("outcome").is_some(), "{metadata}");
        let before = requests(&fixture);
        assert_eq!(request(&fixture, 1, call).await, metadata);
        assert_eq!(requests(&fixture), before);
    }
}

#[tokio::test]
async fn live_website_row_cannot_release_a_page_while_revocations_are_unchecked() {
    let (fixture, store, _) = fixture();
    fixture.state.lock().unwrap().top_level_only = true;
    seed(&store, ROOT, None);
    let tab = fixture.claim(1).await;
    bind_run(&fixture, false).await;
    let args = snapshot_args(&tab);
    let original = run(&fixture, args.clone(), "ready").await;
    assert_eq!(structured(&original)["outcome"], "ok");
    store.revoke_drain.begin();
    let before = requests(&fixture);
    let retry = run(&fixture, args, "ready").await;
    assert_eq!(retry["code"], "call_result_not_retained", "{retry}");
    assert_eq!(requests(&fixture), before);
}

#[tokio::test]
async fn late_page_pull_falls_back_to_the_durable_result_after_expiry() {
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    let clock = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into())).with_lease_clock(clock.clone()),
    );
    let fixture = Fixture::with_agent_grants(Some(Arc::new(script.clone())), Some(store.clone()));
    fixture.state.lock().unwrap().top_level_only = true;
    let tab = fixture.claim(1).await;
    bind_run(&fixture, true).await;
    let key = "late-navigation";
    let id = "el_site_replay";
    let args = json!({"browser":"user","action":"navigate","tab":tab,"url":"https://example.com/start",
        "intent":"read the fixture page","severity":{"tier":1,"credential":false,"financial":false},"read_page":true});
    script
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":id})),
        )
        .then(
            wire::CONSENT_DETACH,
            Reply::Result(json!({"elicitation_id":id,"state":"pending","detached":true})),
        );
    let held = run(&fixture, args.clone(), key).await;
    assert_eq!(held["held"]["detail"]["ask_id"], id, "{held}");
    script
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[],"cursor":0})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":0})));
    let repeated = run(&fixture, args, key).await;
    assert_eq!(repeated["held"]["detail"]["ask_id"], id, "{repeated}");
    let answer = super::super::website_reader::answer_accepted(
        &store,
        id,
        "allow_30m",
        Some(store.now_ms()),
    );
    script
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[answer],"cursor":1})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":1})));
    let status = run(
        &fixture,
        json!({"browser":"user","action":"status"}),
        "status",
    )
    .await;
    assert_eq!(structured(&status)["outcome"], "ok", "{status}");

    let pull = || {
        request(
            &fixture,
            RUN,
            json!({"name":"late_results","arguments":{"since":null}}),
        )
    };
    let live = tokio::time::timeout(HANG_GUARD, async {
        loop {
            let reply = pull().await;
            if reply["entries"][0]["call_key"] == key {
                return reply;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let entry = &live["entries"][0];
    assert_eq!(entry["kind"], "result", "{live}");
    assert!(
        structured(&entry["result"])["read_page"]["state_text"]
            .as_str()
            .unwrap()
            .contains("button Go"),
        "{live}"
    );
    assert_eq!(pull().await, live);
    let before = requests(&fixture);
    assert_eq!(
        fixture
            .state
            .lock()
            .unwrap()
            .commands
            .iter()
            .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
            .filter(|command| command["method"] == "Page.navigate")
            .count(),
        1
    );
    clock.suspend_ms(LEASE);
    let expired = pull().await;
    assert_eq!(expired["cursor"], live["cursor"]);
    assert_eq!(expired["entries"][0]["event_id"], entry["event_id"]);
    assert_eq!(expired["entries"][0]["kind"], "result");
    assert_eq!(
        structured(&expired["entries"][0]["result"])["outcome"],
        "outcome_unknown",
        "{expired}"
    );
    assert!(!expired.to_string().contains("button Go"));
    let ack = request(
        &fixture,
        RUN,
        json!({"name":"late_results.ack","arguments":{"through":expired["cursor"]}}),
    )
    .await;
    assert_eq!(ack, json!({}));
    assert_eq!(pull().await["entries"], json!([]));
    assert_eq!(requests(&fixture), before);
    assert_eq!(
        script
            .methods()
            .iter()
            .filter(|method| *method == wire::CONSENT_REQUEST)
            .count(),
        1
    );
}
