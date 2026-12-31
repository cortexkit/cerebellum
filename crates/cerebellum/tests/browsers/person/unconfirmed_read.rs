use super::*;

mod replaced_page;

type OnDouble = Box<dyn FnOnce(&mut DoubleState) + Send>;
type OnRead = Box<dyn FnOnce() + Send>;

/// What the scripted extension does once a click has been released, or once
/// the plan with [`AfterClick::step`] has run.
#[derive(Default)]
pub(super) struct AfterClick {
    /// The method or key event of the plan meant here, instead of the plan
    /// that releases the mouse.
    step: Option<&'static str>,
    /// Replace the child frame's document. The extension then reports a new
    /// observer baseline in the click's own reply.
    pub(super) child_replaced: bool,
    /// Refuse the click's plan with this reason although its input was sent.
    pub(super) refusal: Option<&'static str>,
    /// Refuse that plan before it sends anything, so its input never happens.
    unsent: bool,
    /// How long the extension takes to answer a plan that sent input.
    pub(super) reply_delay: Duration,
    /// Runs after the click's reply has been handed to the bridge.
    then: Option<OnDouble>,
    /// Runs after this many document reads since the click have been answered,
    /// before the caller sees the last answer.
    pub(super) on_document_read: Option<(usize, OnRead)>,
}

fn releases_mouse(commands: &[Value]) -> bool {
    commands
        .iter()
        .any(|step| step["params"]["type"] == "mouseReleased")
}

impl AfterClick {
    /// Run `then` on the scripted extension's state after the plan with `step` was answered.
    pub(super) fn change_after(
        step: &'static str,
        then: impl FnOnce(&mut DoubleState) + Send + 'static,
    ) -> Self {
        Self {
            step: Some(step),
            then: Some(Box::new(then)),
            ..Self::default()
        }
    }

    /// Refuse the plan with `step` for `reason`, although its input was sent.
    pub(super) fn refuse_after(step: &'static str, reason: &'static str) -> Self {
        Self {
            step: Some(step),
            refusal: Some(reason),
            ..Self::default()
        }
    }

    pub(super) fn replace_child(
        &mut self,
        commands: &[Value],
        child_loader: &mut u64,
        continuity: &mut u64,
    ) {
        if self.child_replaced && releases_mouse(commands) {
            self.child_replaced = false;
            *child_loader += 1;
            *continuity += 1;
        }
    }

    fn follows(&self, commands: &[Value]) -> bool {
        self.step.map_or_else(
            || releases_mouse(commands),
            |wanted| {
                commands
                    .iter()
                    .any(|step| step["method"] == wanted || step["params"]["type"] == wanted)
            },
        )
    }

    pub(super) fn refuses(&self, plan: &Value) -> bool {
        self.refusal.is_some()
            && plan["commands"]
                .as_array()
                .is_some_and(|commands| self.follows(commands))
    }

    /// The reason for refusing `plan` before any of it runs.
    pub(super) fn refuses_unsent(&self, plan: &Value) -> Option<&'static str> {
        self.refusal.filter(|_| self.unsent && self.refuses(plan))
    }

    pub(super) fn refuse(&self, state: &DoubleState) -> MessageBody {
        MessageBody::Refused {
            reason: stamp_revision(state, json!({"reason":self.refusal})).to_string(),
            input_dispatched: true,
            detached: true,
        }
    }

    pub(super) fn run(state: &mut DoubleState, plan: &Value) {
        let Some(commands) = plan["commands"].as_array() else {
            return;
        };
        if state.after_click.follows(commands) {
            if let Some(then) = state.after_click.then.take() {
                then(state);
            }
        }
        let clicked = state.inputs.iter().any(|input| input == CLICK[0]);
        if clicked
            && commands
                .iter()
                .any(|step| step["method"] == "Page.getFrameTree")
        {
            if let Some((reads, act)) = state.after_click.on_document_read.take() {
                if reads == 1 {
                    act();
                } else {
                    state.after_click.on_document_read = Some((reads - 1, act));
                }
            }
        }
    }
}

