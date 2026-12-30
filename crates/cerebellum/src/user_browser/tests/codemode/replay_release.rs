use super::*;

const CHILD: &str = "https://ungranted.example";

fn fixture() -> (
    Fixture,
    Arc<AgentGrants>,
    Arc<crate::agent_grants::TestWebsiteClock>,
) {
    let clock = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into())).with_fixture_clock(clock.clone()),
    );
    let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
    (fixture, store, clock)
}

fn permanent_site(store: &AgentGrants, origin: &str) -> AgentGrant {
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
        expires_at_ms: None,
        card_ref: Some("fixture-card".into()),
        max_level: 3,
        hazards: vec![],
        team_id: None,
        designated_requirement: None,
    };
    row.id = store.upsert(row.clone(), now).unwrap();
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
    let child = accept_site(&store, CHILD).await;
    clock.advance_ms(LEASE - 100);
    let child = child.settle(100);
    let root = accept_site(&store, ROOT).await.settle(LEASE);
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
    let row = permanent_site(&store, ROOT);
    let tab = fixture.claim(1).await;
    bind_run(&fixture, false).await;
    let args = snapshot_args(&tab);
    let first = run(&fixture, args.clone(), "permanent").await;
    assert_eq!(structured(&first)["outcome"], "ok", "{first}");
    let before = requests(&fixture);
    assert_eq!(run(&fixture, args.clone(), "permanent").await, first);

    assert_eq!(store.upsert(row.clone(), store.now_ms()).unwrap(), row.id);
    let retry = run(&fixture, args.clone(), "permanent").await;
    assert_eq!(retry["code"], "call_result_not_retained", "{retry}");
    assert_eq!(requests(&fixture), before);
    assert_eq!(
        structured(&run(&fixture, args, "fresh").await)["outcome"],
        "ok"
    );
}

async fn request(fixture: &Fixture, channel: u16, body: Value) -> Value {
    let reply = wire_request(fixture, channel, body, None).await;
    serde_json::from_slice(&reply.body).unwrap()
}

async fn wire_request(
    fixture: &Fixture,
    channel: u16,
    body: Value,
    before_outbound: Option<&mut dyn FnMut(bool)>,
) -> Frame {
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
    let (writer, mut replies) = mpsc::channel(1);
    let barrier = before_outbound.map(|at_barrier| {
        let filler =
            Frame::build(FrameType::Ping, crate::control_flags(), 0, 0, 0, vec![]).unwrap();
        writer.try_send(filler).unwrap();
        let (arrived, wait_for_arrival) = mpsc::channel(1);
        let proceed = Arc::new(tokio::sync::Notify::new());
        *fixture
            .planes
            .egress_deadlines
            .stored_test_barrier
            .lock()
            .unwrap() = Some(Arc::new({
            let proceed = proceed.clone();
            move |rebuilding| {
                let arrived = arrived.clone();
                let proceed = proceed.clone();
                Box::pin(async move {
                    arrived.send(rebuilding).await.unwrap();
                    proceed.notified().await;
                })
            }
        }));
        (at_barrier, wait_for_arrival, proceed)
    });
    crate::handle_frame_for_test(frame, &writer, &fixture.planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, async {
        if let Some((at_barrier, mut arrived, proceed)) = barrier {
            at_barrier(arrived.recv().await.unwrap());
            proceed.notify_one();
            assert_eq!(replies.recv().await.unwrap().header.ty, FrameType::Ping);
            loop {
                tokio::select! {
                    Some(rebuilding) = arrived.recv() => {
                        at_barrier(rebuilding);
                        proceed.notify_one();
                    }
                    reply = replies.recv() => break reply.unwrap(),
                }
            }
        } else {
            replies.recv().await.unwrap()
        }
    })
    .await
    .unwrap();
    *fixture
        .planes
        .egress_deadlines
        .stored_test_barrier
        .lock()
        .unwrap() = None;
    assert_eq!(reply.header.corr, corr);
    reply
}

