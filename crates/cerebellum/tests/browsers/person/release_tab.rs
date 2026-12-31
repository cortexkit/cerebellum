use super::*;

const REMEDY: &str = "Call status in Your Chrome to check whether the tab is still available.";

#[derive(Default)]
pub(super) struct Script {
    attaches: usize,
    attach_revision: Option<Option<u64>>,
    last_dispatch_id: Option<u64>,
    wait_at_attach: bool,
    refusal: Option<&'static str>,
    wrong_handle: bool,
    wrong_epoch: bool,
}

pub(super) fn note_dispatch(state: &mut DoubleState, command: &Value, id: u64) {
    if command["action"] == "release_tab" {
        state.release.last_dispatch_id = Some(id);
    }
}

pub(super) fn attach_revision(state: &mut DoubleState, command: &Value) -> Option<Option<u64>> {
    if command["action"] == "release_tab" {
        state.release.attaches += 1;
        if state.release.wait_at_attach {
            return None;
        }
        if let Some(revision) = state.release.attach_revision {
            return Some(revision);
        }
    }
    (!state.hang_attach).then(|| extension_revision(state))
}

pub(super) fn stamp_refusal(state: &DoubleState, reason: &str) -> Value {
    let detail = match reason {
        _ if state.refusals.contains_key(reason) => state.refusals[reason].clone(),
        "tab_release_unconfirmed" => json!({"reason":reason,"remedy":REMEDY}),
        "tab_release_refused" => json!({"reason":reason}),
        "state_changed_by_person" => json!({"reason":reason,"remedy":"read again"}),
        _ => json!({"reason":reason,"remedy":"use an eligible claimed Agent-group tab"}),
    };
    stamp_revision(state, detail)
}

pub(super) fn execute_release(
    state: &mut DoubleState,
    route: Route,
    epoch: u64,
    command: &Value,
) -> Result<Value, String> {
    let handle = command["tab"].as_str().unwrap();
    assert_eq!(
        *command,
        json!({"version":2,"action":"release_tab","tab":handle})
    );
    let tab = state.tabs.get_mut(handle).ok_or("unknown_tab")?;
    if !tab.group {
        return Err("tab_not_in_agent_group".into());
    }
    if tab.owner != Some(route) {
        return Err("tab_not_claimed".into());
    }
    if !tab.handed {
        return Err("tab_not_handed".into());
    }
    if let Some(reason) = state.release.refusal {
        return Err(reason.into());
    }
    tab.group = false;
    tab.owner = None;
    Ok(json!({
        "tab": if state.release.wrong_handle { "wrong" } else { handle },
        "connection_epoch": if state.release.wrong_epoch { epoch + 1 } else { epoch },
    }))
}

pub(super) fn args(tab: &str) -> Value {
    json!({"browser":"user","action":"release_tab","tab":tab})
}

fn release_dispatches(fixture: &Fixture) -> usize {
    fixture
        .state
        .lock()
        .unwrap()
        .commands
        .iter()
        .filter(|plan| plan["action"] == "release_tab")
        .count()
}

fn add_handed(fixture: &Fixture, tab: &str) {
    fixture.state.lock().unwrap().tabs.insert(
        tab.into(),
        DoubleTab {
            handed: true,
            owner: None,
            group: true,
            url: "https://example.com/".into(),
            loader: 1,
            interaction: 1,
        },
    );
}

async fn sibling_snapshot(fixture: &Fixture) -> Value {
    add_handed(fixture, "sibling");
    let (claimed, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"claim_tab","tab":"sibling"}),
            "deny",
        )
        .await;
    assert_eq!(claimed["outcome"], "ok");
    let (snapshot, _) = fixture.snapshot(1, "sibling", "allow_30m").await;
    assert_eq!(snapshot["outcome"], "ok");
    snapshot
}

async fn assert_sibling_actionable(fixture: &Fixture, sibling: &Value) {
    let (reply, _) = fixture
        .call(
            1,
            click("sibling", sibling, &reference(sibling, "Go")),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "sibling claim and ref still work");
}

async fn assert_no_local_claim(fixture: &Fixture, tab: &str, count: usize) {
    let (reply, _) = fixture.call(1, args(tab), "deny").await;
    assert_eq!(reply, refusal("tab_not_claimed"));
    assert_eq!(release_dispatches(fixture), count);
}

