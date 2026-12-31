//! A page that replaces its table rows whenever it gets focus, as dashboards do
//! that load their data again then.

use super::*;

mod entries;

type View = Arc<dyn Fn(u64) -> Page + Send + Sync>;

/// The focus and hold of the scripted extension, and what the page does with it.
#[derive(Default)]
pub(super) struct Script {
    /// The page after it was redrawn for the n-th time; it starts as page 0.
    view: Option<View>,
    pub(super) focused: u64,
    emulated: bool,
    held: bool,
    /// How many plans of a hold to answer before the debugger is detached.
    drop_hold_after: Option<usize>,
    /// Replace the rows just before these plans, counted from the preparation.
    redraw_at: Vec<usize>,
    /// Simulate a redraw after the last hit but before the guard sees the press.
    stop_presses: usize,
    redraw_on_dom_focus: bool,
    /// How often the page has replaced its rows.
    redraws: u64,
    released: usize,
    plans_in_hold: usize,
}

/// The simulated page, as Chrome would report it.
pub(super) struct Page {
    dom: Value,
    ax: Value,
    /// The node at every position on the page.
    hit: u64,
}

fn redraw(state: &mut DoubleState) {
    state.redraw.redraws += 1;
    show(state, state.redraw.redraws);
}

fn show(state: &mut DoubleState, count: u64) {
    if let Some(view) = state.redraw.view.clone() {
        let page = view(count);
        state.dom_override = Some(page.dom);
        state.ax_override = Some(page.ax);
        state.hit_backend = Some(page.hit);
    }
}