#[tokio::test]
async fn keyed_page_retry_rechecks_before_the_final_outbound_permit() {
    for rendered in [false, true] {
        let (fixture, store, clock) = fixture();
        fixture.state.lock().unwrap().child_url_override = Some(format!("{CHILD}/secret"));
        let child = accept_site(&store, CHILD).await;
        clock.advance_ms(LEASE - 100);
        child.settle(100);
        accept_site(&store, ROOT).await.settle(LEASE);
        let tab = fixture.claim(1).await;
        let call =
            json!({"name":"browser_use","call_key":"final-replay","arguments":snapshot_args(&tab)});
        let original = request(&fixture, 1, call.clone()).await;
        let mut facts = fixture.planes.routes.get(1, 1).unwrap();
        if rendered {
            facts.consumer_capabilities =
                vec![cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into()];
            fixture.planes.routes.insert(1, 1, facts);
        }
        let before = requests(&fixture);
        let live = wire_request(
            &fixture,
            1,
            call.clone(),
            Some(&mut |rebuilding| assert!(!rebuilding)),
        )
        .await;
        let live: Value = serde_json::from_slice(&live.body).unwrap();
        if rendered {
            assert_eq!(structured(&live)["state_text"], original["state_text"]);
            assert_eq!(structured(&live)["outcome"], "ok");
        } else {
            assert_eq!(live, original);
        }
        assert!(live.to_string().contains("Child message"), "{live}");
        let expired = wire_request(
            &fixture,
            1,
            call,
            Some(&mut |rebuilding| {
                assert!(!rebuilding);
                clock.suspend_ms(100);
            }),
        )
        .await;
        let expired: Value = serde_json::from_slice(&expired.body).unwrap();
        assert_eq!(expired["code"], "call_result_not_retained", "{expired}");
        assert!(!expired.to_string().contains("Child message"));
        assert_eq!(requests(&fixture), before);
    }
}

struct RestoringHost(u32);

const FRONTED_APP: u32 = 41;
const PREVIOUS_APP: u32 = 40;

impl crate::computer_capability::restore::RestoreHost for RestoringHost {
    fn now_ms(&mut self) -> u64 {
        5
    }

    fn pause_ms(&mut self, _: u64) {}

    fn frontmost_pid(&mut self) -> Option<u32> {
        Some(self.0)
    }

    fn request_front(&mut self, pid: u32) -> bool {
        self.0 = pid;
        true
    }

    fn hardware_input_snapshot(
        &mut self,
    ) -> Option<crate::computer::dispatch::HardwareInputSnapshot> {
        Some(crate::computer::dispatch::HardwareInputSnapshot {
            coverage_start_ms: 0,
            last_input_ms: None,
        })
    }
}

/// A reply can wait for a window to be put back before it is sent. A page
/// permission that ends during the wait must still withhold a stored page.
#[tokio::test]
async fn a_stored_page_that_waits_for_a_restore_is_still_checked_before_it_leaves() {
    use crate::computer_capability::restore::{FrontingMode, FrontingPurpose, RestoreObligation};
    use crate::terminal_arbiter::HeldState;

    let (mut fixture, store, clock) = fixture();
    fixture.state.lock().unwrap().child_url_override = Some(format!("{CHILD}/secret"));
    let child = accept_site(&store, CHILD).await;
    clock.advance_ms(LEASE - 100);
    child.settle(100);
    accept_site(&store, ROOT).await.settle(LEASE);
    let tab = fixture.claim(1).await;
    let call =
        json!({"name":"browser_use","call_key":"after-restore","arguments":snapshot_args(&tab)});
    let original = request(&fixture, 1, call.clone()).await;
    assert!(original.to_string().contains("Child message"), "{original}");

    for permission_ends in [false, true] {
        let clock = clock.clone();
        let restores = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let restored = restores.clone();
        Arc::make_mut(&mut fixture.planes).route_test_handler = Some(Arc::new(move || {
            let terminal = crate::TerminalArbiter::current().unwrap();
            let cell = terminal
                .register_restore(RestoreObligation {
                    previous_pid: PREVIOUS_APP,
                    target_pid: FRONTED_APP,
                    target_name: "Fixture".into(),
                    mode: FrontingMode::Background,
                    purpose: FrontingPurpose::NeedsFront,
                    lock: Box::new(()),
                    host: Box::new(RestoringHost(FRONTED_APP)),
                    gate: None,
                })
                .unwrap();
            assert!(cell.begin_front_attempt(0));
            cell.front_confirmed();
            cell.front_attempt_returned();
            let clock = clock.clone();
            let restored = restored.clone();
            // The route runs this only after it has chosen the stored reply.
            terminal.set_release(async move {
                if permission_ends {
                    clock.suspend_ms(100);
                }
                assert_eq!(
                    cell.decide().restore,
                    crate::computer::dispatch::RestoreStatus::Restored
                );
                restored.fetch_add(1, Ordering::Relaxed);
                HeldState::NoneHeld
            });
            Box::pin(async {})
        }));
        let reply = request(&fixture, 1, call.clone()).await;
        assert_eq!(restores.load(Ordering::Relaxed), 1);
        if permission_ends {
            assert_eq!(reply["code"], "call_result_not_retained", "{reply}");
            assert!(!reply.to_string().contains("Child message"));
        } else {
            assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
            assert!(reply.to_string().contains("Child message"), "{reply}");
        }
    }
}

