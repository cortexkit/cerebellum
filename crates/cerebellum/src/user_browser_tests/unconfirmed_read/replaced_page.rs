use super::*;

const NEXT: &str = "https://example.com/next";

/// When Chrome commits the page that the input loads.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Commit {
    /// Before the extension ends the plan, which it then refuses although the
    /// input was sent. This is the usual case: the plan waits for the load.
    DuringThePlan,
    /// After the plan ended, before the first look at the page.
    AfterThePlan,
}

const COMMITS: [Commit; 2] = [Commit::DuringThePlan, Commit::AfterThePlan];

/// Let the click load `url`, whose observer the next `late` document reads
/// don't find. The new page's observer starts a new baseline.
fn replace(fixture: &Fixture, commit: Commit, url: &str, late: usize) {
    let mut state = fixture.state.lock().unwrap();
    match commit {
        Commit::DuringThePlan => {
            state.click_landing = Some(url.into());
            state.after_click.refusal = Some("observer_unavailable");
        }
        Commit::AfterThePlan => state.landing_before_read = Some((1, url.into())),
    }
    state.observer_missing_after_click = late;
    state.after_click.then = Some(Box::new(|state| state.observer_continuity += 1));
}

fn document_reads_since_the_click(fixture: &Fixture) -> usize {
    let plans = sent(fixture, "cdp");
    let clicked = plans
        .iter()
        .rposition(|plan| releases_mouse(plan["commands"].as_array().unwrap()))
        .unwrap();
    plans[clicked + 1..]
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .filter(|step| step["method"] == "Page.getFrameTree")
        .count()
}

fn assert_landed(reply: &Value, case: &str) {
    assert_eq!(reply["outcome"], "ok", "{case}: {reply}");
    assert!(reply.get("reason").is_none(), "{case}: {reply}");
    assert_eq!(reply["input_dispatched"], true, "{case}: {reply}");
    assert_eq!(reply["state_report"], "replacement", "{case}: {reply}");
    assert!(reply["snapshot_id"].is_string(), "{case}: {reply}");
    assert!(
        reply["state_text"]
            .as_str()
            .unwrap()
            .starts_with("Sent; the page changed (see below).\n"),
        "{case}: {reply}"
    );
}

/// The reply that says no more than that the input was sent.
fn assert_unknown_without_page(reply: &Value, case: &str) {
    assert_eq!(reply["outcome"], "outcome_unknown", "{case}: {reply}");
    assert_eq!(reply["reason"], "observer_unavailable", "{case}: {reply}");
    assert_eq!(reply["input_dispatched"], true, "{case}: {reply}");
    assert!(reply.get("snapshot_id").is_none(), "{case}: {reply}");
    assert!(
        reply["state_text"].as_str().unwrap().starts_with(
            "Sent, but not confirmed. Don't repeat the action; read the page again.\n"
        ),
        "{case}: {reply}"
    );
}

#[tokio::test]
async fn a_page_whose_observer_comes_late_is_reported_like_one_that_had_it_at_once() {
    for commit in COMMITS {
        for late in [0, 1, 5] {
            let case = format!("{commit:?}, observer missing for {late} reads");
            let fixture = Fixture::new();
            let (tab, _, request) = ready(&fixture).await;
            replace(&fixture, commit, NEXT, late);
            let (reply, cards) = fixture.call(1, request.clone(), "deny").await;
            assert!(cards.is_empty(), "{case}: {cards:?}");
            assert_landed(&reply, &case);
            assert_eq!(main_captures(&fixture), 1, "{case}");
            assert_only_reads_followed_the_click(&fixture);
            crate::browser::validate_user_browser_result("click", &reply).unwrap();

            // The refs belong to the new page, and the old page's stay refused.
            fixture.state.lock().unwrap().after_click.refusal = None;
            let (stale, _) = fixture.call(1, request, "deny").await;
            assert_eq!(stale["outcome"], "refused", "{case}: {stale}");
            assert_eq!(stale["input_dispatched"], false, "{case}: {stale}");
            let next = click(&tab, &reply, &reference(&reply, "Go"));
            let (clicked, _) = fixture.call(1, next, "deny").await;
            assert_eq!(clicked["outcome"], "ok", "{case}: {clicked}");
        }
    }
}

