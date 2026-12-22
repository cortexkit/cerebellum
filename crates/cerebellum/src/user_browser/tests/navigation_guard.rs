//! Where a click or navigation may land, and how a tab leaves Chrome's error page.

use super::*;
use action_replies::BlockedNavigation;

pub(super) struct FailedLoad {
    /// What the extension reports; `None` for one older than the report.
    pub(super) cause: Option<&'static str>,
    pub(super) url: String,
}

/// The policy level the extension checks a request against.
pub(super) fn level(method: &str) -> &'static str {
    if matches!(method, "GET" | "HEAD") {
        "load"
    } else {
        "action"
    }
}

pub(super) fn allows(guard: &Value, method: &str, url: &str) -> bool {
    let site = origin(url).unwrap();
    guard[level(method)]["origins"]
        .as_array()
        .is_some_and(|sites| sites.contains(&json!(site)))
}

pub(super) fn releases_mouse(plan: &Value) -> bool {
    has_step(plan, |step| step["params"]["type"] == "mouseReleased")
}

fn has_step(plan: &Value, wanted: impl Fn(&Value) -> bool) -> bool {
    plan["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .any(wanted)
}

/// Run a plan as the extension would, adding where a click's request goes and
/// what a tab showing Chrome's error page can and can't do.
pub(super) fn execute(
    state: &mut DoubleState,
    route: Route,
    epoch: u64,
    plan: &Value,
) -> Result<(Value, bool), String> {
    if let Some(answer) = redraw_on_focus::before(state, epoch, plan) {
        return answer;
    }
    let navigates = has_step(plan, |step| step["method"] == "Page.navigate");
    if navigates && state.error_page.is_some() {
        // No observer can answer on an error page, so a plan that names a
        // read to compare against is refused.
        if plan.get("interaction_epoch").is_some() {
            return Err("observer_unavailable".into());
        }
        state.error_page = None;
    }
    if let Some(BlockedNavigation::Request { method, url }) =
        &state.attempted_navigation_after_click
    {
        if releases_mouse(plan) {
            if allows(&plan["navigation_guard"], method, url) {
                state.click_landing = Some(url.clone());
            } else {
                state.error_page = Some(FailedLoad {
                    cause: Some("blocked"),
                    url: url.clone(),
                });
            }
        }
    }
    let (mut reply, input) = super::execute(state, route, epoch, plan)?;
    redraw_on_focus::after(state, plan, &mut reply);
    if let Some(FailedLoad { cause, url }) = &state.error_page {
        if plan["action"] == "cdp" {
            reply["observer_available"] = json!(false);
            for result in reply["results"].as_array_mut().unwrap() {
                if let Some(frame) = result.pointer_mut("/result/frameTree/frame") {
                    frame["url"] = json!("chrome-error://chromewebdata/");
                    frame["unreachableUrl"] = json!(url);
                    if let Some(cause) = cause {
                        reply["error_page"] = json!(cause);
                        break;
                    }
                }
            }
        }
    }
    Ok((reply, input))
}

const START: &str = "https://example.com";
const LANDING: &str = "https://landing.example";
/// How a page read names a page on `LANDING`.
const LANDING_PAGE: &str = "landing.example/app-settings";

async fn approve(fixture: &Fixture, site: &str, tier: u64) {
    let (reply, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"open_grant","origins":[site],"hazards":[],"severity_tier":tier}),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

/// A tab on `START`, approved there for tier-4 actions.
async fn acting_fixture() -> (Fixture, String) {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().top_level_only = true;
    let tab = fixture.claim(1).await;
    approve(&fixture, START, 4).await;
    (fixture, tab)
}

/// Click "Go" at tier 4, starting `method` for `url`.
async fn click_starting(fixture: &Fixture, tab: &str, method: &'static str, url: &str) -> Value {
    let (page, _) = fixture.snapshot(1, tab, "deny").await;
    assert_eq!(page["outcome"], "ok", "{page}");
    fixture
        .state
        .lock()
        .unwrap()
        .attempted_navigation_after_click = Some(BlockedNavigation::Request {
        method,
        url: url.into(),
    });
    let (reply, cards) = fixture
        .call(
            1,
            json!({
                "browser":"user","action":"click","tab":tab,"snapshot_id":page["snapshot_id"],
                "ref":reference(&page,"Go"),"intent":"create it",
                "severity":{"tier":4,"credential":false,"financial":false}
            }),
            "deny",
        )
        .await;
    assert!(cards.is_empty(), "{cards:?}");
    fixture
        .state
        .lock()
        .unwrap()
        .attempted_navigation_after_click = None;
    crate::browser::validate_user_browser_result("click", &reply).unwrap();
    reply
}

async fn navigate_to(fixture: &Fixture, tab: &str, url: &str, answer: &str) -> (Value, Vec<Value>) {
    let (reply, cards) = fixture
        .call(
            1,
            json!({
                "browser":"user","action":"navigate","tab":tab,"url":url,"intent":"open the page",
                "severity":{"tier":1,"credential":false,"financial":false},"read_page":true
            }),
            answer,
        )
        .await;
    crate::browser::validate_user_browser_result("navigate", &reply).unwrap();
    (reply, cards)
}

#[tokio::test]
async fn a_tier_four_click_lands_by_get_on_a_site_approved_for_reading() {
    let (fixture, tab) = acting_fixture().await;
    approve(&fixture, LANDING, 1).await;
    let reply = click_starting(&fixture, &tab, "GET", &format!("{LANDING}/app-settings")).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(
        reply["state_text"].as_str().unwrap().contains(LANDING_PAGE),
        "{reply}"
    );
}

#[tokio::test]
async fn a_post_to_a_site_approved_for_reading_is_blocked_and_names_the_action_tier() {
    let (fixture, tab) = acting_fixture().await;
    approve(&fixture, LANDING, 1).await;
    let reply = click_starting(&fixture, &tab, "POST", &format!("{LANDING}/submit")).await;
    assert_eq!(reply["reason"], "navigation_blocked", "{reply}");
    assert_eq!(reply["effect_status"], "effect_indeterminate", "{reply}");
    assert_eq!(
        reply["detail"],
        json!({
            "attempted_origin":LANDING,
            "required":{"tier":4,"credential":false,"financial":false},
            "grant_request":{"origins":[LANDING],"severity_tier":4,"hazards":[]},
        })
    );
    assert!(reply["remedy"].as_str().unwrap().contains(LANDING));
    // The same approval as the click lets the next one through.
    approve(&fixture, LANDING, 4).await;
    let (back, _) = navigate_to(&fixture, &tab, START, "deny").await;
    assert_eq!(back["outcome"], "ok", "{back}");
    let reply = click_starting(&fixture, &tab, "POST", &format!("{LANDING}/submit")).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

#[tokio::test]
async fn an_unapproved_landing_site_stays_blocked_and_its_tab_recovers_after_approval() {
    let (fixture, tab) = acting_fixture().await;
    let url = format!("{LANDING}/app-settings");
    let blocked = click_starting(&fixture, &tab, "GET", &url).await;
    assert_eq!(blocked["reason"], "navigation_blocked", "{blocked}");
    assert_eq!(blocked["outcome"], "outcome_unknown", "{blocked}");
    assert_eq!(
        blocked["effect_status"], "effect_indeterminate",
        "{blocked}"
    );
    assert_eq!(
        blocked["detail"]["grant_request"],
        json!({"origins":[LANDING],"severity_tier":1,"hazards":[]}),
        "{blocked}"
    );

    for action in ["snapshot", "screenshot"] {
        let (read, cards) = fixture
            .call(
                1,
                json!({"browser":"user","action":action,"tab":tab}),
                "deny",
            )
            .await;
        assert_eq!(read["reason"], "navigation_blocked", "{read}");
        assert_eq!(read["detail"]["attempted_origin"], LANDING, "{read}");
        let remedy = read["remedy"].as_str().unwrap();
        assert!(
            remedy.contains(&format!("Navigate the tab to {LANDING}")),
            "{remedy}"
        );
        assert!(cards.is_empty());
        crate::browser::validate_user_browser_result(action, &read).unwrap();
    }

    // Following the remedy asks the person, then loads and reads the page.
    let (landed, cards) = navigate_to(&fixture, &tab, &url, "allow_30m").await;
    assert_eq!(landed["outcome"], "ok", "{landed}");
    assert_eq!(cards.len(), 1);
    assert_eq!(landed["read_page"]["outcome"], "ok", "{landed}");
    let (read, _) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(read["outcome"], "ok", "{read}");
}

#[tokio::test]
async fn an_error_page_can_be_left_for_an_already_approved_site() {
    let (fixture, tab) = acting_fixture().await;
    click_starting(&fixture, &tab, "GET", LANDING).await;
    let (back, cards) = navigate_to(&fixture, &tab, START, "deny").await;
    assert_eq!(back["outcome"], "ok", "{back}");
    assert!(cards.is_empty());
}

#[tokio::test]
async fn a_page_that_did_not_load_for_another_reason_is_not_called_blocked_or_named() {
    for cause in [Some("not_loaded"), None] {
        let (fixture, tab) = acting_fixture().await;
        fixture.state.lock().unwrap().error_page = Some(FailedLoad {
            cause,
            url: format!("{LANDING}/private"),
        });
        let (read, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(read["reason"], "navigation_failed", "{read}");
        assert!(!read.to_string().contains(LANDING), "{read}");
        assert!(cards.is_empty());
        let (back, _) = navigate_to(&fixture, &tab, START, "deny").await;
        assert_eq!(back["outcome"], "ok", "{back}");
    }
}

#[tokio::test]
async fn a_navigation_redirected_to_another_approved_site_is_allowed_and_read() {
    let (fixture, tab) = acting_fixture().await;
    approve(&fixture, LANDING, 1).await;
    fixture.state.lock().unwrap().redirect = Some(format!("{LANDING}/app-settings"));
    let (reply, cards) = navigate_to(&fixture, &tab, &format!("{START}/apps"), "deny").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(cards.is_empty());
    assert!(
        reply["read_page"]["state_text"]
            .as_str()
            .unwrap()
            .contains(LANDING_PAGE),
        "{reply}"
    );
}

#[tokio::test]
async fn an_unapproved_landing_refusal_names_the_site_and_the_approval_it_needs() {
    let (fixture, tab) = acting_fixture().await;
    fixture.state.lock().unwrap().redirect = Some(format!("{LANDING}/app-settings"));
    let (reply, _) = navigate_to(&fixture, &tab, &format!("{START}/apps"), "deny").await;
    assert_eq!(reply["reason"], "landing_site_not_authorized", "{reply}");
    assert_eq!(
        reply["detail"],
        json!({
            "attempted_origin":LANDING,
            "required":{"tier":1,"credential":false,"financial":false},
            "grant_request":{"origins":[LANDING],"severity_tier":1,"hazards":[]},
        }),
        "{reply}"
    );
    assert!(reply["remedy"].as_str().unwrap().contains(LANDING));
    assert!(!reply.to_string().contains("app-settings"), "{reply}");
}

/// Revision 36 checked the policy's fields against this closed list, so it
/// refuses the split before attaching rather than ignoring it.
#[tokio::test]
async fn the_policy_shape_is_unknown_to_extensions_before_the_split() {
    let (fixture, tab) = acting_fixture().await;
    navigate_to(&fixture, &tab, START, "deny").await;
    let policy = sent(&fixture, "cdp")
        .into_iter()
        .find_map(|plan| plan.get("navigation_guard").cloned())
        .unwrap();
    let known = [
        "origins",
        "domains",
        "public_sites",
        "settle",
        "fail_closed_on_cancel",
        "guard_popups",
    ];
    assert!(
        policy
            .as_object()
            .unwrap()
            .keys()
            .any(|field| !known.contains(&field.as_str())),
        "{policy}"
    );
}
