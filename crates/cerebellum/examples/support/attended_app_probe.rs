//! Attended measurements against the app-use probe's single owned document.

use super::read_state_outline;
use serde_json::{json, Value};
use std::future::Future;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const TARGET: &str = "com.apple.TextEdit";
const WITNESS_LIMIT: Duration = Duration::from_secs(3);
const WATCH_INTERVAL: Duration = Duration::from_millis(2);
const QUIET: Duration = Duration::from_millis(cerebellum::budgets::LATE_ACTIVATION_WATCH_MS + 100);
const TYPE_CHARS: usize = 240;
const DRAG_POSTS: u64 = 3;
/// How long the ruler may take to appear in a read after its press.
const RULER_LIMIT: Duration = Duration::from_secs(3);
const REPORT_BYTES: usize = 300;
const REPORT_END_BYTES: usize = 400;
/// After a restore that took too long, the module measures the next one only
/// once a minute, and refuses a picture that needs the front until then. This
/// leaves room for two such measurements.
pub(super) const PICTURE_WAIT: Duration = Duration::from_secs(150);
const PICTURE_INTERVAL: Duration = Duration::from_secs(5);

pub(super) fn large_document() -> String {
    let paragraph = "A scratch paragraph created for the TextEdit change-report check.\\par\n";
    format!("{{\\rtf1\\ansi\n{}}}", paragraph.repeat(4096))
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceKeyState(table: i32, key: u16) -> bool;
    fn CGEventSourceFlagsState(table: i32) -> u64;
    fn CGEventSourceButtonState(table: i32, button: u32) -> bool;
}

const PUBLIC_TABLES: [i32; 2] = [0, 1];

fn button_down(table: i32) -> bool {
    // Both public state tables accept the left button (0); reading posts no event.
    unsafe { CGEventSourceButtonState(table, 0) }
}

fn held_input() -> [Value; 2] {
    PUBLIC_TABLES.map(|table| {
        // The private state table is not queryable. The two public tables
        // report macOS virtual keycodes, not typed characters or their target.
        let keys: Vec<_> = (0..128)
            .filter(|key| unsafe { CGEventSourceKeyState(table, *key) })
            .collect();
        let flags = unsafe { CGEventSourceFlagsState(table) };
        json!({"table": table, "keys": keys, "modifiers": flags & 0x9e0000, "left_button": button_down(table)})
    })
}

