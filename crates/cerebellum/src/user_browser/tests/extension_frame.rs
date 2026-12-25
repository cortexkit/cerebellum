//! `navigate` gets out of a page that another extension has a frame in, and
//! nothing else does.

use super::*;

const FRAME_REMEDY: &str = "Another extension has a frame open in this page. Load the page again with navigate, which loses what's typed into it.";

/// What the extension answers to any plan in such a page.
fn foreign_frame(fixture: &Fixture, counters: bool) {
    let mut state = fixture.state.lock().unwrap();
    let mut refusal = json!({"reason":"debugger_busy","attach_failure":"rejection","attach_reason":"extension_frame","remedy":FRAME_REMEDY});
    if counters {
        refusal["page_counters"] = json!({"interaction_epoch":state.tabs["handed"].interaction,"observer_continuity":state.observer_continuity});
    }
    state.refusals.insert("Page.getFrameTree", refusal);
}

fn navigate_args(tab: &str) -> Value {
    json!({
        "browser":"user","action":"navigate","tab":tab,"url":"https://example.com/next",
        "intent":"open the page","severity":{"tier":1,"credential":false,"financial":false}
    })
}

fn navigations(fixture: &Fixture) -> Vec<Value> {
    sent(fixture, "cdp")
        .into_iter()
        .filter(|plan| plan["commands"][0]["method"] == "Page.navigate")
        .collect()
}

#[tokio::test]
async fn navigate_leaves_the_page_with_the_counters_of_its_first_read() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    foreign_frame(&fixture, true);
    let (reply, cards) = fixture.call(1, navigate_args(&tab), "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(cards.len(), 1, "the site is asked about as always");
    let plans = navigations(&fixture);
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0]["leave_extension_frame"], true, "{}", plans[0]);
    assert_eq!(plans[0]["interaction_epoch"], 1, "{}", plans[0]);
    assert_eq!(plans[0]["observer_continuity"], 0, "{}", plans[0]);
    assert!(plans[0].get("navigation_guard").is_some());
    assert_eq!(
        fixture.state.lock().unwrap().tabs[&tab].url,
        "https://example.com/next"
    );
    // An ordinary navigation says nothing about leaving a page.
    let (reply, _) = fixture.call(1, navigate_args(&tab), "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(navigations(&fixture)[1]
        .get("leave_extension_frame")
        .is_none());
}

#[tokio::test]
async fn the_page_stays_if_the_person_says_no_or_uses_it_while_being_asked() {
    for denied in [true, false] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        foreign_frame(&fixture, true);
        fixture.state.lock().unwrap().human_during_card = !denied;
        let (reply, cards) = fixture
            .call(
                1,
                navigate_args(&tab),
                if denied { "deny" } else { "allow_30m" },
            )
            .await;
        assert_eq!(cards.len(), 1);
        assert_ne!(reply["outcome"], "ok", "{reply}");
        assert_eq!(navigations(&fixture).len(), usize::from(!denied), "{reply}");
        assert_eq!(
            fixture.state.lock().unwrap().tabs[&tab].url,
            "https://example.com/"
        );
    }
}

#[tokio::test]
async fn no_other_action_leaves_the_page() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (page, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    foreign_frame(&fixture, true);
    for args in [
        snapshot_args(&tab),
        json!({"browser":"user","action":"screenshot","tab":tab}),
        click(&tab, &page, &reference(&page, "Go")),
        page_scroll(&tab, "down"),
        json!({"browser":"user","action":"type","tab":tab,"snapshot_id":page["snapshot_id"],"ref":reference(&page,"Message"),
            "text":"hello"}),
    ] {
        let (reply, _) = fixture.call(1, args.clone(), "allow_30m").await;
        assert_eq!(reply["reason"], "debugger_busy", "{args}: {reply}");
        assert_eq!(reply["remedy"], FRAME_REMEDY, "{reply}");
    }
    assert!(fixture
        .state
        .lock()
        .unwrap()
        .commands
        .iter()
        .all(|plan| plan.get("leave_extension_frame").is_none()));
}

#[tokio::test]
async fn an_extension_that_cannot_leave_a_page_is_answered_as_before() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    foreign_frame(&fixture, false);
    fixture.state.lock().unwrap().extension_revision = Some(Some(42));
    let (reply, cards) = fixture.call(1, navigate_args(&tab), "allow_30m").await;
    assert_eq!(reply["reason"], "debugger_busy", "{reply}");
    assert!(cards.is_empty());
    assert!(navigations(&fixture).is_empty());
    // Even with counters in the refusal, the plan that leaves the page is
    // cancelled when an extension of revision 42 answers its Attach.
    foreign_frame(&fixture, true);
    let (reply, _) = fixture.call(1, navigate_args(&tab), "allow_30m").await;
    assert_outdated(&reply, json!(42));
    assert_eq!(reply["detail"]["required_revision"], 43, "{reply}");
    assert!(navigations(&fixture).is_empty());
}

#[tokio::test]
async fn an_emptied_tab_is_named_so_and_the_next_navigate_works_in_it() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    foreign_frame(&fixture, true);
    fixture.state.lock().unwrap().refusals.insert(
        "Page.navigate",
        json!({"reason":"debugger_busy","attach_failure":"rejection","attach_reason":"restricted_page",
            "remedy":"The debugger couldn't connect to this tab.","page_left":true}),
    );
    let (reply, _) = fixture.call(1, navigate_args(&tab), "allow_30m").await;
    assert_eq!(reply["reason"], "debugger_busy", "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(
        remedy.starts_with("The debugger couldn't connect to this tab. This call had to leave the page that was open, so the tab is empty now"),
        "{remedy}"
    );
    assert!(remedy.contains("Call navigate again"), "{remedy}");
    {
        let mut state = fixture.state.lock().unwrap();
        state.refusals.clear();
        state.observer_missing_on_blank = true;
        let tab = state.tabs.get_mut(&tab).unwrap();
        tab.url = "about:blank".into();
        tab.loader += 1;
    }
    let (reply, _) = fixture.call(1, navigate_args(&tab), "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

#[tokio::test]
async fn a_frame_that_opens_while_the_person_is_asked_is_left_too() {
    for used in [false, true] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        fixture.state.lock().unwrap().consent_delay = Duration::from_millis(200);
        let started = fixture.start(1, navigate_args(&tab), "allow_30m");
        until(|| !fixture.site.cards.lock().unwrap().is_empty()).await;
        if used {
            fixture
                .state
                .lock()
                .unwrap()
                .tabs
                .get_mut(&tab)
                .unwrap()
                .interaction += 1;
        }
        foreign_frame(&fixture, true);
        let reply = fixture.finish(started).await;
        assert_eq!(reply["outcome"] == "ok", !used, "{reply}");
        assert_eq!(navigations(&fixture).len(), usize::from(!used), "{reply}");
    }
}
