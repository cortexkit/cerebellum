//! A tab whose last action the extension has not yet let go of, seen by the
//! calls that follow.
use super::*;
use crate::user_browser_bridge::{CANCEL_DEADLINE, DETACH_PROOF_DEADLINE};

const THEIRS: &str = "theirs";
const STEP: Duration = Duration::from_millis(100);

async fn pass(time: Duration) {
    let end = tokio::time::Instant::now() + time;
    while tokio::time::Instant::now() < end {
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(STEP).await;
    }
}

/// A tab with a pressed mouse button after its click ran out of time, and
/// another agent with a tab of its own. The clock stands still.
async fn stuck_click() -> (Fixture, String) {
    let f = Fixture::new();
    f.separate_head(2);
    // Calls of one conversation wait for each other before they get here.
    let mut facts = f.planes.routes.get(2, 1).unwrap();
    facts.identity.conversation_key = "another-conversation".into();
    f.planes.routes.insert(2, 1, facts);
    let handed = f.state.lock().unwrap().tabs["handed"].clone();
    f.state.lock().unwrap().tabs.insert(THEIRS.into(), handed);
    let claim = json!({"browser":"user","action":"claim_tab","tab":THEIRS});
    assert_eq!(f.call(2, claim, "allow_30m").await.0["outcome"], "ok");
    assert_eq!(f.snapshot(2, THEIRS, "allow_30m").await.0["outcome"], "ok");
    let tab = f.claim(1).await;
    let (page, _) = f.snapshot(1, &tab, "allow_30m").await;
    let args = click(&tab, &page, &reference(&page, "Go"));
    {
        let mut state = f.state.lock().unwrap();
        state.hang_method = Some("Input.dispatchMouseEvent");
        state.ignore_cancel = true;
    }
    tokio::time::pause();
    let call = f.start_arbitrated_with_limit(args, Duration::from_secs(1));
    let reply = clocked_reply(call, 8).await;
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
    assert_eq!(reply["detail"]["held_state"], "unknown", "{reply}");
    // The call has its reply; let the bridge's own wait for its caller end too.
    pass(CANCEL_DEADLINE).await;
    (f, tab)
}

fn free_permits(f: &Fixture) -> usize {
    f.planes.user_browser.target().workers.available()
}

fn assert_busy(reply: &Value) {
    assert_eq!(reply["outcome"], "target_busy", "{reply}");
    assert_eq!(
        reply["detail"]["reason"], "held_input_unconfirmed",
        "{reply}"
    );
    assert_eq!(reply["remedy"], unproven::TAB_BUSY_REMEDY, "{reply}");
}

#[tokio::test]
async fn only_the_stuck_tab_is_refused_and_a_late_proof_frees_it_with_all_claims() {
    let (f, tab) = stuck_click().await;
    let all = crate::budgets::MAX_BLOCKING_WORKERS_BROWSER;
    assert_eq!(free_permits(&f), all - 2, "the click gave its permits back");
    let attaches = f.state.lock().unwrap().attaches;
    assert_busy(&clocked_reply(f.start_arbitrated(snapshot_args(&tab)), 1).await);
    // Whoever names the tab is refused, not only the agent that uses it.
    assert_busy(&clocked_reply(f.start(2, snapshot_args(&tab), "allow_30m"), 1).await);

    let mut theirs = f.start(2, snapshot_args(THEIRS), "allow_30m");
    let mut status = f.start_arbitrated(json!({"browser":"user","action":"status"}));
    pass(Duration::from_secs(5)).await;
    assert!(
        theirs.replies.try_recv().is_err(),
        "another tab was refused"
    );
    assert!(status.replies.try_recv().is_err(), "status was refused");
    assert_eq!(f.state.lock().unwrap().attaches, attaches);
    assert_eq!(f.planes.user_browser.connected_epoch(), Some(f.epoch));
    // Two calls wait and the click hasn't ended; each has two permits.
    assert_eq!(
        free_permits(&f),
        crate::budgets::MAX_BLOCKING_WORKERS_BROWSER - 6
    );

    let id = {
        let mut state = f.state.lock().unwrap();
        state.hang_method = None;
        state.ignore_cancel = false;
        state.last_cancelled.unwrap()
    };
    f.planes.user_browser.receive_for_policy_test(Message {
        id,
        epoch: f.epoch,
        body: MessageBody::Cancelled {
            input_dispatched: true,
            detached: true,
        },
    });
    let theirs = clocked_reply(theirs, 1).await;
    assert_eq!(theirs["outcome"], "ok", "{theirs}");
    let status = clocked_reply(status, 1).await;
    assert_eq!(status["tabs"][0]["tab"], tab, "{status}");
    assert_eq!(
        status["tabs"][0]["claim"], "claimed_by_this_route",
        "{status}"
    );
    let again = clocked_reply(f.start_arbitrated(snapshot_args(&tab)), 1).await;
    assert_eq!(again["outcome"], "ok", "{again}");
    assert_eq!(f.planes.user_browser.connected_epoch(), Some(f.epoch));
    pass(STEP).await;
    assert_eq!(
        free_permits(&f),
        crate::budgets::MAX_BLOCKING_WORKERS_BROWSER
    );
}