fn clear(state: &[Value; 2]) -> bool {
    state.iter().all(|table| {
        table["keys"] == json!([]) && table["modifiers"] == 0 && table["left_button"] == false
    })
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

pub(super) fn reply_evidence(reply: &Value) -> Value {
    json!({
        "outcome": reply["outcome"], "reason": reply["reason"],
        "effect_status": reply["effect_status"], "posts_returned": reply["posts_returned"],
        "fronting": reply["fronting"], "detail": reply["detail"], "remedy": reply["remedy"],
    })
}

async fn witness<T>(
    notify: oneshot::Sender<()>,
    mut observe: impl FnMut() -> Option<T>,
) -> Option<T> {
    let start = Instant::now();
    while start.elapsed() < WITNESS_LIMIT && !notify.is_closed() {
        if let Some(value) = observe() {
            return notify.send(()).ok().map(|()| value);
        }
        tokio::time::sleep(WATCH_INTERVAL).await;
    }
    // Dropping the sender also requests Cancel, to stop a call that stalled
    // before its witness. That cannot count as a mid-sequence observation.
    None
}

/// A pointer call that was cancelled between its first and its last post. The
/// call is answered at once: with the count of its posts if it had just ended,
/// or, while it still ends, with what is certain: something was sent, and no
/// button is held.
fn cancelled_midstream(reply: &Value, full_posts: u64) -> bool {
    match reply["outcome"].as_str() {
        Some("cancelled") => reply["posts_returned"]
            .as_u64()
            .is_some_and(|posts| (1..full_posts).contains(&posts)),
        Some("dispatch_outcome_unknown") => {
            let detail = &reply["detail"];
            detail["reason"] == "cancelled"
                && detail["dispatched"] == true
                && detail["held_state"] == "none_held"
        }
        _ => false,
    }
}

/// A typing call that ended as stopped, with `chars` of the text in the
/// document. A stop after the first key event can't say what the application
/// received, so its outcome is unknown and its remedy gives the count.
fn cancelled_typing(reply: &Value, chars: usize) -> bool {
    if reply["outcome"] == "cancelled" {
        return chars == 0 && reply["posts_returned"].as_u64().unwrap_or(0) == 0;
    }
    let sent = reply["remedy"].as_str().and_then(|remedy| {
        let (_, rest) = remedy.split_once("was stopped after ")?;
        let (count, rest) = rest.split_once(' ')?;
        rest.starts_with("key event").then_some(())?;
        count.parse::<usize>().ok()
    });
    reply["outcome"] == "dispatch_outcome_unknown"
        && reply["detail"]["reason"] == "cancelled"
        && reply["detail"]["held_state"] == "none_held"
        && sent.is_some_and(|sent| (1..2 * TYPE_CHARS).contains(&sent))
        && chars < TYPE_CHARS
}

fn finish_cancel(witnessed: bool, confirmed: bool, released: bool) -> i32 {
    if !released {
        eprintln!("FAIL held input is still reported; stop the run and release any physically held key or button");
        1
    } else if !witnessed {
        eprintln!("UNMEASURABLE: Cancel was not witnessed during the live sequence");
        2
    } else if !confirmed {
        eprintln!("FAIL the terminal reply or final read did not confirm partial cancellation");
        1
    } else {
        println!("PASS correlated Cancel interrupted a live sequence; public input state is clear");
        0
    }
}

pub(super) async fn cancel_type<F: Future<Output = Value>>(
    safe_to_start: impl Fn() -> bool,
    text_length: impl Fn() -> Result<usize, String>,
    call: impl FnOnce(Value, oneshot::Receiver<()>) -> F,
) -> i32 {
    let before = held_input();
    if !safe_to_start() || !clear(&before) || text_length() != Ok(0) {
        eprintln!("UNMEASURABLE: need an empty owned TextEdit and no held input");
        return 2;
    }
    let (notify, trigger) = oneshot::channel();
    let (reply, at_cancel) = tokio::join!(
        call(
            json!({"target": TARGET, "text": "x".repeat(TYPE_CHARS)}),
            trigger
        ),
        witness(notify, || text_length()
            .ok()
            .filter(|len| (1..TYPE_CHARS).contains(len))),
    );
    let after = held_input();
    let final_length = safe_to_start().then(|| text_length().ok()).flatten();
    println!(
        "RECORD cancel_type {}",
        json!({
            "sent_chars": TYPE_CHARS, "chars_at_cancel": at_cancel, "final_chars": final_length,
            "before": before, "after": after, "reply": reply_evidence(&reply),
        })
    );
    finish_cancel(
        at_cancel.is_some(),
        final_length.is_some_and(|chars| cancelled_typing(&reply, chars)),
        clear(&after),
    )
}

pub(super) struct PointerImage {
    id: String,
    width: u64,
    height: u64,
}

impl PointerImage {
    pub(super) fn from_reply(reply: &Value) -> Option<Self> {
        let image = reply.get("image")?;
        let id = image.get("image_id")?.as_str()?.to_owned();
        let width = image.get("width_px")?.as_u64()?;
        let height = image.get("height_px")?.as_u64()?;
        (reply["outcome"] == "completed" && !id.is_empty() && width >= 200 && height >= 200)
            .then_some(Self { id, width, height })
    }

    fn drag(&self) -> Value {
        // Stay in the editor content, away from title, scroll and window controls.
        json!({"image_id": self.id, "from": {"x": self.width / 3, "y": self.height / 2},
            "to": {"x": self.width / 2, "y": self.height * 2 / 3}})
    }

    fn click(&self) -> Value {
        json!({"image_id": self.id, "x": self.width / 2, "y": self.height / 2})
    }
}

/// Wait for a picture of the scratch window that shows it, asking at most every
/// [`PICTURE_INTERVAL`]. `None` when none came or the desk changed.
pub(super) async fn first_picture<F: Future<Output = Value>>(
    safe_to_start: impl Fn() -> bool,
    call: impl Fn(Value) -> F,
) -> Option<PointerImage> {
    let started = tokio::time::Instant::now();
    // macOS 27 keeps a clear Dock window over the display, and then a picture
    // of an app in the background needs the app in front for a moment. An agent
    // gets its picture the same way.
    let mut bring_to_front = false;
    let mut refusals: Vec<Value> = Vec::new();
    while safe_to_start() && started.elapsed() <= PICTURE_WAIT {
        let asked = tokio::time::Instant::now();
        let reply = call(
            json!({"target": TARGET, "include_image": true, "bring_to_front": bring_to_front}),
        )
        .await;
        if let Some(image) = PointerImage::from_reply(&reply) {
            return Some(image);
        }
        let unavailable = &reply["image_unavailable"]["reason"];
        bring_to_front = unavailable == "window_covered_may_be_stale";
        let refusal = json!({
            "outcome": reply["outcome"], "reason": reply["reason"],
            "image_unavailable": unavailable,
            "not_fronted_reason": reply["fronting"]["not_fronted_reason"],
            "width": reply["image"]["width_px"], "height": reply["image"]["height_px"],
        });
        if !refusals.contains(&refusal) {
            println!("Picture refused after {:?}: {refusal}", started.elapsed());
            for timing in cerebellum::desk_probe::take_fronting_timings() {
                println!("{}", json!(timing.record_lines(refusals.len())));
            }
            refusals.push(refusal);
        }
        tokio::time::sleep_until(asked + PICTURE_INTERVAL).await;
    }
    eprintln!(
        "UNMEASURABLE: no visible image of the owned scratch window after {:?}",
        started.elapsed()
    );
    None
}

pub(super) async fn cancel_drag<F: Future<Output = Value>>(
    safe_to_start: impl Fn() -> bool,
    image: PointerImage,
    call: impl FnOnce(Value, oneshot::Receiver<()>) -> F,
) -> i32 {
    let before = held_input();
    if !safe_to_start() || !clear(&before) {
        eprintln!("UNMEASURABLE: need the owned editor, original foreground and no held input");
        return 2;
    }
    let (notify, trigger) = oneshot::channel();
    let started = Instant::now();
    let (reply, at_cancel) = tokio::join!(
        call(image.drag(), trigger),
        witness(notify, || {
            let left_button = PUBLIC_TABLES.map(button_down);
            left_button
                .into_iter()
                .any(|down| down)
                .then(|| json!({"ms": millis(started.elapsed()), "left_button": left_button}))
        }),
    );
    let after = held_input();
    println!(
        "RECORD cancel_drag {}",
        json!({
            "button_at_cancel": at_cancel, "full_posts": DRAG_POSTS, "before": before,
            "after": after, "reply": reply_evidence(&reply),
        })
    );
    finish_cancel(
        at_cancel.is_some(),
        safe_to_start() && cancelled_midstream(&reply, DRAG_POSTS),
        clear(&after),
    )
}

pub(super) fn control_id(outline: &str, role: &str, title: &str) -> Option<String> {
    let mut ids = outline.lines().filter_map(|line| {
        let (id, description) = line.trim_start().split_once(' ')?;
        let label = description.strip_prefix(role)?.strip_prefix(' ')?;
        let label = if label.starts_with('(') {
            label.split_once(") ")?.1
        } else {
            label
        };
        let rest = label.strip_prefix(title)?.trim();
        // A closed-menu count may follow its title; a longer title is not the control.
        (rest.is_empty() || rest.starts_with('[')).then(|| id.to_owned())
    });
    let id = ids.next()?;
    ids.next().is_none().then_some(id)
}

fn whole_read(reply: &Value) -> bool {
    reply["unreadable_subtrees"].as_u64() == Some(0)
        && (reply.get("truncation").is_none() || reply["truncation"]["omitted_elements"] == 0)
}

fn ruler_element(reply: &Value) -> Option<&str> {
    read_state_outline(reply)?.lines().find_map(|line| {
        let line = line
            .trim_start()
            .trim_start_matches("+ ")
            .trim_start_matches("~ ");
        let (_, description) = line.split_once(' ')?;
        (description == "ruler" || description.starts_with("ruler ")).then_some(description)
    })
}

fn ruler_menu_item(outline: &str) -> Option<(String, bool)> {
    match (
        control_id(outline, "menu item", "Show Ruler"),
        control_id(outline, "menu item", "Hide Ruler"),
    ) {
        (Some(id), None) => Some((id, false)),
        (None, Some(id)) => Some((id, true)),
        _ => None,
    }
}

async fn read_ruler_menu<F: Future<Output = Value>>(
    safe_to_start: &impl Fn() -> bool,
    call: &impl Fn(&'static str, Value) -> F,
) -> Option<(String, bool)> {
    if !safe_to_start() {
        return None;
    }
    let menu = call(
        "computer.read_state",
        json!({"target": TARGET, "zoom": "menubar"}),
    )
    .await;
    let menu_text = read_state_outline(&menu).unwrap_or_default();
    if let Some(item) = ruler_menu_item(menu_text) {
        return Some(item);
    }
    let format = control_id(menu_text, "menu bar item", "Format")?;
    if !safe_to_start() {
        return None;
    }
    let format = call(
        "computer.read_state",
        json!({"target": TARGET, "zoom": format}),
    )
    .await;
    read_state_outline(&format).and_then(ruler_menu_item)
}

async fn hidden_ruler_baseline<F: Future<Output = Value>>(
    safe_to_start: &impl Fn() -> bool,
    call: &impl Fn(&'static str, Value) -> F,
) -> Option<(String, Value)> {
    if !safe_to_start() {
        return None;
    }
    let mut before = call("computer.read_state", json!({"target": TARGET})).await;
    let (mut id, title_says_shown) = read_ruler_menu(safe_to_start, call).await.or_else(|| {
        eprintln!("UNMEASURABLE: the scratch rich-text document has no uniquely addressable Show Ruler or Hide Ruler menu item");
        None
    })?;
    eprintln!(
        "Scratch ruler before preparation: menu={}, read outcome={}, outline present={}, ruler element={:?}",
        if title_says_shown { "Hide Ruler" } else { "Show Ruler" }, before["outcome"],
        read_state_outline(&before).is_some(), ruler_element(&before)
    );
    // The window decides: TextEdit updates the menu item's title only when the
    // menu opens, so a new document with a ruler still offers "Show Ruler".
    if ruler_element(&before).is_some() {
        if !safe_to_start() {
            return None;
        }
        // Hide the ruler TextEdit opened by default, then read the window and
        // the menu again rather than reuse the old menu ID.
        let hide = call(
            "computer.press_element",
            json!({"target": TARGET, "element_id": id}),
        )
        .await;
        tokio::time::sleep(QUIET).await;
        if hide["outcome"] != "completed" || !safe_to_start() {
            eprintln!(
                "UNMEASURABLE: could not hide the scratch ruler; the menu item's reply {}",
                reply_evidence(&hide)
            );
            return None;
        }
        before = call("computer.read_state", json!({"target": TARGET})).await;
        let Some((show_id, _)) = read_ruler_menu(safe_to_start, call).await else {
            eprintln!(
                "UNMEASURABLE: the ruler's menu item was not available after the scratch ruler was hidden"
            );
            return None;
        };
        id = show_id;
    }
    if read_state_outline(&before).is_none() || ruler_element(&before).is_some() {
        eprintln!(
            "UNMEASURABLE: need a baseline with the scratch ruler hidden; read outcome={}, reason={}, outline present={}, ruler element={:?}",
            before["outcome"], before["reason"], read_state_outline(&before).is_some(), ruler_element(&before)
        );
        return None;
    }
    Some((id, before))
}

/// The first bytes of a report, whole characters only.
fn report_start(reply: &Value) -> Option<&str> {
    let text = reply["state_text"].as_str()?;
    let mut end = text.len().min(REPORT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Some(&text[..end])
}

/// The last bytes of a report, whole characters only.
fn report_end(reply: &Value) -> Option<&str> {
    let text = reply["state_text"].as_str()?;
    let mut start = text.len().saturating_sub(REPORT_END_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    Some(&text[start..])
}

/// The ids a report names as removed.
fn removed_ids(reply: &Value) -> Vec<&str> {
    reply["state_text"]
        .as_str()
        .into_iter()
        .flat_map(str::lines)
        .find_map(|line| line.strip_prefix("Removed element IDs: "))
        .into_iter()
        .flat_map(|ids| ids.split(", "))
        .collect()
}

/// The line that shows element `id` in an outline, without its indentation.
fn element_line<'a>(outline: &'a str, id: &str) -> Option<&'a str> {
    outline.lines().map(str::trim_start).find(|line| {
        line.strip_prefix(id)
            .is_some_and(|rest| rest.starts_with(' '))
    })
}

/// One look of the wait after the press, with what differed from the read
/// before the press. The text is the scratch document's own.
fn look_record(look: &cerebellum::desk_probe::MenuLook, pressed: Instant) -> Value {
    json!({
        "at_ms": millis(look.began.saturating_duration_since(pressed)),
        "took_ms": millis(look.took),
        "differs": look.differs, "menus_differ": look.menus_differ, "same_as_look_before": look.same_as_before,
        "ended_wait": look.ended, "elements": look.lines, "menu_open": look.menu_open,
        "item_before": look.item_before, "item_now": look.item_line,
        "differences": look.differences.iter().map(|difference| json!({
            "id": difference.id, "before": difference.before, "now": difference.now,
            "in_menu": difference.menu, "refusing": difference.refusing,
        })).collect::<Vec<_>>(),
    })
}

/// Whether a report tells the agent to read again: the application was still
/// changing, or the read after the press did not show what the press changed.
fn says_more_may_follow(reply: &Value) -> bool {
    reply["state_text"].as_str().is_some_and(|text| {
        text.contains("still changing") || text.contains("read after the press did not show")
    })
}

/// How long after `pressed` the ruler was first in a read, and which read that
/// was: the press's own, or one of the reads that follow it at once.
async fn ruler_first_seen<F: Future<Output = Value>>(
    pressed: tokio::time::Instant,
    press: &Value,
    safe_to_start: &impl Fn() -> bool,
    call: &impl Fn(&'static str, Value) -> F,
) -> Value {
    if ruler_element(press).is_some() {
        return json!({"ms": millis(pressed.elapsed()), "read": "press_report"});
    }
    while pressed.elapsed() < RULER_LIMIT && safe_to_start() {
        let read = call("computer.read_state", json!({"target": TARGET})).await;
        if ruler_element(&read).is_some() {
            return json!({"ms": millis(pressed.elapsed()), "read": "read_state"});
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Value::Null
}

pub(super) async fn fronted_press<F: Future<Output = Value>>(
    pid: u32,
    safe_to_start: impl Fn() -> bool,
    call: impl Fn(&'static str, Value) -> F,
) -> i32 {
    let Some((id, before)) = hidden_ruler_baseline(&safe_to_start, &call).await else {
        return 2;
    };
    tokio::time::sleep(Duration::from_secs(2)).await;
    if !safe_to_start() {
        return 2;
    }
    let _ = cerebellum::desk_probe::take_fronting_timings();
    cerebellum::desk_probe::begin_menu_looks();
    let pressed = tokio::time::Instant::now();
    let press = call(
        "computer.press_element",
        json!({"target": TARGET, "element_id": id}),
    )
    .await;
    let press_call_ms = millis(pressed.elapsed());
    for (index, look) in cerebellum::desk_probe::take_menu_looks().iter().enumerate() {
        println!(
            "RECORD fronted_press look {} {}",
            index + 1,
            look_record(look, pressed.into_std())
        );
    }
    let first_seen = ruler_first_seen(pressed, &press, &safe_to_start, &call).await;
    tokio::time::sleep(QUIET).await;
    let front = take_timing(pid);
    if !safe_to_start() {
        eprintln!(
            "UNMEASURABLE: after press the original foreground or scratch ownership was lost"
        );
        return 2;
    }
    let after = call("computer.read_state", json!({"target": TARGET})).await;
    // An id that is back here was gone only while the application was in
    // front, so the front removed it and not the command.
    for id in removed_ids(&press) {
        println!(
            "RECORD fronted_press removed {}",
            json!({
                "id": id,
                "line_before_press": read_state_outline(&before).and_then(|text| element_line(text, id)),
                "line_after_return": read_state_outline(&after).and_then(|text| element_line(text, id)),
            })
        );
    }
    let item_after = read_ruler_menu(&safe_to_start, &call).await;
    println!(
        "RECORD fronted_press item {}",
        json!({
            "pressed_id": id,
            "id_after_return": item_after.as_ref().map(|(id, _)| id),
            "title_after_return": item_after.as_ref().map(|(_, shown)| if *shown { "Hide Ruler" } else { "Show Ruler" }),
        })
    );
    let front_ms = front.as_ref().and_then(|timing| timing.confirmed_front_ms);
    let full_effect = whole_read(&after) && ruler_element(&after).is_some();
    let ruler_in_report = ruler_element(&press).is_some();
    // The ruler can come after the reply's time is up. The reply must then say
    // that more may follow.
    let says_more_may_follow = says_more_may_follow(&press);
    let report_effect = whole_read(&press) && (ruler_in_report || says_more_may_follow);
    println!(
        "RECORD fronted_press {}",
        json!({
            "control": "Show Ruler", "confirmed_front_ms": front_ms, "reply": reply_evidence(&press),
            "state_report": press["state_report"], "report_unreadable_subtrees": press["unreadable_subtrees"],
            "report_truncation": press["truncation"], "baseline_lines": read_state_outline(&before).map(|s| s.lines().count()),
            "ruler_in_press_report": ruler_in_report,
            "says_more_may_follow": says_more_may_follow,
            "ruler_in_complete_followup": full_effect,
            "followup_outcome": after["outcome"], "followup_ruler_element": ruler_element(&after),
            "press_call_ms": press_call_ms, "ruler_first_seen": first_seen,
            "report_start": report_start(&press), "report_end": report_end(&press),
        })
    );
    if front_ms.is_none() || press["outcome"] != "completed" || !full_effect {
        eprintln!("UNMEASURABLE: need a confirmed fronted press and a complete follow-up showing the ruler; a background-only press does not count");
        2
    } else if !report_effect {
        eprintln!(
            "FAIL the fronted change report neither showed the ruler nor said that more may follow"
        );
        1
    } else {
        println!("PASS the fronted change report omitted no elements, and it showed the ruler or said that more may follow");
        0
    }
}

/// Every front of the scratch app since the last call, in order. A call may
/// front once only to measure the restore, and then once more to act.
fn take_timings(pid: u32) -> Vec<cerebellum::desk_probe::FrontingTiming> {
    let mut timings = cerebellum::desk_probe::take_fronting_timings();
    timings.retain(|timing| timing.target_pid == pid);
    timings
}

/// The last front, which is the one that acted.
fn take_timing(pid: u32) -> Option<cerebellum::desk_probe::FrontingTiming> {
    take_timings(pid).pop()
}

/// What each sequence since the last call left in the idle history. A gesture
/// that posted records its own posts instead and does not appear here.
fn marker_ends() -> Vec<Value> {
    cerebellum::computer::dispatch::marker_probe::take()
        .into_iter()
        .map(|end| {
            json!({
                "carried": end.cleared_by.is_none(),
                "cleared_by": end.cleared_by.map(|why| format!("{why:?}")),
                "marker_after_idle_read_ms": millis(end.marker_at.saturating_duration_since(end.reading_began)),
                "decided_after_marker_ms": millis(end.decided_at.saturating_duration_since(end.marker_at)),
                "tap_live": end.evidence.observer_live,
                "deliberate_idle": format!("{:?}", end.evidence.deliberate_idle),
            })
        })
        .collect()
}

fn confirmed_at(timing: &cerebellum::desk_probe::FrontingTiming) -> Option<Instant> {
    Some(timing.front_requested_at? + Duration::from_secs_f64(timing.confirmed_front_ms? / 1000.0))
}

/// Whether a click was sent and finished. A click that was refused or failed
/// has a time too, so the times alone don't say that one was made.
fn clicked(reply: &Value) -> bool {
    reply["outcome"] == "completed"
}

pub(super) async fn takeover_timing<F: Future<Output = Value>>(
    pid: u32,
    safe_to_start: impl Fn() -> bool,
    mut image: PointerImage,
    call: impl Fn(&'static str, Value) -> F,
) -> i32 {
    if !safe_to_start() || !clear(&held_input()) {
        return 2;
    }
    let _ = take_timing(pid);
    let _ = marker_ends();
    let started = Instant::now();
    let cold = call("computer.takeover_click", image.click()).await;
    let cold_call_ms = millis(started.elapsed());
    tokio::time::sleep(QUIET).await;
    let mut cold_fronts = take_timings(pid);
    let fronts_confirmed_ms: Vec<_> = cold_fronts
        .iter()
        .map(|timing| timing.confirmed_front_ms)
        .collect();
    let cold_front = cold_fronts.pop();
    let front_ms = cold_front
        .as_ref()
        .and_then(|timing| timing.confirmed_front_ms.or(timing.late_landing_ms));
    println!(
        "RECORD takeover_cold {}",
        json!({
            "call_ms": cold_call_ms, "confirmed_front_ms": cold_front.as_ref().and_then(|timing| timing.confirmed_front_ms),
            "late_landing_ms": cold_front.as_ref().and_then(|timing| timing.late_landing_ms),
            "fronts_confirmed_ms": fronts_confirmed_ms, "over_300_ms": front_ms.map(|ms| ms > 300.0), "reply": reply_evidence(&cold),
        })
    );
    let mut measured = 0;
    let mut all_clicked = clicked(&cold);
    for delay_ms in [280_u64, 500, 750] {
        if !safe_to_start() || !clear(&held_input()) {
            eprintln!(
                "UNMEASURABLE: front, ownership or held input changed; no further click attempted"
            );
            return 2;
        }
        let front = call(
            "computer.read_state",
            json!({"target": TARGET, "include_image": true, "bring_to_front": true}),
        )
        .await;
        let front_timing = take_timing(pid);
        let own_front_marker = marker_ends();
        let Some(at) = front_timing.as_ref().and_then(confirmed_at) else {
            println!(
                "RECORD takeover_after_front {}",
                json!({"scheduled_ms": delay_ms, "own_front": reply_evidence(&front), "unmeasurable": "own front not confirmed"})
            );
            tokio::time::sleep(QUIET).await;
            continue;
        };
        if let Some(new_image) = PointerImage::from_reply(&front) {
            image = new_image;
        }
        tokio::time::sleep_until(tokio::time::Instant::from_std(
            at + Duration::from_millis(delay_ms),
        ))
        .await;
        if !safe_to_start() || !clear(&held_input()) {
            eprintln!("UNMEASURABLE: front, ownership or held input changed before timed click");
            return 2;
        }
        let click_ms = millis(at.elapsed());
        let click = call("computer.takeover_click", image.click()).await;
        let click_marker = marker_ends();
        println!(
            "RECORD takeover_after_front {}",
            json!({
                "scheduled_ms": delay_ms, "click_started_ms": click_ms,
                "own_front": reply_evidence(&front), "click": reply_evidence(&click),
                "not_idle": click["outcome"] == "not_idle",
                "own_front_marker": own_front_marker, "click_marker": click_marker,
            })
        );
        measured += usize::from(click_ms <= delay_ms as f64 + 50.0);
        all_clicked &= clicked(&click);
        tokio::time::sleep(QUIET).await;
        let _ = take_timing(pid);
        let _ = marker_ends();
    }
    println!(
        "RECORD takeover_summary confirmed_cold={} timed_clicks={measured}/3",
        front_ms.is_some()
    );
    if !all_clicked {
        eprintln!("FAIL a takeover click did not complete; its record above has the outcome");
        1
    } else if safe_to_start() && clear(&held_input()) && front_ms.is_some() && measured == 3 {
        0
    } else {
        2
    }
}

fn find_bar(reply: &Value) -> bool {
    read_state_outline(reply).is_some_and(|outline| {
        outline.lines().any(|line| {
            line.contains("search field")
                || (line.contains("text field")
                    && (line.contains("Find") || line.contains("Search")))
        })
    })
}

pub(super) async fn first_chord<F: Future<Output = Value>>(
    restarted: bool,
    safe_to_start: impl Fn() -> bool,
    baseline: &Value,
    call: impl Fn(&'static str, Value) -> F,
) -> i32 {
    if !safe_to_start() || find_bar(baseline) {
        eprintln!("UNMEASURABLE: need an owned TextEdit with the find bar closed");
        return 2;
    }
    let _ = cerebellum::desk_probe::take_fronting_timings();
    // Command-F must open the Find bar, not replace the selection through accessibility.
    let first = call(
        "computer.keys",
        json!({"target": TARGET, "keys": ["command", "f"]}),
    )
    .await;
    tokio::time::sleep(QUIET).await;
    if !safe_to_start() {
        return 2;
    }
    let after = call("computer.read_state", json!({"target": TARGET})).await;
    let sent = first["posts_returned"].as_u64();
    let effect = find_bar(&after);
    let fronts = cerebellum::desk_probe::take_fronting_timings().len();
    println!(
        "RECORD first_chord {}",
        json!({
            "restart": restarted, "fronts": fronts, "reply": reply_evidence(&first), "find_bar_in_followup": effect,
            "find_bar_readable": after["outcome"] == "completed",
        })
    );
    if first["fronting"]["purpose"] != "needs_front" || after["outcome"] != "completed" {
        eprintln!("UNMEASURABLE: did not exercise a readable needs-front chord");
        2
    // Both send in this one call. Without a history the app is fronted once
    // more before that, to measure the restore; a restart has the history.
    } else if fronts == if restarted { 1 } else { 2 }
        // A reply names its posts only when a send ended early.
        && sent != Some(0)
        && first["effect_status"] != "not_dispatched"
        && first["fronting"]["restore"] == "restored"
        && effect
    {
        println!("PASS first-chord observation matched the expected history condition");
        0
    } else {
        eprintln!("FAIL unexpected first-chord result; compare stored calibration and native effect before concluding");
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_partial_cancel_is_midstream() {
        for (outcome, posts, expected) in [
            ("cancelled", 0, false),
            ("cancelled", 1, true),
            ("cancelled", 2, true),
            ("cancelled", 3, false),
            ("completed", 2, false),
        ] {
            assert_eq!(
                cancelled_midstream(&json!({"outcome": outcome, "posts_returned": posts}), 3),
                expected
            );
        }
        assert!(!cancelled_midstream(&json!({"outcome": "cancelled"}), 3));
        for (reason, dispatched, held, expected) in [
            ("cancelled", true, "none_held", true),
            ("cancelled", true, "unknown", false),
            ("cancelled", false, "none_held", false),
            ("application_did_not_answer", true, "none_held", false),
        ] {
            let reply = json!({"outcome": "dispatch_outcome_unknown", "detail": {
                "reason": reason, "dispatched": dispatched, "held_state": held}});
            assert_eq!(cancelled_midstream(&reply, 3), expected, "{reply}");
        }
    }

    #[test]
    fn only_a_completed_click_counts_as_one() {
        for (outcome, expected) in [
            ("completed", true),
            ("dispatch_failed", false),
            ("not_idle", false),
            ("restore_failed", false),
        ] {
            assert_eq!(clicked(&json!({"outcome": outcome})), expected, "{outcome}");
        }
        assert!(!clicked(&json!({})));
    }

    #[test]
    fn a_stopped_typing_call_counts_its_key_events_or_sent_none() {
        let stopped = |sent: &str| {
            json!({
                "outcome": "dispatch_outcome_unknown",
                "detail": {"reason": "cancelled", "held_state": "none_held"},
                "remedy": format!("The typing was stopped {sent}, counting presses and releases."),
            })
        };
        assert!(cancelled_typing(
            &stopped("after 14 key events were sent"),
            7
        ));
        assert!(cancelled_typing(&stopped("after 1 key event was sent"), 0));
        for (reply, chars) in [
            (stopped("after 14 key events were sent"), TYPE_CHARS),
            (stopped("after 480 key events were sent"), 7),
            (stopped("before any key event was sent"), 0),
            (json!({"outcome": "dispatch_outcome_unknown"}), 7),
            (json!({"outcome": "completed"}), 7),
            (json!({"outcome": "cancelled"}), 7),
            (json!({"outcome": "cancelled", "posts_returned": 14}), 0),
        ] {
            assert!(!cancelled_typing(&reply, chars), "{reply} {chars}");
        }
        for (field, value) in [("reason", "expired"), ("held_state", "unknown")] {
            let mut reply = stopped("after 14 key events were sent");
            reply["detail"][field] = json!(value);
            assert!(!cancelled_typing(&reply, 7), "{reply}");
        }
        assert!(cancelled_typing(&json!({"outcome": "cancelled"}), 0));
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_picture_is_asked_for_every_five_seconds() {
        let picture = json!({"outcome": "completed",
            "image": {"image_id": "i1", "width_px": 400, "height_px": 400}});
        let covered = json!({"outcome": "completed",
            "image_unavailable": {"reason": "window_covered_may_be_stale"}});
        let asked = std::cell::RefCell::new(Vec::new());
        let started = tokio::time::Instant::now();
        let image = first_picture(
            || true,
            |arguments| {
                let mut asked = asked.borrow_mut();
                asked.push((
                    started.elapsed().as_secs(),
                    arguments["bring_to_front"] == true,
                ));
                std::future::ready(if asked.len() == 14 {
                    picture.clone()
                } else {
                    covered.clone()
                })
            },
        )
        .await;
        assert_eq!(image.map(|image| image.id).as_deref(), Some("i1"));
        assert_eq!(asked.borrow()[..3], [(0, false), (5, true), (10, true)]);
        assert_eq!(asked.borrow()[13], (65, true));

        let started = tokio::time::Instant::now();
        assert!(
            first_picture(|| true, |_| std::future::ready(covered.clone()))
                .await
                .is_none()
        );
        assert!(started.elapsed() >= PICTURE_WAIT);
        assert!(
            first_picture(|| false, |_| std::future::ready(picture.clone()))
                .await
                .is_none()
        );
    }

    #[test]
    fn removed_ids_are_looked_up_as_whole_ids() {
        let reply = json!({"state_text":
            "Done: the app changed (see below).\nRemoved element IDs: uv5, uv372\nfocused: uv3"});
        assert_eq!(removed_ids(&reply), ["uv5", "uv372"]);
        assert!(removed_ids(&json!({"state_text": "+ uv5 ruler"})).is_empty());
        let outline = "uv1 window\n  uv53 group\n    uv5 scroll bar\n";
        assert_eq!(element_line(outline, "uv5"), Some("uv5 scroll bar"));
        assert_eq!(element_line(outline, "uv372"), None);
    }

    #[test]
    fn the_report_starts_with_whole_characters() {
        let text = format!("{}é and more", "x".repeat(REPORT_BYTES - 1));
        assert_eq!(
            report_start(&json!({"state_text": text})),
            Some("x".repeat(REPORT_BYTES - 1).as_str())
        );
        assert_eq!(report_start(&json!({"state_text": "short"})), Some("short"));
    }

    #[test]
    fn the_report_ends_with_whole_characters() {
        let end = "x".repeat(REPORT_END_BYTES - 1);
        assert_eq!(
            report_end(&json!({"state_text": format!("before é{end}")})),
            Some(end.as_str())
        );
        assert_eq!(report_end(&json!({"state_text": "short"})), Some("short"));
    }

    #[test]
    fn a_report_that_asks_for_another_read_says_more_may_follow() {
        for (text, expected) in [
            (
                "The application was still changing when this reply was taken.",
                true,
            ),
            (
                "The pressed element's own state changed, but the read after the press did not \
                 show its new line. read_state to see it before acting or pressing again.\n",
                true,
            ),
            ("+ el2 ruler", false),
        ] {
            assert_eq!(
                says_more_may_follow(&json!({"state_text": text})),
                expected,
                "{text}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn witness_reports_only_after_sending_the_cancel_trigger() {
        let (send, mut recv) = oneshot::channel();
        let mut count = 0;
        let seen = witness(send, || {
            assert_eq!(recv.try_recv(), Err(oneshot::error::TryRecvError::Empty));
            count += 1;
            (count == 2).then_some(7)
        })
        .await;
        assert_eq!(seen, Some(7));
        assert_eq!(recv.try_recv(), Ok(()));

        let (send, recv) = oneshot::channel();
        drop(recv);
        assert_eq!(
            witness::<usize>(send, || panic!("the route has already finished")).await,
            None
        );
    }

    #[tokio::test]
    async fn witness_sends_cancel_to_the_registered_consumer_call() {
        let calls = cerebellum::desk_probe::DeskProbeCalls::default();
        let (entered, registered) = oneshot::channel::<cerebellum::CancelHandle>();
        let observed = std::sync::Mutex::new(None);
        let reply = calls
            .serve_with_cancel(
                "computer.type",
                |cancel| async move {
                    assert!(entered.send(cancel).is_ok());
                    std::future::pending::<Value>().await
                },
                async {
                    let handle = registered.await.expect("call started");
                    assert!(!handle.is_cancelled());
                    *observed.lock().unwrap() = Some(handle);
                },
            )
            .await;
        assert!(observed.into_inner().unwrap().unwrap().is_cancelled());
        assert_eq!(reply["outcome"], "cancelled");
    }

    #[test]
    fn menu_lookup_accepts_disabled_state_but_not_lookalikes_or_ambiguity() {
        let outline = "el1 menu item Show Ruler Guide\n  el2 menu item (disabled) Show Ruler\n";
        assert_eq!(
            control_id(outline, "menu item", "Show Ruler").as_deref(),
            Some("el2")
        );
        assert_eq!(
            control_id(
                &format!("{outline}el3 menu item Show Ruler\n"),
                "menu item",
                "Show Ruler"
            ),
            None
        );
        assert_eq!(
            control_id(
                "el1 menu bar item Format  [9 children; closed]",
                "menu bar item",
                "Format"
            )
            .as_deref(),
            Some("el1")
        );
    }

    #[test]
    fn the_ruler_must_be_a_reported_element_not_a_menu_title() {
        assert_eq!(
            ruler_element(
                &json!({"outcome": "completed", "state_text": "+ el1 menu item Hide Ruler"})
            ),
            None
        );
        let reply =
            json!({"outcome": "completed", "state_text": "+ el2 ruler", "unreadable_subtrees": 0});
        assert_eq!(ruler_element(&reply), Some("ruler"));
        assert!(whole_read(&reply));
        let mut partial = reply;
        partial["truncation"] = json!({"omitted_elements": 1});
        assert!(!whole_read(&partial));
    }

    #[tokio::test(start_paused = true)]
    async fn a_visible_ruler_is_hidden_first_whatever_the_menu_title_says() {
        let visible =
            json!({"outcome": "completed", "state_text": "el1 window Scratch\nel2 ruler"});
        let hidden = json!({"outcome": "completed", "state_text": "el1 window Scratch"});
        let menu = |item: &str| json!({"outcome": "completed", "state_text": item});
        let calls = std::cell::RefCell::new(std::collections::VecDeque::from([
            ("computer.read_state", json!({"target": TARGET}), visible),
            (
                "computer.read_state",
                json!({"target": TARGET, "zoom": "menubar"}),
                menu("el3 menu item Show Ruler"),
            ),
            (
                "computer.press_element",
                json!({"target": TARGET, "element_id": "el3"}),
                json!({"outcome": "completed"}),
            ),
            (
                "computer.read_state",
                json!({"target": TARGET}),
                hidden.clone(),
            ),
            (
                "computer.read_state",
                json!({"target": TARGET, "zoom": "menubar"}),
                menu("el4 menu item Show Ruler"),
            ),
        ]));
        let baseline = hidden_ruler_baseline(&|| true, &|name, args| {
            let (expected_name, expected_args, reply) = calls.borrow_mut().pop_front().unwrap();
            assert_eq!(name, expected_name);
            assert_eq!(args, expected_args);
            std::future::ready(reply)
        })
        .await;
        assert_eq!(baseline, Some(("el4".into(), hidden)));
        assert!(calls.into_inner().is_empty());
    }
}