#[tokio::test]
async fn wire_release_returns_exactly_one_tab_and_keeps_sibling_refs() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let sibling = sibling_snapshot(&fixture).await;
    let before = fixture.state.lock().unwrap().commands.len();
    read_tool_result_v1(&fixture);
    let (reply, cards) = fixture.call(1, args(&tab), "deny").await;
    assert_eq!(
        reply["structuredContent"],
        json!({"browser":"user","outcome":"ok","tab":tab,"input_dispatched":false})
    );
    assert!(content_text(&reply).contains("The tab was returned and left open in Chrome."));
    assert!(cards.is_empty());
    {
        let fake = fixture.state.lock().unwrap();
        assert_eq!(
            fake.commands[before..],
            [
                json!({"version":2,"action":"status"}),
                json!({"version":2,"action":"release_tab","tab":tab})
            ]
        );
        assert!(!fake.tabs[&tab].group);
        assert!(fake.tabs["sibling"].group);
        assert!(fake.inputs.is_empty());
    }
    let log = fixture.planes.activity_lines_for_test();
    assert!(log
        .lines()
        .any(|line| line.contains("browser.release_tab") && line.contains("\"do\":\"begin\"")));
    assert!(log
        .lines()
        .filter(|line| line.contains("release_tab"))
        .all(|line| !line.contains("connection_epoch") && !line.contains("handed")));
    let (reply, _) = fixture.call(2, args(&tab), "deny").await;
    assert_eq!(reply, refusal("tab_not_claimed"));
    let (status, _) = fixture
        .call(2, json!({"browser":"user","action":"status"}), "deny")
        .await;
    assert_eq!(status["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(status["tabs"][0]["tab"], "sibling");
    let (reply, _) = fixture
        .call(
            2,
            click("sibling", &sibling, &reference(&sibling, "Go")),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok");
    let state = fixture.planes.user_browser.target().state_for_test();
    let snapshot_id = snapshot["snapshot_id"].as_str().unwrap();
    assert!(!state.snapshots_for_test().contains_key(snapshot_id));
    assert!(!state
        .snapshot_order_for_test()
        .iter()
        .any(|id| id == snapshot_id));
    assert!(!state.settlement_noted_for_test().contains(&tab));
    assert_eq!(release_dispatches(&fixture), 1);
}

#[tokio::test]
async fn release_definite_refusals_keep_the_existing_snapshot() {
    for (script, reason, dispatches) in [
        (
            Script {
                attach_revision: Some(Some(35)),
                ..Script::default()
            },
            "extension_outdated",
            0,
        ),
        (
            Script {
                attach_revision: Some(None),
                ..Script::default()
            },
            "extension_outdated",
            0,
        ),
        (
            Script {
                refusal: Some("tab_release_refused"),
                ..Script::default()
            },
            "tab_release_refused",
            1,
        ),
    ] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        fixture.state.lock().unwrap().release = script;
        let (reply, cards) = fixture.call(1, args(&tab), "deny").await;
        assert_eq!(reply["reason"], reason);
        assert_eq!(reply["input_dispatched"], false);
        assert!(reply.get("effect_status").is_none());
        assert!(cards.is_empty());
        assert_eq!(release_dispatches(&fixture), dispatches);
        assert!(fixture.state.lock().unwrap().tabs[&tab].group);
        let (next, _) = fixture
            .call(
                1,
                click(&tab, &snapshot, &reference(&snapshot, "Go")),
                "allow_30m",
            )
            .await;
        assert_eq!(
            next["outcome"], "ok",
            "original snapshot stays actionable after {reason}"
        );
    }
}

#[tokio::test]
async fn release_without_custody_is_a_local_refusal_and_never_takes_over() {
    use crate::browser_session::{BROWSER_CLOSE, BROWSER_LAUNCH};
    let actions = |cap: &str| {
        crate::flat_tools::browser_tool(&[cap.into()])
            .unwrap()
            .schema["properties"]["action"]["enum"]
            .clone()
    };
    assert!(!actions(BROWSER_LAUNCH)
        .as_array()
        .unwrap()
        .contains(&json!("release_tab")));
    assert!(actions(BROWSER_CLOSE)
        .as_array()
        .unwrap()
        .contains(&json!("release_tab")));
    let fixture = Fixture::new();
    assert_no_local_claim(&fixture, "handed", 0).await;
    let (inventory, _) = fixture
        .call(1, json!({"browser":"user","action":"status"}), "deny")
        .await;
    assert_eq!(inventory["tabs"][0]["claim"], "unclaimed_handed");
    let tab = fixture.claim(1).await;
    for (field, value) in [
        ("tab", Value::Null),
        ("tab", json!(123)),
        ("tab", json!("")),
        ("url", json!("https://example.test/")),
    ] {
        let mut bad = args(&tab);
        if value.is_null() {
            bad.as_object_mut().unwrap().remove(field);
        } else {
            bad[field] = value;
        }
        let (reply, _) = fixture.call(1, bad, "deny").await;
        assert_eq!(reply["outcome"], "invalid_request");
        assert!(reply.get("input_dispatched").is_none());
    }
    let owner = Route {
        channel: 221,
        epoch: 1,
    };
    fixture
        .planes
        .user_browser
        .target()
        .seed_claim_for_test(tab.clone(), owner);
    assert_no_local_claim(&fixture, &tab, 0).await;
    assert_eq!(
        fixture
            .planes
            .user_browser
            .target()
            .state_for_test()
            .claim_owner_for_test(&tab),
        Some(owner)
    );
    assert!(fixture.state.lock().unwrap().tabs[&tab].group);
}

#[tokio::test]
async fn release_lost_custody_refusal_does_not_restore_claim() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    fixture
        .state
        .lock()
        .unwrap()
        .tabs
        .get_mut(&tab)
        .unwrap()
        .group = false;
    let (reply, _) = fixture.call(1, args(&tab), "deny").await;
    assert_eq!(reply["reason"], "tab_not_in_agent_group");
    assert_eq!(reply["input_dispatched"], false);
    assert!(reply.get("effect_status").is_none());
    assert_no_local_claim(&fixture, &tab, 1).await;
    assert!(!fixture
        .planes
        .user_browser
        .target()
        .state_for_test()
        .snapshots_for_test()
        .contains_key(snapshot["snapshot_id"].as_str().unwrap()));
}