fn has_node(state: &DoubleState, backend: u64) -> bool {
    state.dom_override.as_ref().is_none_or(|dom| {
        dom["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["backendNodeId"] == backend)
    })
}

/// Before a plan runs: end a call's hold, or refuse a plan that needs one.
pub(super) fn before(
    state: &mut DoubleState,
    epoch: u64,
    plan: &Value,
) -> Option<Result<(Value, bool), String>> {
    if plan["action"] == "release_focus" {
        state.commands.push(plan.clone());
        state.redraw.released += 1;
        state.redraw.held = false;
        state.redraw.emulated = false;
        return Some(Ok((
            json!({"tab":plan["tab"],"connection_epoch":epoch}),
            false,
        )));
    }
    if plan["action"] != "cdp" {
        return None;
    }
    let continues = matches!(plan["focus_hold"].as_str(), Some("keep" | "end"));
    if continues {
        state.redraw.plans_in_hold += 1;
        if state.redraw.drop_hold_after == Some(state.redraw.plans_in_hold) {
            state.redraw.drop_hold_after = None;
            state.redraw.held = false;
        }
        if !state.redraw.held {
            state.redraw.emulated = false;
            state.commands.push(plan.clone());
            return Some(Err("fresh_read_required".into()));
        }
    } else {
        // The debugger detached after the plan before this one.
        state.redraw.held = false;
        state.redraw.emulated = false;
    }
    let commands = plan["commands"].as_array().unwrap();
    let now = state.redraw.plans_in_hold;
    if continues && state.redraw.redraw_at.contains(&now) {
        state.redraw.redraw_at.retain(|plan| *plan != now);
        redraw(state);
    }
    if commands.len() > 1 {
        // The page redraws at once, before the rest of the same plan.
        focus(state, commands);
    }
    if state.redraw.view.is_some() {
        for command in commands {
            let params = &command["params"];
            let pressed = params["clickTarget"]["backendNodeId"].as_u64();
            if pressed.is_some_and(|backend| Some(backend) != state.hit_backend) {
                state.commands.push(plan.clone());
                state.redraw.held = false;
                state.redraw.emulated = false;
                return Some(Err("element_intercepted".into()));
            }
            if params["clickTarget"]["approvedBackendNodeId"].is_u64()
                && state.redraw.stop_presses > 0
            {
                state.redraw.stop_presses -= 1;
                redraw(state);
                state.commands.push(plan.clone());
                state
                    .refusals
                    .insert("target_moved", json!({"reason":"target_moved"}));
                after(state, plan);
                return Some(Err("target_moved".into()));
            }
            if params["backendNodeId"]
                .as_u64()
                .is_some_and(|backend| !has_node(state, backend))
            {
                let method = match command["method"].as_str().unwrap() {
                    "DOM.scrollIntoViewIfNeeded" => "DOM.scrollIntoViewIfNeeded",
                    "DOM.focus" => "DOM.focus",
                    other => panic!("{other} names a node the page no longer has"),
                };
                state.fail_method = Some((method, -32000, "No node with given id found".into()));
                break;
            }
        }
    }
    None
}

fn focus(state: &mut DoubleState, commands: &[Value]) {
    let gives = commands
        .iter()
        .any(|command| command["method"] == "Emulation.setFocusEmulationEnabled");
    if gives && !std::mem::replace(&mut state.redraw.emulated, true) {
        state.redraw.focused += 1;
        redraw(state);
    }
}

/// After a plan ran.
pub(super) fn after(state: &mut DoubleState, plan: &Value) {
    if state.redraw.redraw_on_dom_focus
        && plan["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|command| command["method"] == "DOM.focus")
    {
        state.redraw.redraw_on_dom_focus = false;
        redraw(state);
    }
    if plan["action"] != "cdp" {
        return;
    }
    focus(state, plan["commands"].as_array().unwrap());
    state.redraw.held = matches!(plan["focus_hold"].as_str(), Some("begin" | "keep"));
    if !state.redraw.held {
        state.redraw.emulated = false;
        state.redraw.plans_in_hold = 0;
    }
}

/// One table row: its label, and the control in it.
#[derive(Clone)]
struct Row {
    label: &'static str,
    name: &'static str,
    role: &'static str,
    tag: &'static str,
    attributes: Value,
}

fn row(label: &'static str, name: &'static str) -> Row {
    Row {
        label,
        name,
        role: "button",
        tag: "button",
        attributes: json!(["type", "button"]),
    }
}

/// A table of devices in a form that belongs to nothing else. Its rows are new
/// nodes in every `generation`; `extra` is one more input of the form.
fn table(generation: u64, rows: &[Row], extra: Option<Value>) -> Page {
    let mut nodes = vec![
        json!({"nodeId":1,"backendNodeId":1,"nodeType":9,"nodeName":"#document","localName":"","nodeValue":""}),
    ];
    let mut element = |id: u64, parent: u64, tag: &str, attributes: Value| {
        nodes.push(
            json!({"nodeId":id,"parentId":parent,"backendNodeId":id,"nodeType":1,
            "nodeName":tag.to_ascii_uppercase(),"localName":tag,"attributes":attributes}),
        );
    };
    element(2, 1, "html", json!([]));
    element(3, 2, "body", json!([]));
    element(
        4,
        3,
        "form",
        json!(["method", "post", "action", "/devices"]),
    );
    element(5, 4, "table", json!([]));
    element(6, 5, "tbody", json!([]));
    let mut hit = 3;
    let mut buttons = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let id = 1000 * (generation + 1) + 10 * index as u64;
        element(id, 6, "tr", json!([]));
        element(id + 1, id, "td", json!([]));
        element(id + 3, id, "td", json!([]));
        element(id + 4, id + 3, row.tag, row.attributes.clone());
        buttons.push(
            json!({"nodeId":format!("control-{id}"),"ignored":false,"role":{"value":row.role},
            "name":{"value":row.name},"backendDOMNodeId":id + 4}),
        );
        if index == 0 {
            hit = id + 4;
        }
    }
    if let Some(attributes) = extra {
        element(900, 4, "input", attributes);
    }
    for (index, row) in rows.iter().enumerate() {
        let id = 1000 * (generation + 1) + 10 * index as u64;
        for (text, parent, value) in [(id + 2, id + 1, row.label), (id + 5, id + 4, row.name)] {
            nodes.push(
                json!({"nodeId":text,"parentId":parent,"backendNodeId":text,"nodeType":3,
                "nodeName":"#text","localName":"","nodeValue":value}),
            );
        }
    }
    let children: Vec<_> = buttons.iter().map(|node| node["nodeId"].clone()).collect();
    let mut ax = vec![
        json!({"nodeId":"root","ignored":false,"role":{"value":"RootWebArea"},"name":{"value":"Devices"},
        "backendDOMNodeId":1,"frameId":"main","childIds":children}),
    ];
    ax.extend(buttons);
    Page {
        dom: json!({"nodes":nodes}),
        ax: json!({"nodes":ax}),
        hit,
    }
}

fn devices() -> Vec<Row> {
    vec![row("MacBook", "Stop"), row("Phone", "Details")]
}

struct Devices {
    fixture: Fixture,
    tab: String,
    snapshot: Value,
}

impl Devices {
    /// Read page 0 of `view`, with the person's approval to click there.
    async fn open(view: impl Fn(u64) -> Page + Send + Sync + 'static) -> Self {
        let fixture = Fixture::new();
        {
            let mut state = fixture.state.lock().unwrap();
            state.top_level_only = true;
            state.redraw.view = Some(Arc::new(view));
            show(&mut state, 0);
        }
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
        Self {
            fixture,
            tab,
            snapshot,
        }
    }

    async fn call(&self, args: Value) -> Value {
        let (reply, cards) = self.fixture.call(1, args, "allow_30m").await;
        assert!(cards.is_empty(), "no approval is asked for: {cards:?}");
        reply
    }

    async fn stop(&self) -> Value {
        self.call(click(
            &self.tab,
            &self.snapshot,
            &reference(&self.snapshot, "Stop"),
        ))
        .await
    }

    fn state(&self) -> std::sync::MutexGuard<'_, DoubleState> {
        self.fixture.state.lock().unwrap()
    }

    fn pressed(&self) -> Vec<u64> {
        self.state()
            .commands
            .iter()
            .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
            .filter_map(|command| command["params"]["clickTarget"]["backendNodeId"].as_u64())
            .collect()
    }

    fn refused(&self, reply: &Value, says: &str) {
        assert_eq!(reply["outcome"], "refused", "{reply}");
        assert_eq!(reply["input_dispatched"], false, "{reply}");
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(remedy.contains(says), "{reply}");
        assert!(remedy.contains("Nothing was sent."), "{reply}");
        let state = self.state();
        assert!(state.inputs.is_empty(), "{:?}", state.inputs);
        assert!(!state.redraw.held, "the page keeps no focus after the call");
    }
}

