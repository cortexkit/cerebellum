use crate::user_browser_bridge::*;
#[cfg(unix)]
use crate::CancelHandle;
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
use cerebellum_chrome::for_tests::wire_fixture::{launch, next, reply, Fixture, ROUTE};
#[cfg(unix)]
use tokio::sync::mpsc;

#[cfg(unix)]
#[tokio::test]
async fn socket_goodbye_frame_cancels_the_route_and_reports_detachment_without_closing_tabs() {
    let fixture = Fixture::new(true);
    let (mut extension, _) = fixture.connect().await;
    let mut planes = crate::browser_planes(
        Arc::new(cerebellum_core::health::HealthState::default()),
        Some(crate::short_test_browser_config()),
    );
    planes.user_browser = fixture.bridge.clone();
    let task = launch(&fixture.bridge, "click", &CancelHandle::pending());
    let attach = next(&mut extension).await;
    let (writer, _responses) = mpsc::channel(8);
    let frame = subc_protocol::Frame::build(
        subc_protocol::FrameType::Goodbye,
        crate::wire::control_flags(),
        ROUTE.channel,
        ROUTE.epoch,
        0,
        Vec::new(),
    )
    .unwrap();
    crate::handle_frame_for_test(frame, &writer, &planes)
        .await
        .unwrap();
    let first = next(&mut extension).await;
    let second = next(&mut extension).await;
    assert!(matches!(
        (&first.body, &second.body),
        (MessageBody::Goodbye { route: ROUTE }, MessageBody::Cancel)
            | (MessageBody::Cancel, MessageBody::Goodbye { route: ROUTE })
    ));
    reply(
        &mut extension,
        &attach,
        MessageBody::Cancelled {
            input_dispatched: false,
            detached: true,
        },
    )
    .await;
    let result = task.await.unwrap();
    assert_eq!(result.terminal, Terminal::Cancelled);
    assert_eq!(result.input_dispatched, Some(false));
}

/// A production bridge records into the process gauges the health reply
/// reads. Other bridges in this process share those gauges, so the test checks
/// that the connection count grew and that a disconnect was recorded.
#[tokio::test]
async fn the_module_health_reply_carries_the_production_bridge_history() {
    let read = || {
        let crate::ModuleControlResponse::HealthCheck {
            metrics: Some(metrics),
            ..
        } = crate::with_process_gauges(crate::HealthState::default().report())
        else {
            panic!("health reply without metrics")
        };
        metrics
    };
    let before = read()["userBrowserConnections"].as_u64().unwrap();
    let bridge = UserBrowserBridge::new();
    let (epoch, _outgoing) = bridge.connect_for_policy_test();
    bridge.disconnect_for_policy_test(epoch);
    let after = read();
    assert!(after["userBrowserConnections"].as_u64().unwrap() > before);
    assert!(after["userBrowserDisconnects"].as_u64().unwrap() >= 1);
    assert!(after["userBrowserConnectedAtMs"].is_u64());
    assert!(after["userBrowserDisconnectedAtMs"].is_u64());
    assert!(after["userBrowserLastDisconnectReason"].is_string());
}