#[tokio::test]
async fn release_refuses_a_tab_that_was_opened_not_handed() {
    let fixture = Fixture::new();
    let (opened, _) = fixture
        .call(1, json!({"browser":"user","action":"open_tab"}), "deny")
        .await;
    let tab = opened["tab"].as_str().unwrap();
    let (reply, _) = fixture.call(1, args(tab), "deny").await;
    assert_eq!(reply["reason"], "tab_not_handed");
    assert_eq!(reply["input_dispatched"], false);
    assert!(reply.get("effect_status").is_none());
    assert_eq!(release_dispatches(&fixture), 1);
    assert!(fixture.state.lock().unwrap().tabs[tab].group);
    let state = fixture.planes.user_browser.target().state_for_test();
    assert!(state.claims_for_test().contains_key(tab));
    assert!(state.unobserved_blank_for_test().contains(tab));
}

#[tokio::test]
async fn release_connection_loss_is_unknown_and_reconnect_never_replays_it() {
    let fixture = Fixture::new();
    let target_tab = fixture.claim(1).await;
    let _ = sibling_snapshot(&fixture).await;
    fixture.state.lock().unwrap().hang_action = Some("release_tab");
    let started = fixture.start(1, args(&target_tab), "deny");
    until(|| release_dispatches(&fixture) == 1).await;
    let bridge = &fixture.planes.user_browser;
    bridge.disconnect_for_policy_test(fixture.epoch);
    let reply = fixture.finish(started).await;
    assert_eq!(reply["outcome"], "outcome_unknown");
    assert_eq!(reply["reason"], "connection_lost");
    assert_eq!(reply.get("input_dispatched"), Some(&Value::Null));
    assert_eq!(reply["effect_status"], "effect_indeterminate");
    assert!(bridge
        .target()
        .state_for_test()
        .claims_for_test()
        .is_empty());
    assert!(bridge
        .target()
        .state_for_test()
        .snapshots_for_test()
        .is_empty());
    let (disconnected, _) = fixture.call(1, args("sibling"), "deny").await;
    assert_eq!(disconnected["reason"], "not_connected");
    assert_eq!(disconnected["input_dispatched"], false);

    let (epoch, mut messages) = bridge.connect_for_policy_test();
    let responder = bridge.clone();
    let worker = tokio::spawn(async move {
        // The person hands a tab over again after reconnect; the old handles
        // and claims belong to the ended connection and never come back.
        for action in ["status", "claim_tab"] {
            let attach = messages.recv().await.unwrap();
            let MessageBody::Attach { command, .. } = attach.body else {
                panic!("expected Attach");
            };
            assert_eq!(command["action"], action);
            let body = if action == "status" {
                json!({"tabs":[{"tab":"fresh","claimed":false,"handed":true,"interaction_epoch":1}],"connection_epoch":epoch,"extension_revision":EXTENSION_REVISION})
            } else {
                assert_eq!(command["tab"], "fresh");
                json!({"tab":"fresh","interaction_epoch":1,"connection_epoch":epoch,"extension_revision":EXTENSION_REVISION})
            };
            let send = |body| {
                responder.receive_for_policy_test(Message {
                    id: attach.id,
                    epoch,
                    body,
                })
            };
            send(MessageBody::Attached {
                extension_revision: Some(EXTENSION_REVISION),
            });
            assert_eq!(messages.recv().await.unwrap().body, MessageBody::Dispatch);
            send(MessageBody::Dispatched {
                input_dispatched: false,
            });
            send(MessageBody::Completed {
                result: body,
                input_dispatched: false,
                detached: true,
            });
        }
    });
    assert_no_local_claim(&fixture, &target_tab, 1).await;
    let (inventory, _) = fixture
        .call(1, json!({"browser":"user","action":"status"}), "deny")
        .await;
    assert_eq!(inventory["tabs"][0]["claim"], "unclaimed_handed");
    let (claimed, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"claim_tab","tab":"fresh"}),
            "deny",
        )
        .await;
    assert_eq!(claimed["outcome"], "ok");
    assert_eq!(claimed["tab"], "fresh");
    worker.await.unwrap();
    assert_eq!(release_dispatches(&fixture), 1);
}

