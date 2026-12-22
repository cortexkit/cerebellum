//! A codemode run reaches the person's Chrome through the Automations service,
//! but its tabs belong to the head session. When that service restarts, the
//! daemon ends all of its routes at once; the head's tabs must not go with them.

use super::*;

const HEAD_REF: &str = "direct-head";

/// Close every route in `channels` in one burst, as the daemon does when the
/// process holding them disconnects.
async fn close_all(
    fixture: &Fixture,
    writer: &mpsc::Sender<Frame>,
    channels: impl IntoIterator<Item = u16>,
) {
    for channel in channels {
        let close = Frame::build(
            FrameType::Goodbye,
            crate::control_flags(),
            channel,
            1,
            0,
            vec![],
        )
        .unwrap();
        // The frame loop's own handler: the test wrapper also waits for the
        // call journal after each frame, which would space the burst out.
        crate::handle_frame(close, writer, &fixture.planes)
            .await
            .unwrap();
    }
}

/// Answer the question a closed head route raises about its session's scope.
async fn answer_scope(
    fixture: &Fixture,
    writer: &mpsc::Sender<Frame>,
    replies: &mut mpsc::Receiver<Frame>,
    status: &str,
    scope_epoch: u64,
) {
    let question = tokio::time::timeout(HANG_GUARD, replies.recv())
        .await
        .unwrap()
        .unwrap();
    let body: Value = serde_json::from_slice(&question.body).unwrap();
    assert_eq!(body["op"], "scope.describe");
    assert_eq!(body["ref"], HEAD_REF);
    let answer = Frame::build(
        FrameType::Response,
        crate::control_flags(),
        0,
        0,
        question.header.corr,
        serde_json::to_vec(&json!({"op":"scope.describe","status":status,
            "scope_epoch":scope_epoch,"daemon_incarnation":"test",
            "owner_synced":true,"owner_configured":true}))
        .unwrap(),
    )
    .unwrap();
    crate::handle_frame_for_test(answer, writer, &fixture.planes)
        .await
        .unwrap();
}

async fn run(fixture: &Fixture, args: Value) -> Value {
    let reply = fixture.finish(start_run(fixture, args, None)).await;
    structured(&reply).clone()
}

/// A program claims the tab the person handed over and opens one of its own.
async fn program_takes_two_tabs(fixture: &Fixture) -> [String; 2] {
    let mut tabs = Vec::new();
    for args in [
        json!({"browser":"user","action":"claim_tab","tab":"handed"}),
        json!({"browser":"user","action":"open_tab","url":"https://example.com/start"}),
    ] {
        let reply = run(fixture, args).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        tabs.push(reply["tab"].as_str().unwrap().to_owned());
    }
    tabs.try_into().unwrap()
}

async fn program_reads(fixture: &Fixture, tabs: &[String]) {
    for tab in tabs {
        let reply = run(fixture, snapshot_args(tab)).await;
        assert_eq!(reply["outcome"], "ok", "{tab}: {reply}");
    }
}

fn claimed(fixture: &Fixture, tabs: &[String]) -> bool {
    let state = fixture.planes.user_browser.target().state();
    tabs.iter().all(|tab| state.claims.contains_key(tab))
}

#[tokio::test]
async fn a_carrier_restart_keeps_the_tabs_of_a_head_with_an_open_route() {
    let fixture = granted_fixture();
    bind_direct_head(&fixture, 20).await;
    bind_run_under(&fixture, false, HEAD_REF, 1).await;
    let tabs = program_takes_two_tabs(&fixture).await;
    goodbye(&fixture, RUN).await;
    bind_run_under(&fixture, false, HEAD_REF, 1).await;
    program_reads(&fixture, &tabs).await;
}