#[tokio::test]
async fn completed_withdraw_rechecks_before_the_final_outbound_permit() {
    let (fixture, store, _) = fixture();
    fixture.state.lock().unwrap().top_level_only = true;
    let root = permanent_site(&store, ROOT);
    let tab = fixture.claim(1).await;
    let original = request(
        &fixture,
        1,
        json!({
        "name":"browser_use","call_key":"final-withdraw","arguments":{
            "browser":"user","action":"navigate","tab":tab,"url":"https://example.com/start",
            "intent":"read the fixture page","severity":{"tier":1,"credential":false,"financial":false},"read_page":true
        }
        }),
    )
    .await;
    assert!(original.to_string().contains("button Go"), "{original}");
    let withdraw = json!({"name":"tool.withdraw","arguments":{"call_key":"final-withdraw"}});
    let before = requests(&fixture);
    let live = wire_request(
        &fixture,
        1,
        withdraw.clone(),
        Some(&mut |rebuilding| {
            assert!(!rebuilding);
        }),
    )
    .await;
    let live: Value = serde_json::from_slice(&live.body).unwrap();
    assert_eq!(
        live,
        json!({"answer":"completed", "result":original, "result_retained":true})
    );
    let ended = wire_request(
        &fixture,
        1,
        withdraw,
        Some(&mut |rebuilding| {
            assert!(!rebuilding);
            assert!(store.revoke(&root.id, store.now_ms()).unwrap());
        }),
    )
    .await;
    let ended: Value = serde_json::from_slice(&ended.body).unwrap();
    assert_eq!(
        ended,
        json!({"answer":"completed", "outcome":"ok", "result_retained":false})
    );
    assert_eq!(requests(&fixture), before);
}

#[tokio::test]
async fn saved_image_rechecks_before_the_final_outbound_permit() {
    use crate::scope_watch::ControlAnswer;
    use subc_protocol::{BindIdentity, Principal, RouteTarget};

    let (fixture, store, _) = fixture();
    fixture.state.lock().unwrap().child_url_override = Some(format!("{CHILD}/secret"));
    let root = permanent_site(&store, ROOT);
    let child = permanent_site(&store, CHILD);
    let tab = fixture.claim(1).await;
    let original = request(
        &fixture,
        1,
        json!({
            "name":"browser_use","arguments":{"browser":"user","action":"screenshot","tab":tab}
        }),
    )
    .await;
    let handle = original["image_handle"].as_str().expect("minted handle");
    let image =
        cerebellum_core::serde_base64::decode(original["image"]["data_b64"].as_str().unwrap())
            .unwrap();

    let broker = crate::AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "broker"),
        Some(Principal::Reserved {
            module_id: "broca".into(),
        }),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    let channel = 8;
    fixture.planes.routes.insert(channel, 1, broker);
    let (control, mut sent) = mpsc::channel::<Frame>(4);
    let scopes = &fixture.planes.scopes;
    assert!(scopes.control.connect(&control));
    let stamp = crate::computer_grants::tests::stamp("test-project");
    let body = json!({"method":"image.resolve", "params":{
        "scope":{"owner":stamp.owner,"ref":stamp.scope_ref,"scope_epoch":stamp.scope_epoch},
        "handle":handle
    }});
    let before = requests(&fixture);
    for ending in [false, true] {
        let answer = async {
            let frame = sent.recv().await.unwrap();
            let request: Value = serde_json::from_slice(&frame.body).unwrap();
            assert_eq!(request["op"], "scope.describe");
            assert!(scopes.control.deliver(
                frame.header.corr,
                ControlAnswer::Response(json!({
                    "op":"scope.describe", "status":"live", "scope_epoch":1,
                    "daemon_incarnation":"test", "owner_synced":true, "owner_configured":true,
                    "scope":stamp,
                }))
            ));
        };
        let mut at_barrier = |rebuilding: bool| {
            assert!(!rebuilding);
            if ending {
                assert!(store.revoke(&child.id, store.now_ms()).unwrap());
            }
        };
        let (reply, ()) = tokio::time::timeout(HANG_GUARD, async {
            tokio::join!(
                wire_request(&fixture, channel, body.clone(), Some(&mut at_barrier)),
                answer
            )
        })
        .await
        .unwrap();
        assert_eq!(reply.header.ty, FrameType::Response);
        if ending {
            assert!(!reply.header.flags.is_binary());
            let refusal: Value = serde_json::from_slice(&reply.body).unwrap();
            assert_eq!(
                refusal,
                json!({"outcome":"image_unavailable", "context":null, "session":null, "detail":{"field":"handle"}})
            );
        } else {
            assert!(reply.header.flags.is_binary());
            let head_len = u32::from_be_bytes(reply.body[..4].try_into().unwrap()) as usize;
            assert_eq!(&reply.body[4 + head_len..], image);
        }
    }
    assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), [root]);
    assert_eq!(requests(&fixture), before);
}