#[tokio::test]
async fn release_refuses_a_revision_35_probe_without_attaching_release() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_eq!(snapshot["outcome"], "ok");
    fixture.state.lock().unwrap().extension_revision = Some(Some(35));
    let (reply, _) = fixture.call(1, args(&tab), "deny").await;
    assert_eq!(reply["reason"], "extension_outdated");
    assert_eq!(reply["detail"]["required_revision"], 36);
    assert_eq!(reply["input_dispatched"], false);
    assert_eq!(fixture.state.lock().unwrap().release.attaches, 0);
    // The refused return leaves the claim and its approval usable. Revision 35
    // is also too old for guarded input, so show that with a read.
    let (next, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(next["outcome"], "ok");
    assert!(cards.is_empty());
}

#[tokio::test]
async fn pinned_user_browser_calls_and_single_tab_return_across_extension_revisions() {
    use cortexkit_role_tool_provider::call::ToolMajorPin;

    // Older callers may send a shipped legacy pin or a versioned pin with the same major.
    let pins = [
        "tp1:browser_use:1a91daf0ea738488ff8e10dbc4844f04ab333a5fbcf535823aca083c70aaabfc:1",
        "tp1:browser_use:87247b7d017d8d89804236fe6077abf3b065475fe7b650e5243a7b7b01e0587c:1",
        "tp1:browser_use:e1b534c70f50f0f50b03ab190ee62389011feac9a04dba6d54f965ac4228b786:1",
        "tp1:browser_use:5b46497176a6e025850b51f527aa4d833d1b38cff32f9df6743b6ca7bb6a9a65:1",
    ];
    let versioned = ToolMajorPin::new(
        "browser_use",
        "5b46497176a6e025850b51f527aa4d833d1b38cff32f9df6743b6ca7bb6a9a65",
        1,
    )
    .encode()
    .unwrap();
    let status = json!({"browser":"user","action":"status"});
    for revision in [35, 36] {
        let fixture = Fixture::new();
        fixture.state.lock().unwrap().extension_revision = Some(Some(revision));
        let mut tab = String::new();
        for pin in pins.into_iter().chain([versioned.as_str()]) {
            let started = fixture.start_with_pin(1, status.clone(), "deny", Some(pin));
            let reply = fixture.finish(started).await;
            assert_eq!(reply["outcome"], "ok", "status under a supported pin");
            assert_eq!(reply["tabs"].as_array().unwrap().len(), 1);
            assert_eq!(reply["tabs"][0]["claim"], "unclaimed_handed");
            tab = reply["tabs"][0]["tab"].as_str().unwrap().to_owned();
            assert_eq!(tab, "handed");
        }
        let claim = json!({"browser":"user","action":"claim_tab","tab":tab});
        let started = fixture.start_with_pin(1, claim, "deny", Some(&versioned));
        let reply = fixture.finish(started).await;
        assert_eq!(
            reply["outcome"], "ok",
            "claim under the earlier catalog pin"
        );
        assert_eq!(reply["tab"], tab);

        let (reply, cards) = fixture.call(1, args(&tab), "deny").await;
        assert_eq!(reply["input_dispatched"], false);
        assert!(cards.is_empty());
        if revision == 35 {
            assert_eq!(reply["reason"], "extension_outdated");
            assert_eq!(reply["detail"]["required_revision"], 36);
            assert!(reply.get("effect_status").is_none());
            assert_eq!(release_dispatches(&fixture), 0);
            assert_eq!(fixture.state.lock().unwrap().release.attaches, 0);
            let snapshot = json!({"browser":"user","action":"snapshot","tab":tab});
            let started = fixture.start_with_pin(1, snapshot, "allow_30m", Some(pins[0]));
            let reply = fixture.finish(started).await;
            assert_eq!(reply["outcome"], "ok", "the original claim is still usable");
            let close = json!({"browser":"user","action":"close"});
            let started = fixture.start_with_pin(1, close, "deny", Some(&versioned));
            assert_eq!(fixture.finish(started).await["outcome"], "closed");
        } else {
            assert!(
                reply
                    == json!({"browser":"user","outcome":"ok","tab":tab,"input_dispatched":false}),
                "return acknowledgement must not include any other fields"
            );
            assert_eq!(release_dispatches(&fixture), 1);
        }
        let (reply, _) = fixture.call(1, status.clone(), "deny").await;
        assert_eq!(reply["outcome"], "ok", "status after return or close");
        assert_eq!(reply["tabs"], json!([]));
        let fake = fixture.state.lock().unwrap();
        assert!(!fake.tabs[&tab].group, "returned tab stays open");
        assert!(fake.inputs.is_empty());
    }
}