#[tokio::test]
async fn a_carrier_restart_keeps_the_tabs_of_a_head_without_an_open_route() {
    for closing in [[RUN, 20], [20, RUN]] {
        let fixture = granted_fixture();
        bind_direct_head(&fixture, 20).await;
        bind_run_under(&fixture, false, HEAD_REF, 1).await;
        let tabs = program_takes_two_tabs(&fixture).await;
        let (writer, mut replies) = mpsc::channel(8);
        close_all(&fixture, &writer, closing).await;
        answer_scope(&fixture, &writer, &mut replies, "live", 1).await;
        // The head comes back on a new route only after the restart.
        bind_direct_head(&fixture, 21).await;
        bind_run_under(&fixture, false, HEAD_REF, 1).await;
        program_reads(&fixture, &tabs).await;
        assert!(claimed(&fixture, &tabs));
    }
}

#[tokio::test]
async fn a_carrier_restart_keeps_the_tabs_of_a_head_that_moved_to_a_newer_epoch() {
    for bind_before_answer in [true, false] {
        let fixture = granted_fixture();
        bind_direct_head(&fixture, 20).await;
        bind_run_under(&fixture, false, HEAD_REF, 1).await;
        let tabs = program_takes_two_tabs(&fixture).await;
        let (writer, mut replies) = mpsc::channel(8);
        close_all(&fixture, &writer, [RUN, 20]).await;
        if bind_before_answer {
            bind_direct_head_scope(&fixture, 21, HEAD_REF, 2).await;
        }
        answer_scope(&fixture, &writer, &mut replies, "live", 2).await;
        if !bind_before_answer {
            bind_direct_head_scope(&fixture, 21, HEAD_REF, 2).await;
        }
        bind_run_under(&fixture, false, HEAD_REF, 2).await;
        program_reads(&fixture, &tabs).await;
    }
}

#[tokio::test]
async fn a_head_that_ends_while_its_carrier_restarts_releases_its_tabs() {
    let fixture = granted_fixture();
    bind_direct_head(&fixture, 20).await;
    bind_run_under(&fixture, false, HEAD_REF, 1).await;
    let tabs = program_takes_two_tabs(&fixture).await;
    let (writer, mut replies) = mpsc::channel(8);
    close_all(&fixture, &writer, [RUN, 20]).await;
    answer_scope(&fixture, &writer, &mut replies, "ended", 1).await;
    until_frozen(|| {
        let state = fixture.planes.user_browser.target().state();
        tabs.iter().all(|tab| !state.claims.contains_key(tab))
    })
    .await;
}

#[tokio::test]
async fn a_carrier_restart_gives_another_session_none_of_the_heads_tabs() {
    let fixture = granted_fixture();
    bind_direct_head(&fixture, 20).await;
    bind_run_under(&fixture, false, HEAD_REF, 1).await;
    let tabs = program_takes_two_tabs(&fixture).await;
    let (writer, mut replies) = mpsc::channel(8);
    close_all(&fixture, &writer, [RUN, 20]).await;
    answer_scope(&fixture, &writer, &mut replies, "live", 1).await;
    bind_direct_head_scope(&fixture, 22, "other-head", 1).await;
    bind_run_under(&fixture, false, "other-head", 1).await;
    for tab in &tabs {
        let reply = run(&fixture, snapshot_args(tab)).await;
        assert_eq!(reply["reason"], "tab_not_claimed_by_route", "{reply}");
        let claim = json!({"browser":"user","action":"claim_tab","tab":tab});
        let reply = run(&fixture, claim).await;
        assert_eq!(reply["reason"], "tab_already_claimed", "{reply}");
    }
    let status = run(&fixture, json!({"browser":"user","action":"status"})).await;
    assert_eq!(status["tabs"], json!([]), "{status}");
    assert!(claimed(&fixture, &tabs));
}

/// The daemon ends all routes of a stopped service in one burst. The bridge's
/// queue to the extension is short, and a full queue ends the connection.
#[tokio::test]
async fn many_carrier_routes_closing_at_once_keep_the_extension_connected() {
    let fixture = granted_fixture();
    bind_direct_head(&fixture, 20).await;
    bind_run_under(&fixture, false, HEAD_REF, 1).await;
    let tabs = program_takes_two_tabs(&fixture).await;
    let run_facts = fixture.planes.routes.get(RUN, 1).unwrap();
    let burst = 100..164;
    for channel in burst.clone() {
        fixture.planes.routes.insert(channel, 1, run_facts.clone());
    }
    let (writer, _replies) = mpsc::channel(8);
    close_all(&fixture, &writer, burst.chain([RUN])).await;
    assert!(fixture
        .planes
        .user_browser
        .connection_is_live(fixture.epoch));
    bind_run_under(&fixture, false, HEAD_REF, 1).await;
    program_reads(&fixture, &tabs).await;
}