const CLICK: [&str; 2] = ["Input.dispatchMouseEvent", "Input.dispatchMouseEvent"];
const PAGE_REMEDY: &str = "The page in this reply was read right after the action, so it may not show the effect yet. If it doesn't show what happened, don't repeat the action; read the page again.";

/// The whole reply to a click whose child frame was replaced, when it carries
/// no page.
fn without_page() -> Value {
    json!({
        "browser":"user", "outcome":"outcome_unknown", "reason":"observer_unavailable",
        "input_dispatched":true,
        "remedy":format!(
            "The action reached the page and may have worked. Don't repeat it. Take a snapshot to see what happened before you go on. {}",
            observer::unavailable(Some(serde_json::from_value(json!("baseline_changed")).unwrap()))["remedy"].as_str().unwrap()
        ),
        "state_text":"Sent, but not confirmed. Don't repeat the action; read the page again.\n",
    })
}

/// The test page without its password field, which would add a request for
/// the person to every reply.
fn page_without_sign_in() -> Value {
    let mut page = ax();
    page["nodes"][0]["childIds"] = json!(["button", "text", "foreign"]);
    page["nodes"].as_array_mut().unwrap().remove(3);
    page
}

/// A claimed tab, its snapshot and the click on "Go". Page captures are
/// counted from here on.
async fn ready(fixture: &Fixture) -> (String, Value, Value) {
    fixture
        .state
        .lock()
        .unwrap()
        .ax_override
        .get_or_insert_with(page_without_sign_in);
    let tab = fixture.claim(1).await;
    let (page, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_eq!(page["outcome"], "ok", "{page}");
    let request = click(&tab, &page, &reference(&page, "Go"));
    fixture.state.lock().unwrap().captures.clear();
    (tab, page, request)
}

/// One press and one release, and afterwards only commands a snapshot uses.
fn assert_only_reads_followed_the_click(fixture: &Fixture) {
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.inputs, CLICK);
    let sent = state
        .commands
        .iter()
        .rposition(|plan| {
            plan["commands"]
                .as_array()
                .is_some_and(|steps| releases_mouse(steps))
        })
        .unwrap();
    for plan in &state.commands[sent + 1..] {
        assert!(!mutating_plan(plan), "{plan}");
    }
}

fn main_captures(fixture: &Fixture) -> usize {
    let state = fixture.state.lock().unwrap();
    state.captures.iter().filter(|id| *id == "main").count()
}

fn assert_page(reply: &Value) {
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["input_dispatched"], true, "{reply}");
    assert_eq!(reply["remedy"], PAGE_REMEDY, "{reply}");
    assert!(reply["snapshot_id"].is_string(), "{reply}");
    assert!(
        reply["state_text"]
            .as_str()
            .unwrap()
            .starts_with("Sent, but not confirmed (see the page below).\n"),
        "{reply}"
    );
    crate::browser::validate_user_browser_result("click", reply).unwrap();
}