/// Click with an observer that never comes back, and return the reply and how
/// long after the click it came.
async fn click_without_observer(commit: Commit, replaced: bool) -> (Value, Duration) {
    let fixture = Fixture::new();
    let (_, _, request) = ready(&fixture).await;
    replace(&fixture, commit, NEXT, usize::MAX);
    let clicked_at = Arc::new(Mutex::new(None));
    {
        let clicked_at = Arc::clone(&clicked_at);
        let mut state = fixture.state.lock().unwrap();
        if !replaced {
            state.click_landing = None;
            state.landing_before_read = None;
        }
        state.after_click.then = Some(Box::new(move |_| {
            *clicked_at.lock().unwrap() = Some(tokio::time::Instant::now());
        }));
    }
    tokio::time::pause();
    let reply = clocked_reply(fixture.start_arbitrated(request), 8).await;
    tokio::time::resume();
    let elapsed = clicked_at.lock().unwrap().unwrap().elapsed();
    assert_eq!(main_captures(&fixture), 0);
    assert_only_reads_followed_the_click(&fixture);
    (reply, elapsed)
}

#[tokio::test]
async fn an_observer_that_never_comes_leaves_the_result_unknown() {
    let read = super::super::super::unconfirmed_read::LIMIT;
    let clock_step = Duration::from_millis(200);
    for commit in COMMITS {
        let case = format!("{commit:?}");
        let (same, elapsed) = click_without_observer(commit, false).await;
        assert_unknown_without_page(&same, &case);
        // The page is still the one that was clicked: the look for another one
        // doesn't add to the time of the read that goes into the reply.
        assert!(elapsed <= read + clock_step, "{case}: {elapsed:?}");

        let (mut replaced, elapsed) = click_without_observer(commit, true).await;
        assert_unknown_without_page(&replaced, &case);
        assert!(elapsed >= OBSERVER_WAIT, "{case}: {elapsed:?}");
        assert!(
            elapsed <= OBSERVER_WAIT + Duration::from_millis(250) + clock_step,
            "{case}: {elapsed:?}"
        );
        if commit == Commit::AfterThePlan {
            // This look at the page saw that it is another one, and says that
            // it could not be read.
            assert_eq!(replaced["settled"], false, "{replaced}");
            for field in ["settled", "settlement_reason"] {
                replaced.as_object_mut().unwrap().remove(field);
            }
            replaced["state_text"] = same["state_text"].clone();
        }
        assert_eq!(replaced, same, "{case}");
    }
}

#[tokio::test]
async fn waiting_for_an_observer_near_the_end_of_the_call_still_answers_about_the_click() {
    for commit in COMMITS {
        let fixture = Fixture::new();
        let (_, _, request) = ready(&fixture).await;
        replace(&fixture, commit, NEXT, usize::MAX);
        fixture.state.lock().unwrap().after_click.reply_delay = Duration::from_millis(2_900);
        tokio::time::pause();
        let started = fixture.start_arbitrated_with_limit(request, Duration::from_secs(6));
        let reply = clocked_reply(started, 8).await;
        tokio::time::resume();
        assert_unknown_without_page(&reply, &format!("{commit:?}"));
        assert_only_reads_followed_the_click(&fixture);
    }
}

/// The extension counts input on the new page from the moment its observer is
/// there, even if no read has asked that observer yet, and counts pages the
/// person opened. Either way the page is not this click's result.
#[tokio::test]
async fn a_person_who_used_the_tab_before_the_observer_answered_leaves_the_result_unknown() {
    for commit in COMMITS {
        for opened in [false, true] {
            let case = format!("{commit:?}, opened another page: {opened}");
            let fixture = Fixture::new();
            let (tab, _, request) = ready(&fixture).await;
            replace(&fixture, commit, NEXT, 2);
            fixture.state.lock().unwrap().after_click.then = Some(Box::new(move |state| {
                state.observer_continuity += 1;
                let tab = state.tabs.get_mut(&tab).unwrap();
                tab.interaction += 1;
                if opened {
                    tab.url = "https://example.com/opened-by-the-person".into();
                    tab.loader += 1;
                }
            }));
            let (reply, _) = fixture.call(1, request, "deny").await;
            assert_unknown_without_page(&reply, &case);
            assert!(!reply.to_string().contains("button Go"), "{case}: {reply}");
            assert_eq!(main_captures(&fixture), 0, "{case}");
            assert_only_reads_followed_the_click(&fixture);
        }
    }
}

