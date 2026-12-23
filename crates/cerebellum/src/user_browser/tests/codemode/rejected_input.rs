//! Chrome can answer an input command with an error although the page already
//! got the input, for example when the tab closes at that moment. Such a call
//! may have worked, so nothing about it may invite a repeat.

use super::*;

const DETACHED: &str = "The debugger was detached from the tab";

fn sent(fixture: &Fixture, method: &str) -> usize {
    fixture
        .state
        .lock()
        .unwrap()
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .filter(|command| command["method"] == method)
        .count()
}

/// The reply to an action that may have worked.
fn assert_unconfirmed(reply: &Value) {
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["input_dispatched"], true, "{reply}");
    let said = serde_json::from_slice::<Value>(&crate::tool_result::encode(reply.clone()).unwrap())
        .unwrap()["content"]
        .to_string();
    assert!(!said.contains("try again"), "{said}");
    assert!(said.contains("repeat"), "{said}");
}

#[tokio::test]
async fn a_press_answered_with_an_error_is_never_repeated() {
    let fixture = granted_fixture();
    let tab = fixture.claim(1).await;
    bind_run(&fixture, false).await;
    let read = fixture
        .finish(start_run(&fixture, snapshot_args(&tab), None))
        .await;
    let args = click(&tab, structured(&read), &reference(structured(&read), "Go"));
    fixture.state.lock().unwrap().fail_method =
        Some(("Input.dispatchMouseEvent", -32000, DETACHED.into()));
    let press = || fixture.finish(start_run(&fixture, args.clone(), Some("order")));
    let first = press().await;
    let reply = structured(&first);
    assert_unconfirmed(reply);
    assert_eq!(reply["reason"], "cdp_error", "{reply}");
    assert_eq!(reply["detail"]["method"], "Input.dispatchMouseEvent");

    // The log of actions says the same.
    let journal = fixture.planes.browser.journal_export_for_test().await;
    let logged = journal
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|row| row["detail"].clone())
        .rfind(|detail| {
            detail["action"] == "click"
                && !matches!(
                    detail["outcome"].as_str(),
                    Some("dispatch_committed" | "read_committed")
                )
        })
        .unwrap();
    assert_eq!(logged["outcome"], "outcome_unknown", "{logged}");
    assert_eq!(logged["input_dispatched"], true, "{logged}");

    // The same call again, after its reply was lost, presses nothing.
    let presses = sent(&fixture, "Input.dispatchMouseEvent");
    assert_eq!(press().await, first);
    assert_eq!(sent(&fixture, "Input.dispatchMouseEvent"), presses);
}

#[tokio::test]
async fn an_unreadable_reply_to_a_click_is_no_proof_that_nothing_was_sent() {
    // Results of another type, too few and too many of them.
    for results in [
        json!("lost"),
        json!([]),
        json!(vec![json!({"result":{}}); 9]),
    ] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        let (read, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        fixture.state.lock().unwrap().input_results = Some(results.clone());
        let args = click(&tab, &read, &reference(&read, "Go"));
        let (reply, _) = fixture.call(1, args, "allow_30m").await;
        assert_eq!(reply["reason"], "protocol_error", "{results}: {reply}");
        assert_unconfirmed(&reply);
    }
}

#[tokio::test]
async fn only_an_error_about_a_missing_node_proves_that_giving_focus_did_nothing() {
    for (message, outcome, dispatched) in [
        ("No node with given id found", "refused", false),
        (DETACHED, "outcome_unknown", true),
    ] {
        let fixture = Fixture::new();
        fixture.state.lock().unwrap().top_level_only = true;
        let tab = fixture.claim(1).await;
        let (read, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        fixture.state.lock().unwrap().fail_method = Some(("DOM.focus", -32000, message.into()));
        let args = json!({"browser":"user","action":"type","tab":tab,
            "ref":reference(&read, "Message"),"text":"desk"});
        let (reply, _) = fixture.call(1, args, "allow_30m").await;
        assert_eq!(reply["detail"]["method"], "DOM.focus", "{reply}");
        assert_eq!(reply["outcome"], outcome, "{reply}");
        assert_eq!(reply["input_dispatched"], dispatched, "{reply}");
    }
}