#[tokio::test]
async fn without_a_proof_the_connection_ends_and_the_next_one_says_why_the_claim_is_gone() {
    let (f, tab) = stuck_click().await;
    let theirs = f.start(2, snapshot_args(THEIRS), "allow_30m");
    pass(DETACH_PROOF_DEADLINE - CANCEL_DEADLINE).await;
    assert_eq!(f.planes.user_browser.connected_epoch(), None);
    let theirs = clocked_reply(theirs, 1).await;
    assert_eq!(theirs["reason"], "connection_lost", "{theirs}");
    // The button may still be held until the extension is back.
    assert_busy(&clocked_reply(f.start_arbitrated(snapshot_args(&tab)), 1).await);

    let (_, _commands) = f.planes.user_browser.connect_for_policy_test();
    let reply = clocked_reply(f.start_arbitrated(snapshot_args(&tab)), 1).await;
    assert_eq!(reply["reason"], "tab_not_claimed_by_route", "{reply}");
    let general = refusal_text::for_code("tab_not_claimed_by_route").unwrap();
    assert_eq!(
        reply["remedy"],
        format!("{general} The connection to Chrome was started again meanwhile, so claims have ended. Call claim_tab for this tab again.")
    );
}

/// The caller already knows the action's end is unproven. Whatever its call
/// still wants from Chrome can't be had in time, so it is answered at once.
#[tokio::test]
async fn a_call_does_not_wait_behind_its_own_unproven_action() {
    let f = Fixture::new();
    let tab = f.claim(1).await;
    let (page, _) = f.snapshot(1, &tab, "allow_30m").await;
    let args = click(&tab, &page, &reference(&page, "Go"));
    {
        let mut state = f.state.lock().unwrap();
        state.hang_method = Some("Input.dispatchMouseEvent");
        state.ignore_cancel = true;
    }
    tokio::time::pause();
    let call = f.start_arbitrated(args);
    let cancelled = || f.state.lock().unwrap().cancels > 0;
    for _ in 0..400 {
        if cancelled() {
            break;
        }
        pass(STEP).await;
    }
    assert!(cancelled(), "the click never ran out of time");
    let since = tokio::time::Instant::now();
    let reply = clocked_reply(call, 8).await;
    assert_eq!(reply["reason"], "cancel_deadline", "{reply}");
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert!(
        since.elapsed() <= CANCEL_DEADLINE + STEP * 3,
        "{:?}",
        since.elapsed()
    );
}

#[test]
fn an_action_that_never_began_does_not_end_an_unproven_one() {
    let target = UserBrowser::new(Arc::new(StandingBrowserGrants::in_memory()));
    let route = Route {
        channel: 1,
        epoch: 1,
    };
    let budget = crate::budgets::user_browser_call("click", &json!({})).unwrap();
    let execution = target.execution(route, "click", &json!({"tab":"t"}), budget);
    let busy = || target.quarantine(route, Some("t")).is_some();
    execution.begin(true);
    execution.leave_unproven();
    assert!(busy());
    execution.finish(false, true);
    assert!(busy(), "a call that only waited freed the tab");
    execution.finish(true, true);
    assert!(!busy());
}

#[test]
fn only_a_claim_that_ended_with_its_connection_is_explained_by_it() {
    let target = UserBrowser::new(Arc::new(StandingBrowserGrants::in_memory()));
    let route = |channel| Route { channel, epoch: 1 };
    let claim = |tab: &str, opened: bool| {
        let mut state = target.state();
        state.claims.insert(tab.into(), Arc::new(route(1)));
        if opened {
            state.opened.insert(tab.into());
        }
    };
    let remedy = |channel, tab: &str| {
        let reply = target.owned(route(channel), tab, 8).unwrap_err();
        reply["remedy"].as_str().map(str::to_owned)
    };
    target.synchronize(7);
    claim("handed", false);
    claim("opened", true);
    target.disconnect();
    target.synchronize(8);

    let handed = remedy(1, "handed").unwrap();
    assert!(
        handed.ends_with("Call claim_tab for this tab again."),
        "{handed}"
    );
    let opened = remedy(1, "opened").unwrap();
    // claim_tab refuses a tab that an agent opened.
    assert!(opened.ends_with("so claims have ended."), "{opened}");
    assert_eq!(
        remedy(2, "handed"),
        None,
        "another agent never had this claim"
    );
    assert_eq!(remedy(1, "never claimed"), None);

    // Claimed again and given back: the old connection explains nothing now.
    claim("handed", false);
    target.release(route(1));
    assert_eq!(remedy(1, "handed"), None);
}