#[tokio::test]
async fn a_replaced_child_frame_leaves_a_page_with_usable_refs_in_the_unconfirmed_reply() {
    for refusal in [None, Some("observer_unavailable")] {
        let fixture = Fixture::new();
        let (tab, page, request) = ready(&fixture).await;
        {
            let mut state = fixture.state.lock().unwrap();
            state.after_click.child_replaced = true;
            state.after_click.refusal = refusal;
        }
        let (reply, cards) = fixture.call(1, request.clone(), "deny").await;
        assert!(cards.is_empty(), "{cards:?}");
        assert_eq!(reply["reason"], "observer_unavailable", "{reply}");
        assert_page(&reply);
        // The observer that saw the earlier outline is gone, so this is the
        // page itself and not a list of changes.
        assert_eq!(reply["state_report"], "snapshot", "{reply}");
        assert!(reply["state_text"]
            .as_str()
            .unwrap()
            .contains("\nCurrent state:\n"));
        assert!(reply.to_string().contains("Child message"), "{reply}");
        assert_eq!(main_captures(&fixture), 1);
        assert_only_reads_followed_the_click(&fixture);
        if refusal.is_none() {
            let bytes = |value: &Value| serde_json::to_vec(value).unwrap().len();
            println!(
                "reply without page {} bytes, with page {} bytes",
                bytes(&without_page()),
                bytes(&reply)
            );
        }

        // Refs from the page the click was chosen on stay refused.
        fixture.state.lock().unwrap().after_click.refusal = None;
        for old in [request, click(&tab, &reply, &reference(&page, "Child go"))] {
            let (refused, _) = fixture.call(1, old, "deny").await;
            assert_eq!(refused["outcome"], "refused", "{refused}");
            assert_eq!(refused["input_dispatched"], false, "{refused}");
        }
        assert_eq!(fixture.state.lock().unwrap().inputs, CLICK);

        let next = click(&tab, &reply, &reference(&reply, "Go"));
        let (clicked, _) = fixture.call(1, next, "deny").await;
        assert_eq!(clicked["outcome"], "ok", "{clicked}");
        assert_eq!(fixture.state.lock().unwrap().inputs.len(), 4);
    }
}

#[tokio::test]
async fn a_click_plan_that_fails_after_sending_reports_what_changed_under_the_same_observer() {
    let fixture = Fixture::new();
    let (tab, page, request) = ready(&fixture).await;
    {
        let mut after = page_without_sign_in();
        after["nodes"][2]["name"]["value"] = json!("Reply");
        let mut state = fixture.state.lock().unwrap();
        state.after_click.refusal = Some("input_release_unconfirmed");
        state.ax_override = Some(after);
    }
    let (reply, _) = fixture.call(1, request, "deny").await;
    assert_eq!(reply["reason"], "input_release_unconfirmed", "{reply}");
    assert_page(&reply);
    assert_eq!(reply["state_report"], "diff", "{reply}");
    assert!(reply["state_text"].as_str().unwrap().contains("Reply"));
    assert_eq!(main_captures(&fixture), 1);
    assert_only_reads_followed_the_click(&fixture);

    fixture.state.lock().unwrap().after_click.refusal = None;
    let next = click(&tab, &reply, &reference(&page, "Go"));
    let (clicked, _) = fixture.call(1, next, "deny").await;
    assert_eq!(clicked["outcome"], "ok", "{clicked}");
}

/// The page went away while text was typed into it. Nothing says how much of
/// the text it took, so the page that followed is shown, not reported as the
/// result.
#[tokio::test]
async fn a_replaced_top_page_is_read_once() {
    for (revision, step) in [(45, "char"), (EXTENSION_REVISION, edit_text::METHOD)] {
        let fixture = Fixture::new();
        fixture.state.lock().unwrap().extension_revision = Some(Some(revision));
        let (tab, page, _) = ready(&fixture).await;
        {
            let tab = tab.clone();
            let mut state = fixture.state.lock().unwrap();
            state.after_click.step = Some(step);
            state.after_click.refusal = Some("observer_unavailable");
            state.after_click.then = Some(Box::new(move |state| {
                state.tabs.get_mut(&tab).unwrap().loader += 1;
                state.observer_unavailable_reads = 1;
            }));
        }
        let typing = json!({"browser":"user","action":"type","tab":tab,"ref":reference(&page,"Message"),"text":"hello"});
        let (reply, _) = fixture.call(1, typing, "allow_30m").await;
        assert_page(&reply);
        assert_eq!(reply["state_report"], "replacement", "{reply}");
        assert_eq!(main_captures(&fixture), 1);
        let (clicked, _) = fixture
            .call(1, click(&tab, &reply, &reference(&reply, "Go")), "deny")
            .await;
        assert_eq!(clicked["outcome"], "ok", "{clicked}");
    }
}

