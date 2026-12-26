use super::navigation_guard::guard_for;
use super::tab_return::{invoke, read_tab, read_url, wait_for_marker};
use cerebellum::user_browser_bridge::{Reason, Route, Terminal, UserBrowserBridge};
use cerebellum::CancelHandle;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

const ROUTE: Route = Route {
    channel: 1,
    epoch: 1,
};

/// Another extension's frame keeps the debugger out of a page. A read says so
/// and changes nothing; a navigation leaves the page through about:blank.
pub(super) async fn is_left_by_a_navigation_only(
    bridge: &UserBrowserBridge,
    coord: &Path,
    base: &str,
    epoch: u64,
) {
    wait_for_marker(coord, "foreign-frame-installed").await;
    let opened = invoke(
        bridge,
        ROUTE,
        epoch,
        json!({"version":2,"action":"open_tab","url":format!("{base}/form")}),
    )
    .await;
    let tab = opened["tab"].as_str().expect("handle of the form's tab");
    // The refusal of a read, or what came instead of one.
    let refusal = || async {
        let reply = bridge
            .invoke(ROUTE, read_tab(tab), CancelHandle::pending())
            .await;
        // The frame can come at any moment of a read. None of them may cost the connection.
        assert_ne!(
            reply.reason,
            Some(Reason::NotConnected),
            "a frame of another extension ended the connection"
        );
        let reason = reply.extension_reason.as_deref().unwrap_or_default();
        serde_json::from_str::<Value>(reason).map_err(|_| format!("{:?} {reason}", reply.terminal))
    };
    // The page can be read until the other extension has put its frame into it.
    let mut last = String::new();
    let counters = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match refusal().await {
                Ok(refused)
                    if refused["attach_reason"] == "extension_frame"
                        && refused["page_counters"].is_object() =>
                {
                    break refused["page_counters"].clone()
                }
                Ok(refused) => last = refused.to_string(),
                Err(other) => last = other,
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let counters = counters.unwrap_or_else(|_| {
        panic!("Chrome never refused the debugger because of the foreign frame. Last: {last}")
    });
    let again = refusal()
        .await
        .expect("the page and its frame are still there");
    assert_eq!(again["page_counters"], counters, "{again}");

    let left = bridge
        .invoke(
            ROUTE,
            json!({
                "version":2,"action":"cdp","tab":tab,"leave_extension_frame":true,
                "interaction_epoch":counters["interaction_epoch"],"observer_continuity":counters["observer_continuity"],
                "navigation_guard":guard_for(json!([base]), 3000, 500),
                "commands":[{"method":"Page.navigate","params":{"url":format!("{base}/next")}}]
            }),
            CancelHandle::pending(),
        )
        .await;
    assert_eq!(left.terminal, Terminal::Completed, "{left:?}");
    assert_eq!(left.input_dispatched, Some(false), "{left:?}");
    let read = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let read = invoke(bridge, ROUTE, epoch, read_tab(tab)).await;
            if read["observer_available"] == true {
                break read;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the page after the foreign frame never became observable");
    assert_eq!(read_url(&read), format!("{base}/next"));
    // Neither the blank page nor the new one was opened by the person.
    assert_eq!(
        read["interaction_epoch"], counters["interaction_epoch"],
        "{read}"
    );
    println!("a navigation left the page with another extension's frame, and a read did not");
}
