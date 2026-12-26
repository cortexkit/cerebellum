use super::*;
use crate::browser_queue::{arrive, enter, scope, take_texts_read, QueueRefusal};

/// Long enough for twenty looks at the state of the browsers.
const WAITING: Duration = Duration::from_secs(1);

#[tokio::test]
async fn a_waiting_call_is_read_once_and_still_notices_that_its_tab_became_busy() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let planes = &fixture.planes;
    let register = |corr| planes.cancellations.register((1, 1, corr));
    // An earlier call of the same conversation keeps the lane.
    let _first = register(900);
    let frame = tool_frame(1, 900, snapshot_args(&tab));
    let lane = scope(arrive(&frame, planes), enter(&frame, planes))
        .await
        .unwrap();
    assert!(lane.is_some());
    tokio::time::pause();

    let mut calls = vec![(901, snapshot_args(&tab))];
    if cfg!(any(not(windows), windows_agent_browser_reviewed)) {
        calls.push((902, json!({"browser":"own","action":"snapshot"})));
    }
    for (corr, args) in calls {
        let _call = register(corr);
        let frame = tool_frame(1, corr, args);
        take_texts_read();
        let arrival = arrive(&frame, planes);
        assert!(arrival.is_some());
        let waiting = scope(arrival, enter(&frame, planes));
        assert!(
            tokio::time::timeout(WAITING, waiting).await.is_err(),
            "call {corr} did not wait"
        );
        assert_eq!(take_texts_read(), 1, "call {corr}");
    }

    let _call = register(903);
    let frame = tool_frame(1, 903, snapshot_args(&tab));
    take_texts_read();
    let mut waiting = Box::pin(scope(arrive(&frame, planes), enter(&frame, planes)));
    assert!(tokio::time::timeout(WAITING, &mut waiting).await.is_err());
    // Mouse input on the tab is never confirmed.
    let args = click(&tab, &json!({"snapshot_id":"s1"}), "e1");
    let budget = crate::budgets::user_browser_call("click", &args).unwrap();
    let route = Route {
        channel: 1,
        epoch: 1,
    };
    let stuck = planes
        .user_browser
        .target()
        .execution(route, "click", &args, budget);
    stuck.begin(true);
    stuck.finish(true, false);
    let entered = tokio::time::timeout(WAITING, waiting)
        .await
        .expect("the busy tab was noticed");
    assert!(matches!(entered, Err(QueueRefusal::TargetBusy { .. })));
    assert_eq!(take_texts_read(), 1);
    drop(lane);
}
