use super::tab_return::{invoke, read_tab, read_url, status_tabs, wait_for_marker};
use cerebellum::user_browser_bridge::{Route, Terminal, UserBrowserBridge};
use cerebellum::CancelHandle;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

const ROUTE: Route = Route {
    channel: 1,
    epoch: 1,
};

fn assert_heading(read: &Value, expected: &str) {
    let nodes = read["results"][2]["result"]["nodes"]
        .as_array()
        .expect("accessibility tree");
    assert!(
        nodes
            .iter()
            .any(|node| node["role"]["value"] == "heading" && node["name"]["value"] == expected),
        "heading {expected:?} missing: {read}"
    );
}

/// Input saved from a read of a page Chrome has thrown away must send nothing.
async fn refuses_saved_input(bridge: &UserBrowserBridge, tab: &str, saved: &Value, when: &str) {
    let command = json!({
        "version":2,"action":"cdp","tab":tab,
        "interaction_epoch":saved["interaction_epoch"],
        "observer_continuity":saved["observer_continuity"],
        "commands":[{"method":"Input.insertText","params":{"text":"stale"}}]
    });
    let reply = bridge.invoke(ROUTE, command, CancelHandle::pending()).await;
    assert_eq!(reply.terminal, Terminal::Refused, "{when}: {reply:?}");
    assert_eq!(reply.input_dispatched, Some(false), "{when}: {reply:?}");
    let refusal: Value =
        serde_json::from_str(reply.extension_reason.as_deref().unwrap_or_default())
            .unwrap_or_else(|_| panic!("{when}: no refusal from the extension: {reply:?}"));
    assert!(
        ["observer_unavailable", "fresh_read_required"]
            .iter()
            .any(|reason| refusal["reason"] == *reason),
        "{when}: {refusal}"
    );
}

/// The page a tab shows after Chrome discarded it: the end of its URL and its
/// heading. The fixture counts each page's loads.
fn loaded_again(case: &str, kind: &str) -> (String, String) {
    match case {
        "redirect" => (format!("/landed/{kind}"), format!("landed {kind} load 1")),
        // The cached answer to the form, which isn't sent again.
        "form" => (format!("/{case}/{kind}"), format!("{case} {kind} load 1")),
        // Chrome's own page, which it shows instead of sending the form again.
        "form-expired" => (
            "chrome-error://chromewebdata/".into(),
            "Confirm Form Resubmission".into(),
        ),
        _ => (format!("/{case}/{kind}"), format!("{case} {kind} load 2")),
    }
}

pub(super) async fn keep_their_handles_and_claims(
    bridge: &UserBrowserBridge,
    coord: &Path,
    base: &str,
    epoch: u64,
) {
    let invoke = |command| invoke(bridge, ROUTE, epoch, command);
    let status = || invoke(json!({"version":2,"action":"status"}));
    for case in ["plain", "redirect", "slow", "form", "form-expired"] {
        let signal = |step| fs::write(coord.join(format!("discard-{case}-{step}")), []).unwrap();
        let wait = |step: &str| {
            let name = format!("discard-{case}-{step}");
            async move { wait_for_marker(coord, &name).await }
        };
        let opened =
            invoke(json!({"version":2,"action":"open_tab","url":format!("{base}/{case}/opened")}))
                .await["tab"]
                .as_str()
                .expect("handle of the opened tab")
                .to_owned();
        signal("opened");
        wait("handed").await;
        let mut others = status_tabs(&status().await);
        assert_eq!(others.remove(&opened), Some((true, false)));
        assert_eq!(others.len(), 1, "expected one handed tab: {others:?}");
        let (handed, flags) = others.pop_first().unwrap();
        assert_eq!(
            flags,
            (false, true),
            "{handed} was not unclaimed and handed"
        );
        invoke(json!({"version":2,"action":"claim_tab","tab":handed})).await;

        let tabs = [("opened", &opened), ("handed", &handed)];
        let mut saved = Vec::new();
        for (kind, tab) in tabs {
            let read = invoke(read_tab(tab)).await;
            assert_heading(&read, &format!("{case} {kind} load 1"));
            assert_eq!(read["observer_available"], true, "{read}");
            saved.push(read);
        }
        signal("claimed");
        wait("discarded").await;

        let kept = BTreeMap::from([
            (opened.clone(), (true, false)),
            (handed.clone(), (true, true)),
        ]);
        assert_eq!(status_tabs(&status().await), kept, "after the discard");
        for ((_, tab), saved) in tabs.iter().zip(&saved) {
            refuses_saved_input(bridge, tab, saved, "before the next read").await;
        }
        for (kind, tab) in tabs {
            let (path, heading) = loaded_again(case, kind);
            // The first read has to show the page, however long it loads. The
            // observer of a page that arrived during that read may follow.
            let mut read = invoke(read_tab(tab)).await;
            assert_heading(&read, &heading);
            assert!(read_url(&read).ends_with(&path), "{read}");
            if case == "form-expired" {
                // Chrome lets no extension observe its error page.
                assert_eq!(read["error_page"], "not_loaded", "{read}");
                continue;
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                while read["observer_available"] != true {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    read = invoke(read_tab(tab)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("no observer in the {case} {kind} page"));
            assert_heading(&read, &heading);
        }
        for ((_, tab), saved) in tabs.iter().zip(&saved) {
            refuses_saved_input(bridge, tab, saved, "after the next read").await;
        }
        assert_eq!(status_tabs(&status().await), kept, "after the read");
        signal("read");
        wait("verified").await;
        println!(
            "Discarded {case} tabs kept their handles, kinds and claims, and were read again."
        );
    }
}