/// Nobody sees input on the new page before its observer is there. The reply
/// then shows the page as it is, says only that it came after the click, and
/// its refs are checked against everything the person does from then on.
#[tokio::test]
async fn input_no_observer_saw_is_in_the_page_that_is_shown_and_later_input_still_counts() {
    for commit in COMMITS {
        let case = format!("{commit:?}");
        let fixture = Fixture::new();
        let (tab, _, request) = ready(&fixture).await;
        replace(&fixture, commit, NEXT, 2);
        fixture.state.lock().unwrap().after_click.then = Some(Box::new(|state| {
            state.observer_continuity += 1;
            let mut touched = page_without_sign_in();
            touched["nodes"][1]["name"]["value"] = json!("Pressed by the person");
            state.ax_override = Some(touched);
        }));
        let (reply, _) = fixture.call(1, request, "deny").await;
        assert_landed(&reply, &case);
        let button = reference(&reply, "Pressed by the person");
        {
            let mut state = fixture.state.lock().unwrap();
            state.after_click.refusal = None;
            let tab = state.tabs.get_mut(&tab).unwrap();
            assert_eq!(reply["interaction_epoch"], tab.interaction, "{case}");
            tab.interaction += 1;
        }
        let (refused, _) = fixture.call(1, click(&tab, &reply, &button), "deny").await;
        assert_eq!(refused["outcome"], "refused", "{case}: {refused}");
        assert_eq!(refused["input_dispatched"], false, "{case}: {refused}");
        assert_eq!(fixture.state.lock().unwrap().inputs, CLICK, "{case}");
    }
}

#[tokio::test]
async fn a_late_landing_on_a_site_without_permission_is_refused_like_a_prompt_one() {
    let mut replies = Vec::new();
    for commit in [Commit::AfterThePlan, Commit::DuringThePlan] {
        for late in [0, 2] {
            let fixture = Fixture::new();
            let (_, _, request) = ready(&fixture).await;
            replace(&fixture, commit, frame_privacy::CHILD_URL, late);
            let (reply, cards) = fixture.call(1, request, "allow_30m").await;
            assert!(cards.is_empty(), "{cards:?}");
            assert_eq!(reply["reason"], "landing_site_not_authorized", "{reply}");
            assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
            assert!(reply.get("snapshot_id").is_none(), "{reply}");
            assert!(!reply.to_string().contains("/secret"), "{reply}");
            assert!(!reply.to_string().contains("button Go"), "{reply}");
            assert_eq!(main_captures(&fixture), 0);
            assert_only_reads_followed_the_click(&fixture);
            replies.push(reply);
        }
    }
    assert!(
        replies.iter().all(|reply| *reply == replies[0]),
        "{replies:?}"
    );
}

#[tokio::test]
async fn a_call_cancelled_during_the_wait_stops_waiting() {
    for commit in COMMITS {
        let fixture = Fixture::new();
        let (_, _, request) = ready(&fixture).await;
        replace(&fixture, commit, NEXT, usize::MAX);
        let planes = Arc::clone(&fixture.planes);
        let call = (1, 1, fixture.corr.load(Ordering::Relaxed));
        let cancel = move || planes.cancellations.get(call).unwrap().cancel();
        fixture.state.lock().unwrap().after_click.on_document_read = Some((3, Box::new(cancel)));
        let (reply, _) = fixture.call(1, request, "deny").await;
        assert_unknown_without_page(&reply, &format!("{commit:?}"));
        assert_eq!(main_captures(&fixture), 0);
        // Three until the cancellation; a fourth can already be on its way.
        let looks = document_reads_since_the_click(&fixture);
        assert!(
            (3..=4).contains(&looks),
            "{commit:?}: {looks} document reads"
        );
        assert_only_reads_followed_the_click(&fixture);
    }
}