#[tokio::test]
async fn reused_user_browser_entry_is_refused_without_dispatching_input() {
    let device = Devices::open(|generation| {
        let label = if generation == 0 {
            "Acme 12"
        } else {
            "Beta 24"
        };
        table(0, &[row(label, "Stop"), row("Cypress 3", "Stop")], None)
    })
    .await;
    // Giving the debugger focus reuses the same row for a different entry.
    let reply = device.stop().await;
    assert_eq!(reply["outcome"], "refused", "{reply}");
    assert_eq!(reply["reason"], "target_changed", "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(
        remedy.contains("Acme 12") && remedy.contains("Beta 24"),
        "{remedy}"
    );
    assert!(device.pressed().is_empty());
    assert!(device.state().inputs.is_empty());
}

#[tokio::test]
async fn reused_user_browser_entry_after_focus_does_not_clear_or_type() {
    let page = Devices::open(|generation| {
        let label = if generation < 2 { "Acme 12" } else { "Beta 24" };
        table(0, &[note(label), note("Cypress 3")], None)
    })
    .await;
    page.state().redraw.redraw_on_dom_focus = true;
    let (reply, _) = page
        .fixture
        .call(
            1,
            json!({"browser":"user","action":"type","tab":page.tab,
        "ref":reference(&page.snapshot, "Note"),"text":"desk","clear_first":true}),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["input_dispatched"], true, "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(
        remedy.contains("Acme 12") && remedy.contains("Beta 24") && remedy.contains("Don't repeat"),
        "{reply}"
    );
    let state = page.state();
    assert_eq!(state.inputs, ["DOM.focus"]);
    assert!(state.typed_value.is_empty());
}

#[tokio::test]
async fn a_row_replaced_when_the_page_gets_focus_is_clicked_in_its_new_place() {
    let page = Devices::open(|count| table(count, &devices(), None)).await;
    let reply = page.stop().await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(
        page.pressed(),
        [2004],
        "the button of the page's second view"
    );
    let state = page.state();
    assert_eq!(
        state.inputs,
        ["Input.dispatchMouseEvent", "Input.dispatchMouseEvent"]
    );
    assert_eq!(state.redraw.focused, 1, "the page got focus once");
    let holds: Vec<_> = state
        .commands
        .iter()
        .filter_map(|plan| plan["focus_hold"].as_str())
        .collect();
    assert_eq!(holds.first(), Some(&"begin"));
    assert_eq!(holds.last(), Some(&"end"));
    assert!(holds[1..holds.len() - 1].iter().all(|hold| *hold == "keep"));
    assert_eq!(state.redraw.released, 0, "the last plan ended the hold");
    let first = state
        .commands
        .iter()
        .find(|plan| plan["focus_hold"] == "begin")
        .unwrap();
    assert!(click_regressions::focus_only(first), "{first}");
    assert!(first["navigation_guard"]["settle"]["ms"].as_u64().unwrap() <= 2000);
}