#[tokio::test]
async fn release_uncertainty_never_leaves_a_live_target_snapshot_or_retries() {
    for script in [
        Script {
            refusal: Some("tab_release_unconfirmed"),
            ..Script::default()
        },
        Script {
            wrong_handle: true,
            ..Script::default()
        },
        Script {
            wrong_epoch: true,
            ..Script::default()
        },
    ] {
        let extension_refusal = script.refusal.is_some();
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        let sibling = sibling_snapshot(&fixture).await;
        fixture.state.lock().unwrap().release = script;
        let (reply, _) = fixture.call(1, args(&tab), "deny").await;
        assert_eq!(reply["reason"], "tab_release_unconfirmed");
        assert_eq!(reply["effect_status"], "effect_indeterminate");
        assert_eq!(reply["input_dispatched"], false);
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(remedy.contains("status") && !remedy.contains("retry"));
        if extension_refusal {
            assert_eq!(remedy, REMEDY);
        }
        assert!(!fixture
            .planes
            .user_browser
            .target()
            .state_for_test()
            .snapshots_for_test()
            .contains_key(snapshot["snapshot_id"].as_str().unwrap()));
        assert_no_local_claim(&fixture, &tab, 1).await;
        assert_sibling_actionable(&fixture, &sibling).await;
    }
}