/// The page looks the same right after the click. That is no evidence that the
/// click did nothing, so the advice is the same as for a changed page.
#[tokio::test]
async fn an_unchanged_page_after_an_unconfirmed_click_does_not_invite_another() {
    let fixture = Fixture::new();
    let (_, _, request) = ready(&fixture).await;
    fixture.state.lock().unwrap().after_click.refusal = Some("input_release_unconfirmed");
    let (reply, _) = fixture.call(1, request, "deny").await;
    assert_page(&reply);
    assert!(
        reply["state_text"]
            .as_str()
            .unwrap()
            .contains("No change seen since the last read."),
        "{reply}"
    );
    assert_only_reads_followed_the_click(&fixture);
}

/// The click opened a page, and then the person opened another one, which the
/// extension reports as a raised interaction epoch.
#[tokio::test]
async fn a_page_the_person_opened_after_the_click_is_not_shown_as_its_result() {
    let fixture = Fixture::new();
    let (tab, _, request) = ready(&fixture).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.landing_before_read = Some((1, "https://example.com/next".into()));
        state.observer_missing_after_click = 1;
        state.after_click.then = Some(Box::new(move |state| {
            state.tabs.get_mut(&tab).unwrap().interaction += 1;
        }));
    }
    let (reply, _) = fixture.call(1, request, "deny").await;
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert!(reply.get("snapshot_id").is_none(), "{reply}");
    assert!(!reply.to_string().contains("button Go"), "{reply}");
    assert_eq!(main_captures(&fixture), 0);
    assert_only_reads_followed_the_click(&fixture);
}

#[tokio::test]
async fn an_unconfirmed_click_is_not_followed_by_a_read_the_call_may_not_make() {
    #[derive(Clone, Copy, Debug)]
    enum Stop {
        PersonUsedTheTab,
        TabLeftTheGroup,
        TabReleased,
        TabClosed,
        Cancelled,
    }
    for stop in [
        Stop::PersonUsedTheTab,
        Stop::TabLeftTheGroup,
        Stop::TabReleased,
        Stop::TabClosed,
        Stop::Cancelled,
    ] {
        let fixture = Fixture::new();
        let (tab, _, request) = ready(&fixture).await;
        let planes = Arc::clone(&fixture.planes);
        let call = (1, 1, fixture.corr.load(Ordering::Relaxed));
        {
            let mut state = fixture.state.lock().unwrap();
            state.after_click.child_replaced = true;
            if matches!(stop, Stop::Cancelled) {
                let cancel = move || planes.test_cancellations().get(call).unwrap().cancel();
                state.after_click.on_document_read = Some((1, Box::new(cancel)));
            }
            state.after_click.then = Some(Box::new(move |state| match stop {
                Stop::PersonUsedTheTab => state.tabs.get_mut(&tab).unwrap().interaction += 1,
                Stop::TabLeftTheGroup => state.tabs.get_mut(&tab).unwrap().group = false,
                Stop::TabReleased => state.tabs.get_mut(&tab).unwrap().owner = None,
                Stop::TabClosed => {
                    state.tabs.remove(&tab);
                }
                Stop::Cancelled => {}
            }));
        }
        let (reply, _) = fixture.call(1, request, "deny").await;
        assert_eq!(reply, without_page(), "{stop:?}");
        assert_eq!(main_captures(&fixture), 0, "{stop:?}");
        assert_only_reads_followed_the_click(&fixture);
    }
}