#[tokio::test]
async fn a_carrier_that_stops_during_a_call_keeps_the_heads_tabs() {
    let fixture = granted_fixture();
    bind_direct_head(&fixture, 20).await;
    bind_run_under(&fixture, false, HEAD_REF, 1).await;
    let tabs = program_takes_two_tabs(&fixture).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.plan_count = 0;
        state.hang_action = Some("cdp");
    }
    let mut stopped = start_run(&fixture, snapshot_args(&tabs[1]), None);
    until(|| fixture.state.lock().unwrap().plan_count == 1).await;
    let (writer, mut replies) = mpsc::channel(8);
    // The head's route closes first, so the run's head can no longer be
    // resolved when the run's own route closes.
    close_all(&fixture, &writer, [20, RUN]).await;
    tokio::time::timeout(HANG_GUARD, &mut stopped.task)
        .await
        .unwrap()
        .unwrap();
    fixture.state.lock().unwrap().hang_action = None;
    answer_scope(&fixture, &writer, &mut replies, "live", 1).await;
    bind_direct_head(&fixture, 21).await;
    bind_run_under(&fixture, false, HEAD_REF, 1).await;
    program_reads(&fixture, &tabs).await;
}

/// A program that names a tab whose handle has expired learns how to go on.
#[tokio::test]
async fn an_unknown_handle_names_the_way_back_to_the_tab() {
    let fixture = granted_fixture();
    bind_run(&fixture, false).await;
    let claim = json!({"browser":"user","action":"claim_tab","tab":"expired"});
    let reply = run(&fixture, claim).await;
    assert_eq!(reply["outcome"], "refused", "{reply}");
    assert_eq!(reply["reason"], "unknown_tab", "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    for step in ["may still be open", "Call status", "claim_tab", "open_tab"] {
        assert!(remedy.contains(step), "{step}: {remedy}");
    }
}

/// Health says when and why a Goodbye last cost an agent its tabs, and stays
/// silent about routes that held none.
#[cfg(unix)]
#[tokio::test]
async fn health_counts_only_the_goodbyes_that_released_a_claim() {
    use crate::user_browser_bridge::{ConnectionGauges, MessageBody};
    let gauges: &'static ConnectionGauges = Box::leak(Box::new(ConnectionGauges::new()));
    let read = || {
        let mut metrics = serde_json::Map::new();
        gauges.insert_into(&mut metrics);
        Value::Object(metrics)
    };
    let bridge = UserBrowserBridge::with_gauges_for_test(gauges);
    let (epoch, mut outgoing) = bridge.connect_for_policy_test();
    bridge.target().synchronize(epoch);
    let idle = Route {
        channel: 2,
        epoch: 1,
    };
    for (route, claims) in [(HEAD, true), (idle, false)] {
        let calling = bridge.clone();
        let status = json!({"version":2,"action":"status"});
        let call = tokio::spawn(async move {
            calling
                .invoke(route, status, crate::CancelHandle::pending())
                .await
        });
        // The first call's own Cancel may still be queued before this Attach.
        while !matches!(
            outgoing.recv().await.unwrap().body,
            MessageBody::Attach { .. }
        ) {}
        if claims {
            let claim = Arc::new(route);
            bridge.target().state().claims.insert("tab".into(), claim);
        }
        bridge.goodbye(route, ClaimRelease::SessionEnded);
        let goodbye = outgoing.recv().await.unwrap();
        assert_eq!(goodbye.body, MessageBody::Goodbye { route });
        call.abort();
        let health = read();
        assert_eq!(health["userBrowserClaimReleases"], 1, "{health}");
        assert_eq!(health["userBrowserLastClaimReleaseReason"], "session_ended");
        assert!(health["userBrowserClaimReleasedAtMs"].is_u64());
    }
}