#[tokio::test]
async fn release_cancellation_divides_at_dispatch_not_attach() {
    for dispatched in [false, true] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        let sibling = sibling_snapshot(&fixture).await;
        {
            let mut state = fixture.state.lock().unwrap();
            state.release.wait_at_attach = !dispatched;
            state.hang_action = dispatched.then_some("release_tab");
        }
        let started = fixture.start(1, args(&tab), "deny");
        until(|| {
            if dispatched {
                release_dispatches(&fixture) == 1
            } else {
                fixture.state.lock().unwrap().release.attaches == 1
            }
        })
        .await;
        fixture
            .planes
            .test_cancellations()
            .get((1, 1, started.corr))
            .unwrap()
            .cancel();
        let reply = fixture.finish(started).await;
        assert_eq!(reply["outcome"], "cancelled");
        assert_eq!(reply["input_dispatched"], false);
        if dispatched {
            assert_eq!(reply["effect_status"], "effect_indeterminate");
            assert_no_local_claim(&fixture, &tab, 1).await;
            assert!(!fixture
                .planes
                .user_browser
                .target()
                .state_for_test()
                .snapshots_for_test()
                .contains_key(snapshot["snapshot_id"].as_str().unwrap()));
        } else {
            assert!(reply.get("effect_status").is_none());
            assert_eq!(release_dispatches(&fixture), 0);
            let (next, _) = fixture
                .call(
                    1,
                    click(&tab, &snapshot, &reference(&snapshot, "Go")),
                    "allow_30m",
                )
                .await;
            assert_eq!(next["outcome"], "ok");
        }
        assert_sibling_actionable(&fixture, &sibling).await;
    }
}

#[tokio::test]
async fn a_full_activity_disk_does_not_change_the_release_reply() {
    struct Full;
    impl std::io::Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let fixture = Fixture::with_log(cerebellum_core::activity::ActivityLog::with_test_writer(
        Full,
    ));
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert!(fixture.planes.test_activity().flush(Duration::from_secs(2)));
    let (reply, _) = fixture.call(1, args(&tab), "deny").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(reply["input_dispatched"], false);
    assert_eq!(release_dispatches(&fixture), 1);
    assert_no_local_claim(&fixture, &tab, 1).await;
    assert!(fixture.planes.test_activity().flush(Duration::from_secs(2)));
    assert_eq!(
        fixture.planes.test_activity().trouble(),
        Some(cerebellum_core::activity::Trouble::WriteFailed(
            std::io::ErrorKind::StorageFull
        ))
    );
}

