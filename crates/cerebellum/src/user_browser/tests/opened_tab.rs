//! Every failed `open_tab` whose tab stays open says so.

use super::*;

const PAGE: &str = "https://example.com/start";
const MAY_BE_OPEN: &str = "This call may already have opened a tab. Call status";
const LEFT_OPEN: &str =
    "The tab that this call opened is still open in Chrome, but you can't use it.";

fn open_args() -> Value {
    json!({"browser":"user","action":"open_tab","url":PAGE})
}

fn still_open(tab: &str) -> String {
    format!("Tab {tab}, which this call opened, is still open and yours. Use navigate in it")
}

/// The one tab the call has opened.
fn opened(fixture: &Fixture) -> String {
    let state = fixture.state.lock().unwrap();
    let mut tabs = state.tabs.keys().filter(|tab| tab.starts_with("opened"));
    let tab = tabs.next().expect("a tab was opened").clone();
    assert!(tabs.next().is_none());
    tab
}

#[tokio::test]
async fn a_refused_first_page_names_the_open_tab_and_says_that_it_is_open() {
    for landing in [true, false] {
        let fixture = Fixture::new();
        read_tool_result_v1(&fixture);
        {
            let mut state = fixture.state.lock().unwrap();
            if landing {
                state.redirect = Some("https://ungranted.example/private".into());
            } else {
                state.refusals.insert(
                    "Page.navigate",
                    json!({"reason":"navigation_blocked","origin":"https://accounts.google.com","approval":"load","navigation_dispatched":true}),
                );
            }
        }
        let (reply, _) = fixture.call(1, open_args(), "allow_30m").await;
        let tab = opened(&fixture);
        let fields = &reply["structuredContent"];
        assert_eq!(fields["outcome"], "refused", "{reply}");
        assert_eq!(fields["tab"], json!(tab), "{reply}");
        let text = content_text(&reply);
        assert!(text.contains(&still_open(&tab)), "{text}");
        assert!(
            text.contains("open_grant"),
            "the first advice stays: {text}"
        );
        crate::browser::validate_user_browser_result("open_tab", fields).unwrap();
        // The handle works for the retry.
        {
            let mut state = fixture.state.lock().unwrap();
            state.redirect = None;
            state.refusals.clear();
        }
        let (retried, _) = fixture
            .call(
                1,
                json!({"browser":"user","action":"navigate","tab":tab,"url":PAGE,"intent":"open the page",
                    "severity":{"tier":1,"credential":false,"financial":false}}),
                "allow_30m",
            )
            .await;
        assert_eq!(retried["structuredContent"]["outcome"], "ok", "{retried}");
    }
}

#[tokio::test]
async fn a_call_stopped_after_the_tab_opened_names_it() {
    for cancelled in [false, true] {
        // The first read of the blank tab, and the navigation itself.
        for plan in [1, 3] {
            let fixture = Fixture::new();
            {
                let mut state = fixture.state.lock().unwrap();
                state.stop_after_plan = Some(plan);
                state.cancel_on_stop = cancelled;
            }
            tokio::time::pause();
            let reply = clocked_reply(fixture.start_arbitrated(open_args()), 8).await;
            tokio::time::resume();
            let tab = opened(&fixture);
            assert_ne!(reply["outcome"], "ok", "{reply}");
            assert_eq!(reply["tab"], json!(tab), "{plan} {cancelled}: {reply}");
            let remedy = reply["remedy"].as_str().unwrap();
            assert!(remedy.contains(&still_open(&tab)), "{remedy}");
            // Opening the tab was an action too, so the first advice stays.
            assert!(remedy.starts_with(UNKNOWN_DISPATCH_REMEDY), "{remedy}");
        }
    }
}

#[tokio::test]
async fn a_call_stopped_while_the_tab_opens_says_that_there_may_be_one() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().hang_action = Some("open_tab");
    let started = fixture.start_arbitrated(open_args());
    until(|| {
        !fixture.state.lock().unwrap().tabs.is_empty() && !sent(&fixture, "open_tab").is_empty()
    })
    .await;
    let terminal = fixture.state.lock().unwrap().terminal.clone().unwrap();
    terminal.stop(crate::TerminalCause::Deadline);
    let reply = fixture.finish(started).await;
    assert!(reply.get("tab").is_none(), "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(remedy.contains(MAY_BE_OPEN), "{reply}");
    // status can't list a tab that arrived too late to be claimed.
    assert!(remedy.contains("may still be open in Chrome"), "{reply}");
}

#[tokio::test]
async fn a_failed_journal_does_not_hide_the_open_tab() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().plan_delay = Duration::from_millis(200);
    let started = fixture.start(1, open_args(), "allow_30m");
    until(|| fixture.state.lock().unwrap().plan_count > 0).await;
    fixture
        .planes
        .browser
        .fail_next_user_journal_commit_for_test()
        .await;
    let reply = fixture.finish(started).await;
    let tab = opened(&fixture);
    assert_eq!(reply["reason"], "journal_unavailable", "{reply}");
    assert_eq!(reply["tab"], json!(tab), "{reply}");
    assert!(
        reply["remedy"]
            .as_str()
            .unwrap()
            .contains(&still_open(&tab)),
        "{reply}"
    );
}

#[tokio::test]
async fn a_tab_nobody_can_use_is_mentioned_without_a_handle_only_if_it_stayed_open() {
    for left_open in [true, false] {
        let fixture = Fixture::new();
        let mut refusal =
            json!({"reason":"extension_error","remedy":"Ask the person to reload it."});
        if left_open {
            refusal["tab_left_open"] = json!(true);
        }
        fixture
            .state
            .lock()
            .unwrap()
            .refusals
            .insert("open_tab", refusal);
        let (reply, _) = fixture.call(1, open_args(), "allow_30m").await;
        assert_eq!(reply["reason"], "extension_error", "{reply}");
        assert!(reply.get("tab").is_none(), "{reply}");
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(remedy.starts_with("Ask the person"), "{remedy}");
        assert_eq!(remedy.contains(LEFT_OPEN), left_open, "{remedy}");
        assert!(!remedy.contains(MAY_BE_OPEN), "{remedy}");
    }
}

#[tokio::test]
async fn a_tab_the_person_took_or_a_denied_site_is_not_called_open() {
    let fixture = Fixture::new();
    fixture
        .state
        .lock()
        .unwrap()
        .refusals
        .insert("Page.navigate", json!({"reason":"tab_not_in_agent_group"}));
    let (taken, _) = fixture.call(1, open_args(), "allow_30m").await;
    assert_eq!(taken["reason"], "tab_not_in_agent_group", "{taken}");
    assert!(!taken.to_string().contains("is still open"), "{taken}");

    let fixture = Fixture::new();
    let (denied, _) = fixture.call(1, open_args(), "deny").await;
    assert_ne!(denied["outcome"], "ok", "{denied}");
    assert!(denied.get("tab").is_none(), "{denied}");
    assert!(!denied.to_string().contains("this call opened"), "{denied}");
}