fn enter(tab: &str, page: &Value) -> Value {
    json!({"browser":"user","action":"press_key","tab":tab,"snapshot_id":page["snapshot_id"],
        "ref":reference(page, "Message"),"key":"enter"})
}

#[tokio::test]
async fn a_key_that_replaces_the_page_is_reported_like_a_click() {
    for (step, landed) in [("keyDown", true), ("DOM.focus", false)] {
        let fixture = Fixture::new();
        let (tab, page, _) = ready(&fixture).await;
        {
            let mut state = fixture.state.lock().unwrap();
            state.after_click.step = Some(step);
            state.after_click.refusal = Some("observer_unavailable");
            state.after_click.then = Some(Box::new(|state| state.observer_unavailable_reads = 2));
            if landed {
                state.press_key_submits = true;
            } else {
                // The page goes away when the field takes focus, before the
                // key is sent. The new page is not the key's result.
                state.page_reaction = Some(PageReaction::Reload);
            }
        }
        let (reply, _) = fixture.call(1, enter(&tab, &page), "allow_30m").await;
        if landed {
            assert_landed(&reply, step);
            assert_eq!(reply["page_changed"], true, "{reply}");
        } else {
            assert_page(&reply);
            assert_eq!(reply["reason"], "observer_unavailable", "{reply}");
            assert_eq!(fixture.state.lock().unwrap().inputs, ["DOM.focus"]);
        }
        crate::browser::validate_user_browser_result("press_key", &reply).unwrap();
    }
}

/// A refused plan doesn't say how much text it entered or which option it
/// took. Once the plan has said so, a late observer is waited for as usual.
#[tokio::test]
async fn typing_and_selecting_are_reported_only_if_their_own_plan_confirmed_them() {
    for select in [false, true] {
        for refused in [false, true] {
            let case = format!("select: {select}, plan refused: {refused}");
            let fixture = type_replacement::with_keys(Fixture::new());
            let (tab, step, request) = if select {
                native_select::configure_select(&fixture);
                let (tab, _, request) = native_select::prepare(&fixture).await;
                (tab, input::NATIVE_SELECT_METHOD, request)
            } else {
                let (tab, page, _) = ready(&fixture).await;
                let request = json!({"browser":"user","action":"type","tab":tab,"ref":reference(&page,"Message"),"text":"hello"});
                (tab, "char", request)
            };
            {
                let mut state = fixture.state.lock().unwrap();
                state.after_click.step = Some(step);
                state.after_click.refusal = refused.then_some("observer_unavailable");
                state.after_click.then = Some(Box::new(move |state| {
                    state.tabs.get_mut(&tab).unwrap().loader += 1;
                    state.observer_unavailable_reads = 2;
                }));
            }
            let (reply, _) = fixture.call(1, request, "allow_30m").await;
            if refused {
                assert_page(&reply);
                assert_eq!(reply["reason"], "observer_unavailable", "{case}: {reply}");
                assert!(reply.get("value").is_none(), "{case}: {reply}");
            } else {
                assert_landed(&reply, &case);
                assert_eq!(select, reply["value"] == "mac", "{case}: {reply}");
            }
        }
    }
}

/// The reasons a click's own plan is refused with after its page was replaced.
/// Which one it is depends only on the extension's check that ran next.
const AFTER_THE_CLICK: [&str; 3] = ["frame_stale", "frame_ambiguous", "observer_unavailable"];

/// A click on the point of a screenshot, in a claimed tab.
async fn ready_point(fixture: &Fixture) -> Value {
    let (tab, _, _) = ready(fixture).await;
    let (image, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "allow_30m",
        )
        .await;
    assert_eq!(image["outcome"], "ok", "{image}");
    fixture.state.lock().unwrap().captures.clear();
    json!({"browser":"user","action":"click_point","tab":tab,"snapshot_id":image["snapshot_id"],
        "point":{"x":0,"y":0},"image_width_px":image["image_width_px"],
        "image_height_px":image["image_height_px"],"intent":"click",
        "severity":{"tier":2,"credential":false,"financial":false}})
}