#[tokio::test]
async fn a_blocked_load_a_person_and_a_new_connection_leave_the_reply_without_a_page() {
    let fixture = Fixture::new();
    let (_, _, request) = ready(&fixture).await;
    fixture
        .state
        .lock()
        .unwrap()
        .attempted_navigation_after_click = Some(action_replies::BlockedNavigation::ReportOrigin(
        "https://unapproved.example".into(),
    ));
    let (blocked, _) = fixture.call(1, request, "deny").await;
    assert_eq!(blocked["reason"], "navigation_blocked", "{blocked}");
    assert_eq!(blocked["outcome"], "outcome_unknown", "{blocked}");
    assert!(blocked.get("snapshot_id").is_none(), "{blocked}");
    assert_eq!(main_captures(&fixture), 0);
    assert_only_reads_followed_the_click(&fixture);

    let fixture = Fixture::new();
    let (tab, page, _) = ready(&fixture).await;
    fixture.state.lock().unwrap().human_after_input = true;
    let typing = json!({"browser":"user","action":"type","tab":tab,"ref":reference(&page,"Message"),"text":"hello"});
    let (reply, _) = fixture.call(1, typing, "allow_30m").await;
    assert_eq!(reply["reason"], "state_changed_by_person", "{reply}");
    assert_eq!(reply["remedy"], "The requested text was not sent. Focus or caret input may have taken effect. Take a fresh read before deciding whether to retry typing.");
    assert!(reply.get("state_text").is_none(), "{reply}");
    assert_eq!(main_captures(&fixture), 0);
    assert_eq!(fixture.state.lock().unwrap().inputs, ["DOM.focus"]);

    let fixture = Fixture::new();
    let (_, _, request) = ready(&fixture).await;
    let (bridge, epoch) = (fixture.planes.user_browser.clone(), fixture.epoch);
    {
        let mut state = fixture.state.lock().unwrap();
        state.after_click.child_replaced = true;
        state.after_click.then = Some(Box::new(move |_| bridge.disconnect_for_policy_test(epoch)));
    }
    let (reply, _) = fixture.call(1, request, "deny").await;
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert!(reply.get("snapshot_id").is_none(), "{reply}");
    assert_eq!(main_captures(&fixture), 0);
    assert_only_reads_followed_the_click(&fixture);
}

#[tokio::test]
async fn an_unconfirmed_click_near_the_end_of_its_call_is_not_followed_by_a_read() {
    let fixture = Fixture::new();
    let (_, _, request) = ready(&fixture).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.after_click.child_replaced = true;
        state.after_click.reply_delay = Duration::from_millis(5_600);
    }
    tokio::time::pause();
    let started = fixture.start_arbitrated_with_limit(request, Duration::from_secs(6));
    let reply = clocked_reply(started, 8).await;
    assert_eq!(reply, without_page());
    assert_eq!(main_captures(&fixture), 0);
    assert_only_reads_followed_the_click(&fixture);
}

#[tokio::test]
async fn an_uncovered_child_adds_none_of_its_content() {
    // Only the new child document is on such a site: it is masked.
    let fixture = Fixture::new();
    let (_, _, request) = ready(&fixture).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.after_click.child_replaced = true;
        state.after_click.then = Some(Box::new(|state| {
            state.child_url_override = Some(frame_privacy::CHILD_URL.into());
        }));
    }
    let (reply, cards) = fixture.call(1, request, "allow_30m").await;
    assert!(cards.is_empty(), "{cards:?}");
    assert_page(&reply);
    assert!(reply["state_text"]
        .as_str()
        .unwrap()
        .contains("[Embedded content from ungranted.example — not approved]"));
    assert!(!reply.to_string().contains("Child message"), "{reply}");
    assert!(!reply.to_string().contains("/secret"), "{reply}");
    assert_eq!(fixture.state.lock().unwrap().captures, ["main"]);
}

#[tokio::test]
async fn a_page_read_that_never_answers_is_stopped_and_leaves_nothing_behind() {
    check_stopped_read(true).await;
}

#[tokio::test]
async fn a_slow_page_read_is_stopped_and_leaves_nothing_behind() {
    check_stopped_read(false).await;
}