#[tokio::test]
async fn direct_screenshot_retry_and_withdraw_omit_the_entire_revoked_reply() {
    let (fixture, store, _) = fixture();
    fixture.state.lock().unwrap().top_level_only = true;
    let row = permanent_site(&store, ROOT);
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

fn screenshot_data(reply: &Value, rendered: bool) -> &str {
    if rendered {
        assert!(structured(reply)["image"].get("data_b64").is_none());
        reply["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|part| part["type"] == "image")
            .and_then(|part| part["data"].as_str())
    } else {
        reply["image"]["data_b64"].as_str()
    }
    .expect("the first reply includes the picture")
}

fn screenshot_pixel(reply: &Value, rendered: bool, x: usize, y: usize) -> [u8; 3] {
    super::super::frame_privacy::pixel(
        &json!({"image":{"data_b64":screenshot_data(reply, rendered)}}),
        x,
        y,
    )
}

async fn assert_picture_not_retained(fixture: &Fixture, channel: u16, call: &Value) {
    use crate::journal::call_records::{principal_label, CallState, Lookup};

    let before = requests(fixture);
    let retry = request(fixture, channel, call.clone()).await;
    assert_eq!(retry["code"], "call_result_not_retained", "{retry}");
    // A covered picture leaves as JPEG, whose base64 starts like this.
    assert!(!retry.to_string().contains("/9j/"));
    let key = call["call_key"].as_str().unwrap();
    let withdrawn = request(
        fixture,
        channel,
        json!({"name":"tool.withdraw","arguments":{"call_key":key}}),
    )
    .await;
    assert_eq!(
        withdrawn,
        json!({"answer":"completed","outcome":"ok","result_retained":false})
    );
    let facts = fixture.planes.routes.get(channel, 1).unwrap();
    let Lookup::Own(settled) = fixture
        .planes
        .calls
        .lookup(&principal_label(facts.principal.as_ref()), key)
    else {
        panic!("the keyed capture lost its settlement");
    };
    assert_eq!(settled.state, CallState::Replied);
    assert_eq!(settled.outcome.as_deref(), Some("ok"));
    assert!(settled.reply.is_none(), "the body must not enter the cache");
    assert_eq!(requests(fixture), before, "neither path may dispatch again");
}

#[tokio::test]
async fn covered_screenshot_is_delivered_once_in_both_reader_formats() {
    use super::super::{frame_privacy, image_frames};

    for rendered in [false, true] {
        let (fixture, store, _) = fixture();
        permanent_site(&store, ROOT);
        let tab = fixture.claim(1).await;
        let mut facts = fixture.planes.routes.get(1, 1).unwrap();
        if rendered {
            facts.consumer_capabilities =
                vec![cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into()];
            fixture.planes.routes.insert(1, 1, facts);
        }
        let view = |reply: &Value| {
            if rendered {
                structured(reply).clone()
            } else {
                reply.clone()
            }
        };
        let picture = |key| {
            json!({"name":"browser_use","call_key":key,"arguments":{
                "browser":"user","action":"screenshot","tab":tab}})
        };
        {
            let mut state = fixture.state.lock().unwrap();
            state.top_level_only = true;
            state.screenshot_metrics = Some(image_frames::screenshot_metrics(100, 100));
            state.screenshot_images = [100, 100, 10, 100].map(frame_privacy::red_png).into();
        }
        let unrelated = picture("approved-before-cover");
        let approved = request(&fixture, 1, unrelated.clone()).await;
        let approved_view = view(&approved);
        let approved_handle = approved_view["image_handle"].as_str().unwrap();
        {
            let mut state = fixture.state.lock().unwrap();
            state.top_level_only = false;
            state.child_url_override = Some(frame_privacy::CHILD_URL.into());
        }
        let covered_call = picture("covered");
        let covered = request(&fixture, 1, covered_call.clone()).await;
        let covered_view = view(&covered);
        assert_eq!(covered_view["outcome"], "ok", "{covered}");
        assert_eq!(screenshot_pixel(&covered, rendered, 10, 10), [255, 0, 0]);
        assert_eq!(screenshot_pixel(&covered, rendered, 40, 35), [0, 0, 0]);
        assert_picture_not_retained(&fixture, 1, &covered_call).await;
        assert!(covered_view.get("image_handle").is_none(), "{covered}");

        let mut crop_call = picture("covered-outside-crop");
        crop_call["arguments"]["snapshot_id"] = covered_view["snapshot_id"].clone();
        crop_call["arguments"]["region"] = json!({"x":0,"y":0,"width":10,"height":10});
        let crop = request(&fixture, 1, crop_call.clone()).await;
        let crop_view = view(&crop);
        assert_eq!(crop_view["outcome"], "ok", "{crop}");
        assert_eq!(crop_view["image_width_px"], 10);
        assert_eq!(screenshot_pixel(&crop, rendered, 9, 9), [255, 0, 0]);
        assert!(crop_view.get("image_handle").is_none(), "{crop}");
        assert_picture_not_retained(&fixture, 1, &crop_call).await;
        assert_eq!(fixture.planes.image_handles.held(), 1);

        permanent_site(&store, CHILD);
        assert_picture_not_retained(&fixture, 1, &covered_call).await;
        assert_picture_not_retained(&fixture, 1, &crop_call).await;
        assert_eq!(request(&fixture, 1, unrelated).await, approved);
        let scope = crate::computer_grants::tests::stamp("test-project").scope_ref;
        assert!(fixture
            .planes
            .image_handles
            .resolve_for_test(approved_handle, &[scope.as_str()], crate::wall_clock_ms())
            .is_some());

        let fresh_call = picture("approved-after-cover");
        let fresh = request(&fixture, 1, fresh_call.clone()).await;
        let fresh_view = view(&fresh);
        assert_eq!(fresh_view["outcome"], "ok", "{fresh}");
        assert_ne!(fresh_view["snapshot_id"], covered_view["snapshot_id"]);
        assert_eq!(screenshot_pixel(&fresh, rendered, 40, 35), [255, 0, 0]);
        let fresh_handle = fresh_view["image_handle"].as_str().unwrap();
        assert_ne!(fresh_handle, approved_handle);
        assert_eq!(request(&fixture, 1, fresh_call).await, fresh);
        let captures = fixture
            .state
            .lock()
            .unwrap()
            .commands
            .iter()
            .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
            .filter(|command| command["method"] == "Page.captureScreenshot")
            .count();
        assert_eq!(captures, 4, "each fresh call captures exactly one image");
    }
}

#[tokio::test]
async fn covered_screenshot_from_resumed_consent_has_only_a_durable_late_result() {
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into()))
            .with_fixture_clock(crate::agent_grants::TestWebsiteClock::new()),
    );
    let fixture = Fixture::with_agent_grants(Some(Arc::new(script.clone())), Some(store.clone()));
    fixture.state.lock().unwrap().child_url_override = Some(format!("{CHILD}/secret"));
    let tab = fixture.claim(1).await;
    bind_run(&fixture, true).await;
    let key = "late-covered-picture";
    let id = "el_site_picture";
    let args = json!({"browser":"user","action":"screenshot","tab":tab});
    script.then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":id})),
    );
    let held = run(&fixture, args.clone(), key).await;
    assert_eq!(held["held"]["detail"]["ask_id"], id, "{held}");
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
        "start-resume",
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
    let late = tokio::time::timeout(HANG_GUARD, async {
        loop {
            let reply = pull().await;
            if reply["entries"][0]["call_key"] == key {
                return reply;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the resumed screenshot settled");
    let entry = &late["entries"][0];
    assert_eq!(entry["kind"], "result", "{late}");
    assert_eq!(
        structured(&entry["result"]),
        &json!({"outcome":"outcome_unknown"}),
        "the late result uses the existing content-free fallback"
    );
    assert!(!late.to_string().contains("/9j/"));
    assert!(!late.to_string().contains("image_handle"));
    assert_eq!(fixture.planes.image_handles.held(), 0);
    let call = json!({"name":"browser_use","call_key":key,"arguments":args});
    assert_picture_not_retained(&fixture, RUN, &call).await;

    let before = requests(&fixture);
    permanent_site(&store, CHILD);
    assert_eq!(pull().await, late);
    assert_picture_not_retained(&fixture, RUN, &call).await;
    let mut legacy = fixture.planes.routes.get(RUN, 1).unwrap();
    legacy.consumer_capabilities.clear();
    fixture.planes.routes.insert(RUN, 1, legacy);
    let legacy_late = pull().await;
    assert_eq!(legacy_late["entries"][0]["event_id"], entry["event_id"]);
    assert_eq!(
        legacy_late["entries"][0]["result"],
        json!({"outcome":"outcome_unknown"})
    );
    assert_eq!(requests(&fixture), before);
}

#[tokio::test]
async fn live_website_row_cannot_release_a_page_while_revocations_are_unchecked() {
    let (fixture, store, _) = fixture();
    fixture.state.lock().unwrap().top_level_only = true;
    permanent_site(&store, ROOT);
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

async fn add_resumed_snapshot(fixture: &Fixture, tab: &str, key: &str) {
    add_resumed_reply(fixture, snapshot_args(tab), key, "Child message").await;
}

async fn add_resumed_reply(fixture: &Fixture, args: Value, key: &str, page_text: &str) {
    use crate::journal::call_records::{DispatchEvidence, HandoffEnding, Lookup};
    let reply = run(fixture, args, key).await;
    assert!(reply.to_string().contains(page_text), "{reply}");
    let calls = &fixture.planes.calls;
    let carrier = "reserved:basal";
    let Lookup::Own(snapshot) = calls.lookup(carrier, key) else {
        panic!("the keyed snapshot has no record");
    };
    let retained = snapshot.reply.unwrap();
    let proof = retained
        .page_proof()
        .expect("the page read used page grants");
    let now = crate::wall_clock_ms();
    // Simulate an already settled continuation by persisting its durable
    // outcome and overlaying a reply produced by the real browser tool.
    calls
        .hold_handoff(carrier, key, key, snapshot.scope.unwrap(), ROOT, now)
        .unwrap();
    calls
        .finish_handoff(carrier, key, HandoffEnding::Unknown, now)
        .unwrap();
    calls
        .finish_browser_request(
            carrier,
            key,
            retained.readdressed(1, RUN, 1, 1),
            DispatchEvidence::default(),
            crate::grant_enforcement::reply_release::Release::Page(proof),
            now,
        )
        .unwrap();
}

#[tokio::test]
async fn late_page_pull_falls_back_to_the_durable_result_after_expiry() {
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    let clock = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into())).with_fixture_clock(clock.clone()),
    );
    const OTHER_CHILD: &str = "https://other-fixture.example";
    // Let the two receipts age before the root card starts its own full lease.
    // Don't settle either child until after the first page has been delivered.
    let first = accept_site(&store, CHILD).await;
    clock.advance_ms(100);
    let second = accept_site(&store, OTHER_CHILD).await;
    clock.advance_ms(LEASE - 200);
    let fixture = Fixture::with_agent_grants(Some(Arc::new(script.clone())), Some(store.clone()));
    fixture.state.lock().unwrap().top_level_only = true;
    let tab = fixture.claim(1).await;
    bind_run(&fixture, true).await;
    let key = "late-navigation";
    let id = "el_site_replay";
    let args = json!({"browser":"user","action":"navigate","tab":tab,"url":"https://example.com/start",
        "intent":"read the fixture page","severity":{"tier":1,"credential":false,"financial":false},"read_page":true});
    script.then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":id})),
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
    assert!(!live.to_string().contains("Child message"), "{live}");
    assert_eq!(pull().await, live);
    fixture.state.lock().unwrap().top_level_only = false;
    for (origin, key, receipt, remaining_ms) in [
        (CHILD, "first-overlay", first, 100),
        (OTHER_CHILD, "second-overlay", second, 200),
    ] {
        receipt.settle(remaining_ms);
        fixture.state.lock().unwrap().child_url_override = Some(format!("{origin}/secret"));
        add_resumed_snapshot(&fixture, &tab, key).await;
    }
    let body = json!({"name":"late_results","arguments":{"since":null}});
    let mut live_barrier = |rebuilding: bool| assert!(!rebuilding);
    let all_live = wire_request(&fixture, RUN, body.clone(), Some(&mut live_barrier)).await;
    let all_live: Value = serde_json::from_slice(&all_live.body).unwrap();
    assert_eq!(
        all_live["entries"].as_array().unwrap().len(),
        3,
        "{all_live}"
    );
    assert_eq!(&all_live["entries"][0], entry);
    for index in 1..3 {
        assert!(all_live["entries"][index]["result"]
            .to_string()
            .contains("Child message"));
    }
    let before = requests(&fixture);
    let mut passes = Vec::new();
    let mixed = wire_request(
        &fixture,
        RUN,
        body,
        Some(&mut |rebuilding| {
            passes.push(rebuilding);
            if passes.len() <= 2 {
                clock.suspend_ms(100);
            }
        }),
    )
    .await;
    assert_eq!(passes, [false, true, true]);
    let mixed: Value = serde_json::from_slice(&mixed.body).unwrap();
    assert_eq!(mixed["cursor"], all_live["cursor"]);
    assert_eq!(mixed["more"], all_live["more"]);
    assert_eq!(mixed["entries"][0], all_live["entries"][0]);
    for index in 1..3 {
        let before = &all_live["entries"][index];
        let after = &mixed["entries"][index];
        assert_eq!(after["call_key"], before["call_key"]);
        assert_eq!(after["event_id"], before["event_id"]);
        assert_eq!(after["kind"], "result");
        assert_eq!(structured(&after["result"])["outcome"], "unknown");
        assert!(!after.to_string().contains("Child message"));
    }
    assert_eq!(pull().await, mixed);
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
    assert_eq!(expired["cursor"], all_live["cursor"]);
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

/// A click whose reply carries the page: confirmed, or unconfirmed because a
/// child frame was replaced while it ran.
async fn page_click(fixture: &Fixture, confirmed: bool) -> Value {
    let tab = fixture.claim(1).await;
    let (page, _) = fixture.snapshot(1, &tab, "deny").await;
    let mut after = ax();
    after["nodes"][2]["name"]["value"] = json!("Page text after the click");
    let mut state = fixture.state.lock().unwrap();
    state.captures.clear();
    state.ax_override = Some(after);
    state.after_click.child_replaced = !confirmed;
    click(&tab, &page, &reference(&page, "Go"))
}

fn assert_page_click(reply: &Value, confirmed: bool) {
    assert_eq!(
        reply["outcome"],
        if confirmed { "ok" } else { "outcome_unknown" },
        "{reply}"
    );
    assert!(reply.to_string().contains("Page text after"), "{reply}");
}

#[tokio::test]
async fn an_unconfirmed_reply_with_a_page_is_replayed_only_while_its_approval_holds() {
    for confirmed in [true, false] {
        for expires in [true, false] {
            let (fixture, store, clock) = fixture();
            let row = if expires {
                let accepted = accept_site(&store, ROOT).await;
                clock.advance_ms(LEASE - 100);
                accepted.settle(100)
            } else {
                permanent_site(&store, ROOT)
            };
            let args = page_click(&fixture, confirmed).await;
            let call = json!({"name":"browser_use","call_key":"click","arguments":args});
            let original = request(&fixture, 1, call.clone()).await;
            assert_page_click(&original, confirmed);
            let before = requests(&fixture);
            assert_eq!(request(&fixture, 1, call.clone()).await, original);

            // The approval ends while the replay waits to be sent.
            let ended = wire_request(
                &fixture,
                1,
                call.clone(),
                Some(&mut |_| {
                    if expires {
                        clock.suspend_ms(100);
                    } else {
                        assert!(store.revoke(&row.id, store.now_ms()).unwrap());
                    }
                }),
            )
            .await;
            let ended: Value = serde_json::from_slice(&ended.body).unwrap();
            // It has also ended before the next replay is looked up.
            let withdraw = json!({"name":"tool.withdraw","arguments":{"call_key":"click"}});
            let withdrawn = request(&fixture, 1, withdraw).await;
            for reply in [ended, request(&fixture, 1, call).await] {
                assert_eq!(reply["code"], "call_result_not_retained", "{reply}");
                assert!(!reply.to_string().contains("Page text after"), "{reply}");
            }
            assert!(
                !withdrawn.to_string().contains("Page text after"),
                "{withdrawn}"
            );
            assert_eq!(requests(&fixture), before, "no replay reaches Chrome");
        }
    }
}

/// The approval ends once Chrome has given up the page, before the reply is
/// complete.
#[tokio::test]
async fn an_approval_withdrawn_after_the_page_was_read_keeps_it_out_of_the_reply() {
    for confirmed in [true, false] {
        let (fixture, store, _) = fixture();
        let row = permanent_site(&store, ROOT);
        let args = page_click(&fixture, confirmed).await;
        // The last document read follows the capture. The first one checks where
        // the click landed, or whether it replaced the top page.
        let reads = 3;
        let revoke = move || assert!(store.revoke(&row.id, store.now_ms()).unwrap());
        fixture.state.lock().unwrap().after_click.on_document_read =
            Some((reads, Box::new(revoke)));
        let call = json!({"name":"browser_use","call_key":"click","arguments":args});
        let reply = request(&fixture, 1, call.clone()).await;
        {
            let state = fixture.state.lock().unwrap();
            assert_eq!(state.captures, ["main", "foreign"], "{confirmed}");
            assert!(state.after_click.on_document_read.is_none());
        }
        for reply in [reply, request(&fixture, 1, call).await] {
            let text = reply.to_string();
            assert!(!text.contains("Page text after"), "{confirmed}: {reply}");
            assert!(!text.contains("Child message"), "{confirmed}: {reply}");
        }
    }
}

/// A first reply is chosen before it waits for a place in the outgoing queue.
/// An approval that ends in that wait must not separate the two outcomes.
#[tokio::test]
async fn a_chosen_first_reply_is_delivered_alike_for_both_outcomes() {
    let mut delivered = Vec::new();
    for confirmed in [true, false] {
        let (fixture, store, _) = fixture();
        let row = permanent_site(&store, ROOT);
        let args = page_click(&fixture, confirmed).await;
        let call = json!({"name":"browser_use","call_key":"click","arguments":args});
        let mut revoked = false;
        let reply = wire_request(
            &fixture,
            1,
            call.clone(),
            Some(&mut |_| {
                if !std::mem::replace(&mut revoked, true) {
                    assert!(store.revoke(&row.id, store.now_ms()).unwrap());
                }
            }),
        )
        .await;
        let reply: Value = serde_json::from_slice(&reply.body).unwrap();
        delivered.push(reply.to_string().contains("Page text after"));
        let replay = request(&fixture, 1, call).await;
        assert!(!replay.to_string().contains("Page text after"), "{replay}");
    }
    assert_eq!(delivered[0], delivered[1]);
}

/// A program can also pull the reply later, with `late_results`.
#[tokio::test]
async fn an_unconfirmed_page_leaves_late_results_when_its_approval_expires() {
    let (fixture, store, clock) = fixture();
    accept_site(&store, ROOT).await.settle(LEASE);
    let args = page_click(&fixture, false).await;
    // The program acts on its head's tab and snapshot.
    bind_run(&fixture, true).await;
    add_resumed_reply(&fixture, args, "late-click", "Page text after").await;
    let pull = || {
        request(
            &fixture,
            RUN,
            json!({"name":"late_results","arguments":{"since":null}}),
        )
    };
    let live = pull().await;
    let result = structured(&live["entries"][0]["result"]);
    assert_eq!(result["outcome"], "outcome_unknown", "{live}");
    assert!(result.to_string().contains("Page text after"), "{live}");
    clock.suspend_ms(LEASE);
    let expired = pull().await;
    assert_eq!(
        expired["entries"][0]["event_id"],
        live["entries"][0]["event_id"]
    );
    assert!(
        !expired.to_string().contains("Page text after"),
        "{expired}"
    );
}