#[tokio::test]
async fn a_click_that_replaced_its_page_is_reported_whichever_check_noticed_it() {
    for reason in AFTER_THE_CLICK {
        for point in [false, true] {
            for late in [0, 2] {
                let case = format!("{reason}, by point: {point}, observer late by {late} reads");
                let fixture = Fixture::new();
                let request = if point {
                    ready_point(&fixture).await
                } else {
                    ready(&fixture).await.2
                };
                replace(&fixture, Commit::DuringThePlan, NEXT, late);
                fixture.state.lock().unwrap().after_click.refusal = Some(reason);
                let (reply, _) = fixture.call(1, request, "allow_30m").await;
                assert_eq!(reply["outcome"], "ok", "{case}: {reply}");
                assert_landed(&reply, &case);
                assert_only_reads_followed_the_click(&fixture);
            }
        }
    }
}

/// The reasons prove nothing by themselves: a page that is still there keeps
/// the reply unconfirmed, with the page as it is now.
#[tokio::test]
async fn the_same_refusals_without_a_new_page_stay_unconfirmed() {
    for reason in AFTER_THE_CLICK {
        for point in [false, true] {
            let case = format!("{reason}, by point: {point}");
            let fixture = Fixture::new();
            let request = if point {
                ready_point(&fixture).await
            } else {
                ready(&fixture).await.2
            };
            fixture.state.lock().unwrap().after_click.refusal = Some(reason);
            let (reply, _) = fixture.call(1, request, "allow_30m").await;
            assert_eq!(reply["reason"], reason, "{case}: {reply}");
            assert_page(&reply);
            assert_only_reads_followed_the_click(&fixture);
        }
    }
}

/// Without a sent click there is no action to report, even if the page was
/// replaced meanwhile.
#[tokio::test]
async fn a_stale_frame_before_the_click_is_a_plain_refusal() {
    let fixture = Fixture::new();
    let (_, _, request) = ready(&fixture).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.after_click.refusal = Some("frame_stale");
        state.after_click.unsent = true;
    }
    let (reply, _) = fixture.call(1, request, "allow_30m").await;
    assert_eq!(reply["outcome"], "refused", "{reply}");
    assert_eq!(reply["reason"], "frame_stale", "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert!(fixture.state.lock().unwrap().inputs.is_empty(), "{reply}");
}

/// After a key the extension also reads back which field has the focus. That
/// fails too once the field's page is gone.
#[tokio::test]
async fn a_key_that_replaced_its_page_is_reported_whichever_check_noticed_it() {
    for reason in ["frame_stale", "frame_ambiguous", "type_focus_not_ready"] {
        for replaced in [true, false] {
            let case = format!("{reason}, page replaced: {replaced}");
            let fixture = Fixture::new();
            let (tab, page, _) = ready(&fixture).await;
            {
                let mut state = fixture.state.lock().unwrap();
                state.after_click.step = Some("keyDown");
                state.after_click.refusal = Some(reason);
                state.press_key_submits = replaced;
            }
            let (reply, _) = fixture.call(1, enter(&tab, &page), "allow_30m").await;
            if replaced {
                assert_landed(&reply, &case);
                assert_eq!(reply["page_changed"], true, "{case}: {reply}");
            } else {
                assert_eq!(reply["outcome"], "outcome_unknown", "{case}: {reply}");
                assert_eq!(reply["reason"], reason, "{case}: {reply}");
                assert_eq!(reply["input_dispatched"], true, "{case}: {reply}");
            }
        }
    }
}

/// How much of a text went in stays open when its plan was refused, so a new
/// page doesn't turn typing into `ok`.
#[tokio::test]
async fn typing_into_a_page_that_was_replaced_stays_unconfirmed() {
    let fixture = type_replacement::with_keys(Fixture::new());
    let (tab, page, _) = ready(&fixture).await;
    let request = json!({"browser":"user","action":"type","tab":tab,
        "ref":reference(&page,"Message"),"text":"hello"});
    {
        let mut state = fixture.state.lock().unwrap();
        state.after_click.step = Some("char");
        state.after_click.refusal = Some("frame_stale");
        state.after_click.then = Some(Box::new(move |state| {
            state.tabs.get_mut(&tab).unwrap().loader += 1;
        }));
    }
    let (reply, _) = fixture.call(1, request, "allow_30m").await;
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["reason"], "frame_stale", "{reply}");
}