async fn check_stopped_read(hangs: bool) {
    let fixture = Fixture::new();
    let (tab, _, request) = ready(&fixture).await;
    let snapshots = || {
        let target = fixture.planes.user_browser.target();
        let state = target.state_for_test();
        assert_eq!(
            state.snapshots_for_test().len(),
            state.snapshot_order_for_test().len()
        );
        state.snapshot_order_for_test().to_vec()
    };
    let before = snapshots();
    let clicked_at = Arc::new(Mutex::new(None));
    {
        let clicked_at = Arc::clone(&clicked_at);
        let mut state = fixture.state.lock().unwrap();
        state.after_click.child_replaced = true;
        state.after_click.then = Some(Box::new(move |state| {
            *clicked_at.lock().unwrap() = Some(tokio::time::Instant::now());
            if hangs {
                state.hang_method = Some("Accessibility.getFullAXTree");
            } else {
                state.plan_delay = Duration::from_millis(700);
            }
        }));
    }
    tokio::time::pause();
    let reply = clocked_reply(fixture.start_arbitrated(request), 8).await;
    let elapsed = clicked_at.lock().unwrap().unwrap().elapsed();
    assert!(
        elapsed <= UNCONFIRMED_READ_LIMIT + Duration::from_millis(100),
        "{elapsed:?}"
    );
    assert_eq!(reply, without_page());
    assert_eq!(snapshots(), before, "a stopped read publishes nothing");
    assert_only_reads_followed_the_click(&fixture);
    {
        let mut state = fixture.state.lock().unwrap();
        assert_eq!(state.cancels, 1, "the open read was told to detach");
        state.hang_method = None;
        state.plan_delay = Duration::ZERO;
    }
    // Nothing of the read still holds the tab.
    let next = clocked_reply(fixture.start_arbitrated(snapshot_args(&tab)), 8).await;
    assert_eq!(next["outcome"], "ok", "{next}");
}

#[tokio::test]
async fn typing_that_never_sent_its_text_keeps_its_own_remedy_with_the_page() {
    let fixture = Fixture::new();
    let (tab, page, _) = ready(&fixture).await;
    // The page swaps a child frame's document when the field takes focus.
    fixture.state.lock().unwrap().page_reaction = Some(PageReaction::ChildNavigation);
    let typing = json!({"browser":"user","action":"type","tab":tab,"ref":reference(&page,"Message"),"text":"hello"});
    let (reply, _) = fixture.call(1, typing, "allow_30m").await;
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["remedy"], "The requested text was not sent. Focus or caret input may have taken effect. Check the page in this reply before deciding whether to retry typing.");
    assert!(
        reply["state_text"]
            .as_str()
            .unwrap()
            .starts_with("Current state:\n"),
        "{reply}"
    );
    assert_eq!(main_captures(&fixture), 1);
    assert_eq!(fixture.state.lock().unwrap().inputs, ["DOM.focus"]);

    let fixture = type_field_fixture("text", "");
    {
        let mut state = fixture.state.lock().unwrap();
        state.ax_override = Some(page_without_sign_in());
        state.typed_value.clear();
        state.type_editor_document = Some("old offscreen text".into());
    }
    let (tab, page, _) = ready(&fixture).await;
    let typing = json!({"browser":"user","action":"type","tab":tab,"ref":reference(&page,"Message"),"text":"new","clear_first":true});
    let (reply, _) = fixture.call(1, typing, "allow_30m").await;
    assert_eq!(reply["reason"], "type_clear_not_ready", "{reply}");
    assert_eq!(reply["remedy"], "Could not confirm the field was cleared. The requested text was not sent. The clear keys may already have removed text. Ask the person to select all and delete in separate steps, then type without clear_first.");
    assert!(reply["snapshot_id"].is_string(), "{reply}");
    assert_eq!(main_captures(&fixture), 1);
}