#[tokio::test]
async fn page_read_and_click_finish_while_the_activity_writer_is_stuck() {
    struct Stuck {
        entered: Option<std::sync::mpsc::Sender<()>>,
        release: std::sync::mpsc::Receiver<()>,
    }
    impl std::io::Write for Stuck {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if let Some(entered) = self.entered.take() {
                let _ = entered.send(());
                let _ = self.release.recv_timeout(Duration::from_secs(10));
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let (entered, waiting) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    let fixture = Fixture::with_log(cerebellum_core::activity::ActivityLog::with_test_writer(
        Stuck {
            entered: Some(entered),
            release: held,
        },
    ));
    let tab = fixture.claim(1).await;
    waiting
        .recv_timeout(Duration::from_secs(2))
        .expect("writer started");
    let elapsed = std::time::Instant::now();
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    let (reply, _) = fixture
        .call(
            1,
            click(&tab, &snapshot, &reference(&snapshot, "Go")),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(elapsed.elapsed() < Duration::from_secs(3));
    release.send(()).unwrap();
    assert!(fixture.planes.test_activity().flush(Duration::from_secs(2)));
}

#[tokio::test]
async fn release_expiry_only_invalidates_the_original_enqueued_claim() {
    for (dispatched, replaced) in [(false, false), (true, false), (true, true)] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        let id = snapshot["snapshot_id"].as_str().unwrap();
        {
            let mut state = fixture.state.lock().unwrap();
            state.release.wait_at_attach = !dispatched;
            state.hang_action = dispatched.then_some("release_tab");
        }
        let corr = fixture.corr.fetch_add(1, Ordering::Relaxed);
        let frame = tool_frame(1, corr, args(&tab));
        let _registration = fixture.planes.test_cancellations().register((1, 1, corr));
        let (writer, replies) = mpsc::channel(16);
        let planes = fixture.planes.clone();
        let arrival = crate::browser_queue::arrive(&frame, &planes);
        tokio::time::pause();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let task = tokio::spawn(async move {
            crate::call_context::CALL_DEADLINE
                .scope(
                    deadline,
                    crate::browser_queue::scope(
                        arrival,
                        crate::handle_route_request(frame, &writer, &planes),
                    ),
                )
                .await
                .unwrap();
        });
        for _ in 0..100 {
            if fixture.state.lock().unwrap().release.attaches == 1
                && (!dispatched || release_dispatches(&fixture) == 1)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(fixture.state.lock().unwrap().release.attaches, 1);
        assert_eq!(release_dispatches(&fixture), usize::from(dispatched));
        if replaced {
            let target = fixture.planes.user_browser.target();
            target.replace_claim_for_test(&tab);
        }
        let reply = clocked_reply(
            Started {
                corr,
                replies,
                task,
            },
            4,
        )
        .await;
        tokio::time::resume();
        assert_eq!(reply["outcome"], "action_deadline_exceeded");
        assert_eq!(reply["detail"]["dispatched"], dispatched);
        assert!(reply.get("input_dispatched").is_none());
        let state = fixture.planes.user_browser.target().state_for_test();
        assert_eq!(
            state.claims_for_test().contains_key(&tab),
            !dispatched || replaced
        );
        assert_eq!(
            state.snapshots_for_test().contains_key(id),
            !dispatched || replaced
        );
        assert_eq!(release_dispatches(&fixture), usize::from(dispatched));
    }
}

#[tokio::test]
async fn arbiter_uses_writer_handoff_not_the_journal_to_classify_release_deadlines() {
    for dispatched in [false, true] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        {
            let mut state = fixture.state.lock().unwrap();
            state.release.wait_at_attach = !dispatched;
            state.hang_action = dispatched.then_some("release_tab");
        }
        tokio::time::pause();
        let reply = clocked_reply(
            fixture.start_arbitrated_with_limit(args(&tab), Duration::from_secs(2)),
            5,
        )
        .await;
        tokio::time::resume();
        assert_eq!(fixture.state.lock().unwrap().release.attaches, 1);
        assert_eq!(release_dispatches(&fixture), usize::from(dispatched));
        assert!(reply.get("input_dispatched").is_none());
        assert_eq!(reply["detail"]["dispatched"], dispatched);
        if dispatched {
            assert_eq!(reply["outcome"], "dispatch_outcome_unknown");
            assert_eq!(reply["effect_status"], "effect_indeterminate");
            assert!(reply["remedy"].as_str().unwrap().contains("status"));
            assert_no_local_claim(&fixture, &tab, 1).await;
        } else {
            assert_eq!(reply["outcome"], "action_deadline_exceeded");
            let (next, _) = fixture
                .call(
                    1,
                    click(&tab, &snapshot, &reference(&snapshot, "Go")),
                    "allow_30m",
                )
                .await;
            assert_eq!(next["outcome"], "ok");
        }
    }
}

#[tokio::test]
async fn close_and_goodbye_release_without_closing_any_person_tab() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (reply, _) = fixture
        .call(1, json!({"browser":"user","action":"close"}), "allow_30m")
        .await;
    assert_eq!(reply["outcome"], "closed");
    assert!(fixture
        .planes
        .user_browser
        .target()
        .state_for_test()
        .claims_for_test()
        .is_empty());
    assert_eq!(fixture.state.lock().unwrap().tabs.len(), 2);
    assert!(fixture.state.lock().unwrap().tabs.contains_key("outside"));
    assert!(!fixture.state.lock().unwrap().tabs[&tab].group);
    let (opened, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"open_tab"}),
            "allow_30m",
        )
        .await;
    let route = Route {
        channel: 1,
        epoch: 1,
    };
    fixture
        .planes
        .user_browser
        .goodbye(route, ClaimRelease::RouteClosed);
    assert!(fixture
        .planes
        .user_browser
        .target()
        .state_for_test()
        .claims_for_test()
        .is_empty());
    assert!(fixture
        .state
        .lock()
        .unwrap()
        .tabs
        .contains_key(opened["tab"].as_str().unwrap()));
}