#[tokio::test]
async fn press_guard_retries_a_redrawn_row_once() {
    let page = Devices::open(|count| table(u64::from(count > 1), &devices(), None)).await;
    page.state().redraw.stop_presses = 1;
    let reply = page.stop().await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(page.pressed(), [1004, 2004]);
    assert_eq!(
        page.state().inputs.len(),
        2,
        "only the second pair reached a control"
    );
}

#[tokio::test]
async fn press_guard_refuses_without_effect_after_two_stopped_attempts() {
    let page = Devices::open(|count| table(u64::from(count > 1), &devices(), None)).await;
    page.state().redraw.stop_presses = 2;
    let reply = page.stop().await;
    assert_eq!(reply["outcome"], "refused", "{reply}");
    assert_eq!(reply["reason"], "target_moved", "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
    assert_eq!(
        reply["remedy"],
        crate::tool_result::refusal_text::TARGET_MOVED
    );
    assert_eq!(page.pressed(), [1004, 2004]);
    assert!(page.state().inputs.is_empty());
}

#[tokio::test]
async fn press_guard_is_omitted_for_older_extension_contracts() {
    let page = Devices::open(|_| table(0, &devices(), None)).await;
    for revision in 42..=44 {
        page.state().extension_revision = Some(Some(revision));
        let reply = page.stop().await;
        assert_eq!(reply["outcome"], "ok", "{revision}: {reply}");
    }
    assert_eq!(page.pressed(), [1004, 1004, 1004]);
    assert!(page
        .state()
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .all(|step| step["params"]["clickTarget"]
            .get("approvedBackendNodeId")
            .is_none()));
}

#[tokio::test]
async fn an_older_extension_still_works_as_before_and_refuses_this_page() {
    let page = Devices::open(|count| table(count, &devices(), None)).await;
    page.state().extension_revision = Some(Some(38));
    let reply = page.stop().await;
    // Its last plan gives the page focus again, and the button is replaced
    // between that and the press.
    assert_eq!(reply["outcome"], "refused", "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert!(page.state().inputs.is_empty());
    assert!(page
        .state()
        .commands
        .iter()
        .all(|plan| plan.get("focus_hold").is_none() && plan["action"] != "release_focus"));

    let still = Devices::open(|_| table(0, &devices(), None)).await;
    still.state().extension_revision = Some(Some(38));
    let reply = still.stop().await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

#[tokio::test]
async fn the_new_row_is_found_after_the_rows_changed_their_order() {
    let page = Devices::open(|count| {
        let mut rows = vec![row("MacBook", "Stop"), row("Phone", "Stop")];
        if count > 0 {
            rows.reverse();
        }
        let mut page = table(count, &rows, None);
        if count > 0 {
            page.hit = 2014;
        }
        page
    })
    .await;
    let reply = page.stop().await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(
        page.pressed(),
        [2014],
        "the MacBook row, now the second one"
    );
}

#[tokio::test]
async fn a_row_that_is_gone_is_not_clicked() {
    let page = Devices::open(|count| {
        let rows = devices();
        table(count, if count == 0 { &rows } else { &rows[1..] }, None)
    })
    .await;
    let reply = page.stop().await;
    page.refused(
        &reply,
        "The page removed this button while the click was being prepared.",
    );
}

#[tokio::test]
async fn another_device_in_the_same_place_is_not_clicked() {
    let page = Devices::open(|count| {
        let label = if count == 0 { "MacBook" } else { "Office PC" };
        table(count, &[row(label, "Stop")], None)
    })
    .await;
    let reply = page.stop().await;
    page.refused(&reply, "while the click was being prepared");
}

#[tokio::test]
async fn two_equal_rows_are_never_chosen_between() {
    // Equal rows afterwards, and equal rows of which only one is left.
    for (before, after) in [(1, 2), (2, 1), (2, 2)] {
        let page = Devices::open(move |count| {
            let rows = vec![row("MacBook", "Stop"); if count == 0 { before } else { after }];
            table(count, &rows, None)
        })
        .await;
        let reply = page.stop().await;
        page.refused(
            &reply,
            "The page replaced this button while the click was being prepared",
        );
    }
}

#[tokio::test]
async fn a_renamed_button_is_not_clicked() {
    let page = Devices::open(|count| {
        let name = if count == 0 {
            "Stop"
        } else {
            "Remove for ever"
        };
        table(count, &[row("MacBook", name)], None)
    })
    .await;
    let reply = page.stop().await;
    page.refused(&reply, "The page removed this button");
}

#[tokio::test]
async fn a_new_button_with_another_effect_is_not_clicked_under_the_old_approval() {
    for (extra, attributes) in [
        // The same button now sends a payment, or a sign-in.
        (
            Some(json!(["autocomplete", "cc-number"])),
            json!(["type", "submit"]),
        ),
        (Some(json!(["type", "password"])), json!(["type", "submit"])),
        // It submits a plain form.
        (None, json!(["type", "submit"])),
        // It submits to another site.
        (
            None,
            json!(["type", "submit", "formaction", "https://other.example/"]),
        ),
    ] {
        let page = Devices::open(move |count| {
            let mut stop = row("MacBook", "Stop");
            if count == 0 {
                return table(count, &[stop], None);
            }
            stop.attributes = attributes.clone();
            table(count, &[stop], extra.clone())
        })
        .await;
        let reply = page.stop().await;
        page.refused(&reply, "the new one does something else");
    }
}

#[tokio::test]
async fn a_new_link_to_another_page_is_not_clicked() {
    for (href, target, allowed) in [
        ("/devices/1", None, true),
        ("/devices/2", None, false),
        ("/devices/1", Some("_blank"), false),
    ] {
        let page = Devices::open(move |count| {
            let mut stop = row("MacBook", "Stop");
            (stop.role, stop.tag) = ("link", "a");
            stop.attributes = if count == 0 {
                json!(["href", "/devices/1"])
            } else if let Some(target) = target {
                json!(["href", href, "target", target])
            } else {
                json!(["href", href])
            };
            table(count, &[stop], None)
        })
        .await;
        let reply = page.stop().await;
        if allowed {
            assert_eq!(reply["outcome"], "ok", "{reply}");
        } else {
            page.refused(&reply, "The page replaced this link");
        }
    }
}

#[tokio::test]
async fn a_page_that_replaces_the_button_again_gets_no_third_try() {
    let page = Devices::open(|count| table(count, &devices(), None)).await;
    page.state().redraw.redraw_at = (1..100).collect();
    let reply = page.stop().await;
    page.refused(&reply, "The page keeps replacing this button");
    assert_eq!(
        page.state().redraw.released,
        1,
        "the hold ends with the call"
    );
}

#[tokio::test]
async fn a_button_replaced_just_before_the_press_gets_the_page_ready_once_more() {
    let page = Devices::open(|count| table(count / 2, &devices(), None)).await;
    // Nothing changes when the page gets focus, and the final check in the
    // extension then finds another node.
    page.state().redraw.redraw_at = vec![7];
    let reply = page.stop().await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(page.pressed().len(), 2, "one press refused, one sent");
    let state = page.state();
    assert_eq!(state.inputs.len(), 2);
    assert_eq!(state.redraw.focused, 2, "a second full preparation");
}

#[tokio::test]
async fn a_lost_hold_starts_again_from_the_preparation() {
    // Measuring, four checks of the element and its position, and the input.
    for lost_after in 1..=7 {
        let page = Devices::open(|_| table(0, &devices(), None)).await;
        page.state().redraw.drop_hold_after = Some(lost_after);
        let reply = page.stop().await;
        assert_eq!(reply["outcome"], "ok", "{lost_after}: {reply}");
        let state = page.state();
        assert_eq!(state.redraw.focused, 2, "{lost_after}: {reply}");
        let prepared = |plan: &Value| plan["focus_hold"] == "begin";
        assert_eq!(
            state.commands.iter().filter(|plan| prepared(plan)).count(),
            2
        );
    }
}

#[tokio::test]
async fn a_screenshot_click_follows_the_row_too() {
    let page = Devices::open(|count| table(count, &devices(), None)).await;
    let image = page
        .call(json!({"browser":"user","action":"screenshot","tab":page.tab}))
        .await;
    let reply = page
        .call(json!({"browser":"user","action":"click_point","tab":page.tab,"snapshot_id":image["snapshot_id"],
            "point":{"x":0,"y":0},"image_width_px":image["image_width_px"],"image_height_px":image["image_height_px"],
            "intent":"stop the device","severity":{"tier":2,"credential":false,"financial":false}}))
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(page.pressed(), [2004]);
}

fn note(label: &'static str) -> Row {
    Row {
        label,
        name: "Note",
        role: "textbox",
        tag: "input",
        attributes: json!(["type", "text"]),
    }
}

#[tokio::test]
async fn typing_goes_to_the_field_that_replaced_the_first_one() {
    let page = Devices::open(|count| table(count, &[note("MacBook")], None)).await;
    let args = json!({"browser":"user","action":"type","tab":page.tab,
        "ref":reference(&page.snapshot, "Note"),"text":"desk"});
    let (reply, _) = page.fixture.call(1, args, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let state = page.state();
    assert_eq!(state.typed_value, "desk");
    assert_eq!(
        state.redraw.focused, 1,
        "one focus for all plans of the call"
    );
    let focused: Vec<_> = state
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .filter(|command| command["method"] == "DOM.focus")
        .map(|command| command["params"]["backendNodeId"].clone())
        .collect();
    assert_eq!(
        focused,
        [json!(2004)],
        "the first field never gets the caret"
    );
}

#[tokio::test]
async fn typing_refuses_a_field_that_became_another_one() {
    for after in ["Phone", "MacBook"] {
        let page = Devices::open(move |count| {
            let mut field = note(if count == 0 { "MacBook" } else { after });
            if count > 0 && after == "MacBook" {
                field.attributes = json!(["type", "password"]);
            }
            table(count, &[field], None)
        })
        .await;
        let args = json!({"browser":"user","action":"type","tab":page.tab,
            "ref":reference(&page.snapshot, "Note"),"text":"desk"});
        let (reply, _) = page.fixture.call(1, args, "allow_30m").await;
        page.refused(&reply, "this field while the typing was being prepared");
    }
}

#[tokio::test]
async fn the_page_has_no_emulated_focus_while_a_card_waits_or_after_a_refusal() {
    // This click needs its own approval, so a card comes up first.
    let page = Devices::open(|count| table(count, &devices(), None)).await;
    let mut args = click(
        &page.tab,
        &page.snapshot,
        &reference(&page.snapshot, "Stop"),
    );
    args["severity"]["tier"] = json!(4);
    let before = page.state().commands.len();
    let (reply, cards) = page.fixture.call(1, args.clone(), "deny").await;
    assert_eq!(cards.len(), 1);
    assert_eq!(reply["reason"], "consent_declined", "{reply}");
    assert!(page.state().commands[before..]
        .iter()
        .all(|plan| plan.get("focus_hold").is_none()));
    let (reply, cards) = page.fixture.call(1, args, "allow_30m").await;
    assert_eq!(cards.len(), 1);
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

#[tokio::test]
async fn a_missing_node_names_chromes_command_and_message_without_page_text() {
    for (message, shown) in [
        ("No node with given id found", "No node with given id found"),
        (
            "'DOM.getContentQuads' wasn't found",
            "'DOM.getContentQuads' wasn't found",
        ),
        (
            "Cannot access contents of url \"https://mail.example/private\"",
            "error -32000",
        ),
        ("Failed at https://mail.example/private now", "error -32000"),
    ] {
        let page = Devices::open(|_| table(0, &devices(), None)).await;
        page.state().fail_method = Some(("DOM.getContentQuads", -32000, message.into()));
        let reply = page.stop().await;
        assert_eq!(reply["reason"], "cdp_error", "{reply}");
        assert_eq!(
            reply["detail"],
            json!({"method":"DOM.getContentQuads","code":-32000,"message":shown})
        );
        assert_eq!(reply["remedy"], CDP_ERROR_REMEDY);
        assert!(page.state().inputs.is_empty());
        assert!(crate::browser::validate_user_browser_result("click", &reply).is_ok());
    }
}

#[test]
fn a_command_the_extension_sent_itself_is_named_only_in_chromes_own_form() {
    let error = |method: &str, message: &str| {
        command_error(&json!({"method":method,"code":-32601,"message":message}))
    };
    assert_eq!(
        error("Fetch.enable", "'Fetch.enable' wasn't found"),
        Some(
            json!({"method":"Fetch.enable","code":-32601,"message":"'Fetch.enable' wasn't found"})
        )
    );
    assert_eq!(error("https://mail.example/private", "text"), None);
    assert_eq!(command_error(&Value::Null), None);
}

#[tokio::test]
async fn a_key_press_follows_the_row_too() {
    let page = Devices::open(|count| table(count, &devices(), None)).await;
    let args = json!({"browser":"user","action":"press_key","tab":page.tab,
        "snapshot_id":page.snapshot["snapshot_id"],
        "ref":reference(&page.snapshot, "Stop"),"key":"escape"});
    let (reply, _) = page.fixture.call(1, args, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let state = page.state();
    assert_eq!(state.redraw.focused, 1);
    let bound = state
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .find_map(|command| command["params"]["focusBackendNodeId"].as_u64());
    assert_eq!(bound, Some(2004));
}

/// Press Enter on `name` of a page that shows `before`, and `after` from the
/// moment it gets focus.
async fn enter(name: &str, before: Page, after: Page) -> (Devices, Value) {
    let views = Mutex::new([Some(before), Some(after)]);
    let page =
        Devices::open(move |count| views.lock().unwrap()[count as usize].take().unwrap()).await;
    let args = json!({"browser":"user","action":"press_key","tab":page.tab,
        "snapshot_id":page.snapshot["snapshot_id"],
        "ref":reference(&page.snapshot, name),"key":"enter"});
    let (reply, _) = page.fixture.call(1, args, "allow_30m").await;
    (page, reply)
}

#[tokio::test]
async fn enter_opens_only_the_address_the_link_had() {
    let link = |generation, href: &str| {
        let mut stop = row("MacBook", "Stop");
        (stop.role, stop.tag) = ("link", "a");
        stop.attributes = json!(["href", href]);
        table(generation, &[stop], None)
    };
    // The page replaces the link, or only changes its address.
    for generation in [1, 0] {
        let (_, reply) = enter(
            "Stop",
            link(0, "/devices/1"),
            link(generation, "/devices/1"),
        )
        .await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        let (page, reply) = enter(
            "Stop",
            link(0, "/devices/1"),
            link(generation, "/devices/2/delete"),
        )
        .await;
        assert_eq!(reply["outcome"], "refused", "{reply}");
        assert_eq!(reply["input_dispatched"], false, "{reply}");
        assert!(page.state().inputs.is_empty());
        let says = if generation == 1 {
            "the new one does something else"
        } else {
            "Enter would now open another address"
        };
        assert!(reply["remedy"].as_str().unwrap().contains(says), "{reply}");
    }
}

#[tokio::test]
async fn enter_in_a_field_sends_its_form_only_to_the_address_it_had() {
    let form = |action: &str| {
        let mut page = table(0, &[note("MacBook")], None);
        let nodes = page.dom["nodes"].as_array_mut().unwrap();
        let form = nodes.iter_mut().find(|node| node["localName"] == "form");
        form.unwrap()["attributes"] = json!(["method", "post", "action", action]);
        page
    };
    let (page, reply) = enter("Note", form("/devices"), form("/devices/delete")).await;
    assert_eq!(reply["outcome"], "refused", "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert!(page.state().inputs.is_empty());
}

#[test]
fn only_giving_the_page_focus_counts_as_nothing_sent() {
    let plan = |commands: Value| json!({"action":"cdp","focus_hold":"begin","commands":commands});
    let focus = input::focus_emulation();
    assert!(!mutating_plan(&plan(json!([focus]))));
    assert!(mutating_plan(&plan(json!([
        focus,
        command("DOM.focus", json!({}))
    ]))));
    let mut last = plan(json!([focus]));
    last["focus_hold"] = json!("end");
    assert!(mutating_plan(&last));
    assert!(!mutating_plan(&json!({"action":"release_focus","tab":"t"})));
}
