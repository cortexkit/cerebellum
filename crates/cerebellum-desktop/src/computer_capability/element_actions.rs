//! The element actions: pressing an element named by id, pressing whatever a
//! point in a returned image lands on, and writing text into an element.
//!
//! All three act through accessibility on an element of one application
//! session, so none of them moves the pointer, posts an event or brings a
//! window forward. The application they act in is the one the element id or
//! image names, never the frontmost one, and its process generation is checked
//! again before anything is done: an id from a process that has since
//! restarted names nothing.
//!
//! Each reply carries the diff from the conversation's last state read, taken
//! after a short wait for the application to show the effect, as text in the
//! read's own line grammar.
//!
//! A request may also name the application with `target`. The element or
//! image already decides which application is acted in, so the target only
//! guards against a caller that confused two applications' ids: one naming
//! another application is refused, and otherwise it changes nothing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cerebellum_computer::app_state::menu::{is_blocked_menu_item, menu_bar_place};
use cerebellum_computer::app_state::person::{
    person_change, ActsOn, PersonChange, Reading, SeenMarks,
};
use cerebellum_computer::app_state::session::{Adoption, AppStateSessions, SessionRead};

// One reply field name for both planes, so a host lifts browser and computer
// state into text by the same key.
use cerebellum_computer::app_state::source::{
    AppStateReadError, AppStateSource, ElementActionError, ElementFacts, ElementHandle,
    RawAppState, RawElement, ReadBounds, TextAttribute,
};
use cerebellum_computer::capability::ComputerCapability;
use cerebellum_computer::dispatch::{may_act, MayAct, MutationGate};
use cerebellum_computer::platform::vocabulary::{
    frozen_row_bound_ms, frozen_row_effect_deadline_ms,
};
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::action_result_line::Line;
use cerebellum_core::activity::Detail;
use cerebellum_core::dispatch_witness::DispatchWitness;
use cerebellum_core::journal::JournalIdentity;
use cerebellum_core::reply_notes::STATE_TEXT_FIELD;
use serde_json::{json, Value};

use super::action_effects::{append_lines, ActionEffects};
use super::cursor::{Arrival, BadgeWatch, Landing};
use super::press_reply_windows::{certify_press_reply_windows, quiet_reply_window_change};
use super::quarantine::CallWork;
#[cfg(target_os = "linux")]
use super::APP_UPDATED;
use crate::computer_capability::apps::Apps;
use cerebellum_core::config::AppUse;
use cerebellum_permissions::cancel_handle::CancelHandle;
use cerebellum_permissions::computer_grants::{ConsentContext, ConsentRefusal, GrantAdmission};

/// How often the state is re-read while waiting for an action's effect.
const SETTLE_POLL: Duration = Duration::from_millis(50);

pub fn add_effect_result_line(capability: ComputerCapability, reply: &mut Value) {
    use ComputerCapability::{Keys, PressElement, PressPoint, Type, WriteText};
    if !matches!(
        capability,
        Keys | PressElement | PressPoint | Type | WriteText
    ) {
        return;
    }
    // The ordinary keys/type reply declares state_text and requires a
    // containment rung. The terminal stop variants have no rung and are
    // closed to state_text, even when dispatch may have occurred.
    if matches!(capability, Keys | Type) && reply.get("containment_rung").is_none() {
        return;
    }
    let line = match (reply["outcome"].as_str(), reply["effect_status"].as_str()) {
        (_, Some("not_dispatched")) => Line::NotSent,
        (Some("dispatch_outcome_unknown"), _) => Line::MaybeSent,
        (Some("completed"), Some("effect_observed")) if matches!(capability, WriteText | Type) => {
            Line::TextConfirmed
        }
        (Some("delivery_unconfirmed"), Some("no_effect_observed")) => Line::NoEffect,
        (Some("delivery_unconfirmed"), _) => Line::Unconfirmed,
        (Some("restore_failed"), _)
            if matches!(capability, Type | Keys)
                && (reply["detail"]["dispatched"] == true
                    || reply["posts_returned"].as_u64().unwrap_or_default() > 0) =>
        {
            Line::Unconfirmed
        }
        _ => return,
    };
    line.prepend(reply);
}

/// The longest an action waits for its effect to show before taking the
/// diff, from the row's own settle bound. A row that declares none (keys)
/// waits the 500 ms the element rows declare, since its diff is taken the
/// same way.
pub(crate) fn settle_bound(capability: ComputerCapability) -> Duration {
    Duration::from_millis(
        frozen_row_bound_ms(
            capability.capability_id(),
            "maximum_accessibility_tree_settle_interval_ms",
        )
        .unwrap_or(500),
    )
}

/// The longest an action waits to see its own effect, from the row's
/// effect-observation deadline. A row that declares none waits one second.
pub(crate) fn effect_deadline(capability: ComputerCapability) -> Duration {
    Duration::from_millis(frozen_row_effect_deadline_ms(capability.capability_id()).unwrap_or(1000))
}

fn invalid(field: &str, reason: &str) -> Value {
    json!({"outcome": "invalid_request", "field": field, "reason": reason})
}

pub(crate) fn stale_element_reply() -> Value {
    json!({
        "outcome": "stale_element",
        "remedy": "this element id names no live element of the application's current state; \
                   call read_state again and use an id from that read",
    })
}

/// The refusal for an element id from an earlier run of the module: its
/// number may now name a different element, so nothing is done with it.
pub(crate) fn previous_run_reply() -> Value {
    json!({
        "outcome": "stale_element",
        "remedy": "This element id doesn't work any more, because the app or this tool changed since your last read. Call read_state and use a new id.",
    })
}

/// The reply for a press or text write that the application was given, when it
/// then failed or did not answer in time: it may have happened, so this is
/// never a refusal that is safe to retry. `call` is the accessibility action
/// or attribute that was sent.
fn maybe_sent_reply(call: &str) -> Value {
    json!({
        "outcome": "dispatch_outcome_unknown",
        "effect_status": "effect_indeterminate",
        "detail": {
            "reason": "application_did_not_answer",
            "dispatched": true,
            "step": "dispatch",
            "call": call,
            "held_state": "none_held",
        },
        "remedy": "It isn't known whether the action ran. Don't repeat it yet. Call read_state to see the result first.",
    })
}

/// The refusal for an action on an application whose focus, window or window
/// list could not be read. Nothing says that the person changed something, only
/// that it could not be ruled out, so the remedy is a new read.
pub(super) fn person_change_unreadable_reply() -> Value {
    json!({
        "outcome": "observer_unavailable",
        "reason": "focus_unreadable",
        "remedy": "The application did not answer in time, so the module could not tell whether \
                   the person changed something in it. Nothing was sent. Call read_state again \
                   before retrying.",
    })
}

/// The reply for an action that waited for its badge and was cancelled
/// before it was sent: by the caller, or by the agent's turn ending while the
/// badge was still on its way. Nothing was pressed or written.
pub(crate) fn cancelled_before_dispatch_reply() -> Value {
    json!({
        "outcome": "cancelled",
        "detail": {"dispatched": false, "step": "dispatch", "reason": "cancelled"},
        "remedy": "The call was stopped before the action was sent, so nothing was done. Call again only if you still need it.",
    })
}

/// Why an action that waited for its badge will not be sent. Nothing was
/// sent for it.
pub(super) enum Held {
    /// The call was cancelled, or the agent's badge was ended, while it waited.
    Cancelled,
    /// The call's work deadline passed, or its dispatch gate closed.
    Stopped,
    /// The application changed while the badge travelled; the reply says
    /// what was observed.
    Refused(Value),
}

impl Held {
    /// The reply an element action gives for it.
    fn reply(self) -> Value {
        match self {
            Self::Cancelled => cancelled_before_dispatch_reply(),
            Self::Stopped => super::quarantine::stopped_before_dispatch_reply(),
            Self::Refused(reply) => reply,
        }
    }
}

/// Wait for the badge an action scheduled, within the call's work budget.
/// `Ok` says whether a badge was drawn.
async fn badge_landing(arrival: Arrival, cancel: &CancelHandle) -> Result<bool, Held> {
    let work = super::quarantine::CallWork::current();
    let deadline = tokio::time::Instant::from_std(work.deadline());
    match arrival
        .wait(deadline, cancel.cancelled(), || work.stopped())
        .await
    {
        Landing::Arrived { drawn } => Ok(drawn),
        Landing::Cancelled | Landing::Ended => Err(Held::Cancelled),
        Landing::Stopped => Err(Held::Stopped),
    }
}

#[cfg(any(test, desktop_fixtures))]
pub async fn wait_for_badge(
    at: tokio::time::Instant,
    cancel: &CancelHandle,
) -> Result<bool, Value> {
    badge_landing(Arrival::landing_at(at), cancel)
        .await
        .map_err(Held::reply)
}

/// The call's dispatch gate for an action that showed a badge. It also
/// refuses once that badge was ended after the action scheduled it (the
/// agent's turn ended, or its route closed): the check is made at the moment
/// the action would be sent, so an end that lands while the element is still
/// being checked still stops it.
pub(super) struct BadgeGate {
    call: Arc<dyn MutationGate>,
    watch: Option<BadgeWatch>,
    ended: AtomicBool,
}

impl BadgeGate {
    pub(super) fn new(call: Arc<dyn MutationGate>, watch: Option<BadgeWatch>) -> Arc<Self> {
        Arc::new(Self {
            call,
            watch,
            ended: AtomicBool::new(false),
        })
    }

    /// Whether this gate refused the action because the badge was ended.
    pub(super) fn refused_for_end(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }
}

impl MutationGate for BadgeGate {
    fn begin_mutation(&self) -> bool {
        if self.watch.as_ref().is_some_and(BadgeWatch::ended) {
            self.ended.store(true, Ordering::SeqCst);
            return false;
        }
        self.call.begin_mutation()
    }

    fn stopped(&self) -> bool {
        if self.watch.as_ref().is_some_and(BadgeWatch::ended) {
            self.ended.store(true, Ordering::SeqCst);
            return true;
        }
        self.call.stopped()
    }
}

/// The refusal for an action on an application that changed since this
/// conversation was last shown it. Nothing was done, so after a read the
/// action may be tried again.
///
/// The remedy names only what the check observed. A focus or window change
/// can come from the application itself, so it is never described as the
/// person's doing. A blank `app_name` is left out of the sentence.
pub fn state_changed_by_person_reply(app_name: &str, change: PersonChange) -> Value {
    let app_name = app_name.trim();
    let named = !app_name.is_empty();
    let observed = match (change, named) {
        (PersonChange::FocusChanged, true) => format!("Focus changed in {app_name}."),
        (PersonChange::FocusChanged, false) => "Focus changed.".to_owned(),
        (PersonChange::WindowChanged, true) => format!("The window changed in {app_name}."),
        (PersonChange::WindowChanged, false) => "The window changed.".to_owned(),
        (PersonChange::InputSeen, true) => format!(
            "Key, click or scroll input arrived since your last read, and {app_name} is in front."
        ),
        (PersonChange::InputSeen, false) => {
            "Key, click or scroll input arrived since your last read, and the app is in front."
                .to_owned()
        }
    };
    json!({
        "outcome": "state_changed_by_person",
        "reason": change.as_str(),
        "remedy": format!("{observed} Read the app again."),
    })
}

/// Whether the person used the application since the conversation was last
/// shown it, by a read or an action reply's diff. `None` when it was never
/// shown this process, since there is then nothing to compare against.
///
/// Focus and window changes remain usable even when hardware observation is
/// unavailable. Only a frontmost target requires continuous input coverage.
pub(crate) fn person_change_since_seen(
    source: &dyn AppStateSource,
    sessions: &AppStateSessions,
    conversation_key: &str,
    grant: &ProcessGrant,
    acts_on: ActsOn,
) -> Result<Option<PersonChange>, ()> {
    let Some(seen) = sessions.last_seen(conversation_key, grant) else {
        return Ok(None);
    };
    let now = SeenMarks::read_for(source, grant, acts_on);
    if quiet_reply_window_change(source, grant, &seen, &now) {
        return Ok(None);
    }
    if let Some(change) = person_change(&seen, &now, false, None) {
        return Ok(Some(change));
    }
    match source.frontmost_pid() {
        Some(pid) if pid != grant.pid => Ok(None),
        Some(_) => match source.hardware_input(grant) {
            Ok((since, latest)) if since <= seen.at => Ok(person_change(&seen, &now, true, latest)),
            _ => Err(()),
        },
        #[cfg(target_os = "linux")]
        None if source.x11_has_no_active_window() => Ok(None),
        None => Err(()),
    }
}

/// What the check before an element or keystroke action found.
#[derive(Debug)]
pub enum PersonCheck {
    /// Nothing changed since the conversation last saw the application.
    Unchanged,
    /// The person may have used the application: refuse.
    Changed(PersonChange),
    /// Only the application's focused element moved, and nobody touched a
    /// key, button or scroll wheel since the marks were taken: the
    /// application moved its own focus, often in answer to the agent's own
    /// last action. The marks are refreshed; the line says where focus went.
    AppMovedFocus(String),
    /// A background application on Windows whose focus, window or window list
    /// could not be read, so a change cannot be ruled out: refuse.
    Unreadable,
}

/// [`person_change_since_seen`] for the check made before an element or
/// keystroke action, which also tells an application's own focus move from
/// the person's.
///
/// A changed focused element counts as the application's own move only when
/// all of these hold: the focused window is the same one with the same title
/// (a new window can be a dialog the agent has not seen), the application is
/// frontmost, the hardware-input observer has covered the whole interval
/// since the marks were taken without a gap, and it saw no key, button or
/// scroll input in that interval. Anything less refuses as before.
#[allow(
    clippy::result_unit_err,
    reason = "the caller supplies the refusal reply"
)]
pub fn person_check_before_action(
    source: &dyn AppStateSource,
    sessions: &AppStateSessions,
    conversation_key: &str,
    grant: &ProcessGrant,
    acts_on: ActsOn,
) -> Result<PersonCheck, ()> {
    let Some(seen) = sessions.last_seen(conversation_key, grant) else {
        return Ok(PersonCheck::Unchanged);
    };
    let now = SeenMarks::read_for(source, grant, acts_on);
    if quiet_reply_window_change(source, grant, &seen, &now) {
        return Ok(PersonCheck::Unchanged);
    }
    // Autosave can retitle the same window after our input returns. A title
    // alone is not evidence of a person when the input watcher covered the
    // entire interval and saw no hardware input. Keep window identity, window
    // inventory and focus strict, including for a background application.
    if seen.after_agent_input
        && matches!((&seen.window, &now.window),
            (Reading::Read(Some(before)), Reading::Read(Some(after)))
                if before.handle.same_element(after.handle.as_ref()))
        && matches!((&seen.windows, &now.windows),
            (Reading::Read(before), Reading::Read(after)) if before == after)
        && matches!(source.hardware_input(grant),
            Ok((since, latest)) if since <= seen.at && latest.is_none_or(|at| at <= seen.at))
    {
        let without_title = SeenMarks {
            window: now.window.clone(),
            ..seen.clone()
        };
        if person_change(&without_title, &now, false, None).is_none() {
            return Ok(PersonCheck::Unchanged);
        }
    }
    match person_change(&seen, &now, false, None) {
        Some(PersonChange::FocusChanged) => {
            // Compared with the new focused element in place of the old one,
            // so only the window is left to differ.
            let window_only = SeenMarks {
                focused: now.focused.clone(),
                ..seen.clone()
            };
            let unchanged_window = person_change(&window_only, &now, false, None).is_none();
            let unobserved_interval = source.frontmost_pid() == Some(grant.pid)
                && matches!(
                    source.hardware_input(grant),
                    Ok((since, latest))
                        if since <= seen.at && latest.is_none_or(|at| at <= seen.at)
                );
            if !(unchanged_window && unobserved_interval) {
                return Ok(PersonCheck::Changed(PersonChange::FocusChanged));
            }
            let line = focus_moved_line(source, &now);
            sessions.remember_seen(conversation_key, grant, now);
            Ok(PersonCheck::AppMovedFocus(line))
        }
        Some(change) => Ok(PersonCheck::Changed(change)),
        None => match source.frontmost_pid() {
            Some(pid) if pid != grant.pid => {
                #[cfg(windows)]
                cerebellum_windows::desk_note!(
                    "person_check.observer",
                    "branch=background_no_coverage_required"
                );
                // The comparison above skips what could not be read. On Windows
                // that is common: an application that answers slowly is enough.
                // So a background action there needs every reading, as Linux
                // element actions need focus and window. On macOS the skip
                // stands: the element is still found again and checked before
                // it is acted on.
                if cfg!(windows) && !(seen.is_fully_read() && now.is_fully_read()) {
                    return Ok(PersonCheck::Unreadable);
                }
                Ok(PersonCheck::Unchanged)
            }
            Some(_) => match source.hardware_input(grant) {
                Ok((since, latest)) if since <= seen.at => {
                    Ok(person_change(&seen, &now, true, latest)
                        .map_or(PersonCheck::Unchanged, PersonCheck::Changed))
                }
                Ok(_) => {
                    #[cfg(windows)]
                    cerebellum_windows::desk_note!(
                        "person_check.observer",
                        "branch=foreground_coverage_started_after_read"
                    );
                    Err(())
                }
                Err(_error) => {
                    #[cfg(windows)]
                    cerebellum_windows::desk_note!(
                        "person_check.observer",
                        "branch=foreground_coverage_error unsupported_on_platform={}",
                        matches!(_error, ElementActionError::UnsupportedOnPlatform)
                    );
                    Err(())
                }
            },
            #[cfg(target_os = "linux")]
            None if source.x11_has_no_active_window() => Ok(PersonCheck::Unchanged),
            None => {
                #[cfg(windows)]
                cerebellum_windows::desk_note!(
                    "person_check.observer",
                    "branch=foreground_unreadable"
                );
                Err(())
            }
        },
    }
}

/// The reply line for an application's own focus move, naming the element
/// that now has focus by its title, or by its role when it has none.
fn focus_moved_line(source: &dyn AppStateSource, now: &SeenMarks) -> String {
    let facts = match &now.focused {
        Reading::Read(Some(handle)) => source.element_facts(handle).ok(),
        _ => None,
    };
    let title = facts
        .as_ref()
        .and_then(|facts| facts.title.as_deref())
        .map(cerebellum_computer::app_state::render::one_line)
        .filter(|title| !title.is_empty());
    let element = match (
        title,
        facts.as_ref().and_then(|facts| facts.role.as_deref()),
    ) {
        (Some(title), _) => format!("\"{title}\""),
        (None, Some(role)) => format!("a {}", role.strip_prefix("AX").unwrap_or(role)),
        (None, None) => "another element".to_string(),
    };
    format!("Focus moved to {element} on its own since your last read.")
}

/// The refusal for a menu command that is never pressed, whatever was
/// approved. `title` is the command's own, when it is known.
pub(super) fn blocked_menu_item_reply(title: Option<&str>) -> Value {
    let label = quoted_title(title).map_or_else(
        || "This menu item".to_owned(),
        |title| format!("The menu item \"{title}\""),
    );
    json!({
        "outcome": "blocked_menu_item",
        "remedy": format!(
            "{label} is in the Apple menu, or it ends or suspends the person's session or empties \
             the Trash. No approval admits pressing it, so nothing was pressed; the person has to \
             do it themselves, so ask them"
        ),
    })
}

/// The longest element title a remedy quotes.
const QUOTED_TITLE_CHARS: usize = 60;

/// An element's title as a remedy quotes it: one line, cut short when long.
/// `None` when it has none.
pub(super) fn quoted_title(title: Option<&str>) -> Option<String> {
    let title = title
        .map(cerebellum_computer::app_state::render::one_line)
        .filter(|title| !title.is_empty())?;
    Some(if title.chars().count() > QUOTED_TITLE_CHARS {
        let cut: String = title.chars().take(QUOTED_TITLE_CHARS).collect();
        format!("{}…", cut.trim_end())
    } else {
        title
    })
}

/// The refusal for a press on an element the application reports disabled.
/// Nothing was sent. The element is named by its title when it has one, made
/// one line and cut short, and otherwise by its id. `background` says the
/// application is known not to be frontmost; only then does the remedy say
/// that an inactive application's window buttons can stay disabled.
pub(crate) fn element_disabled_reply(
    title: Option<&str>,
    element_id: &str,
    background: bool,
) -> Value {
    let label = quoted_title(title).unwrap_or_else(|| format!("Element {element_id}"));
    let background = if background {
        " A background app's window buttons can stay disabled until the app is active."
    } else {
        ""
    };
    json!({
        "outcome": "element_disabled",
        "remedy": format!(
            "{label} is disabled, so pressing it would do nothing.{background} Read the app \
             again after its state changes."
        ),
    })
}

/// Fields a request may carry, refusing any other. Which of them are
/// required is each parser's own check.
fn object_with_fields<'a>(
    arguments: &'a Value,
    fields: &[&str],
) -> Result<&'a serde_json::Map<String, Value>, Value> {
    let Some(object) = arguments.as_object() else {
        return Err(invalid("$", "wrong_type"));
    };
    if let Some(field) = object
        .keys()
        .filter(|field| !fields.contains(&field.as_str()))
        .min()
    {
        return Err(invalid(field, "unknown_field"));
    }
    Ok(object)
}

fn required_string(object: &serde_json::Map<String, Value>, field: &str) -> Result<String, Value> {
    match object.get(field) {
        Some(Value::String(text)) if !text.is_empty() => Ok(text.clone()),
        Some(Value::String(_)) => Err(invalid(field, "empty_value")),
        Some(_) => Err(invalid(field, "wrong_type")),
        None => Err(invalid(field, "missing_field")),
    }
}

/// Every field `computer.press_element` accepts, and the ones it requires.
pub(crate) const PRESS_ELEMENT_FIELDS: [&str; 6] = [
    "element_id",
    "element_ids",
    "target",
    "role_filter",
    "text_filter",
    "zoom",
];
#[cfg(any(test, desktop_fixtures))]
pub(crate) const PRESS_ELEMENT_REQUIRED: [&str; 0] = [];
/// Every field `computer.press_point` accepts, and the ones it requires.
pub(crate) const PRESS_POINT_FIELDS: [&str; 7] = [
    "image_id",
    "target",
    "x",
    "y",
    "role_filter",
    "text_filter",
    "zoom",
];
#[cfg(any(test, desktop_fixtures))]
pub(crate) const PRESS_POINT_REQUIRED: [&str; 3] = ["image_id", "x", "y"];
/// Every field `computer.write_text` accepts, and the ones it requires.
pub(crate) const WRITE_TEXT_FIELDS: [&str; 7] = [
    "element_id",
    "target",
    "text",
    "write_mode",
    "role_filter",
    "text_filter",
    "zoom",
];
#[cfg(any(test, desktop_fixtures))]
pub(crate) const WRITE_TEXT_REQUIRED: [&str; 3] = ["element_id", "text", "write_mode"];

/// The optional `target` an element action carries.
fn optional_target(object: &serde_json::Map<String, Value>) -> Result<Option<String>, Value> {
    match object.get("target") {
        None => Ok(None),
        Some(_) => required_string(object, "target").map(Some),
    }
}

pub(crate) struct ParsedPressElement {
    pub element_ids: Vec<String>,
    pub batch: bool,
    pub target: Option<String>,
    pub view: super::StateView,
}

pub(crate) fn parse_press_element(arguments: &Value) -> Result<ParsedPressElement, Value> {
    let object = object_with_fields(arguments, &PRESS_ELEMENT_FIELDS)?;
    let batch = object.contains_key("element_ids");
    let element_ids = match (object.get("element_id"), object.get("element_ids")) {
        (Some(_), Some(_)) => return Err(invalid("element_ids", "mutually_exclusive")),
        (Some(_), None) => vec![required_string(object, "element_id")?],
        (None, Some(Value::Array(ids))) if !ids.is_empty() && ids.len() <= 8 => ids
            .iter()
            .map(|id| {
                id.as_str()
                    .filter(|id| !id.trim().is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("element_ids", "wrong_type"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        (None, Some(Value::Array(_))) => return Err(invalid("element_ids", "out_of_bounds")),
        (None, Some(_)) => return Err(invalid("element_ids", "wrong_type")),
        (None, None) => return Err(invalid("element_id", "missing_field")),
    };
    Ok(ParsedPressElement {
        element_ids,
        batch,
        target: optional_target(object)?,
        view: super::parse_state_view(object)?,
    })
}

pub(crate) struct ParsedPressPoint {
    pub image_id: String,
    pub target: Option<String>,
    pub x: u64,
    pub y: u64,
}

pub(crate) fn parse_press_point(arguments: &Value) -> Result<ParsedPressPoint, Value> {
    let object = object_with_fields(arguments, &PRESS_POINT_FIELDS)?;
    super::parse_state_view(object)?;
    let image_id = required_string(object, "image_id")?;
    let target = optional_target(object)?;
    let coordinate = |field: &str| match object.get(field) {
        Some(value) => value.as_u64().ok_or_else(|| invalid(field, "wrong_type")),
        None => Err(invalid(field, "missing_field")),
    };
    Ok(ParsedPressPoint {
        image_id,
        target,
        x: coordinate("x")?,
        y: coordinate("y")?,
    })
}

/// How `write_text` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteMode {
    /// Set the element's whole value.
    ReplaceValue,
    /// Replace the current selection, which is the caret when nothing is
    /// selected.
    InsertAtCaret,
}

pub(crate) struct ParsedWriteText {
    pub element_id: String,
    pub target: Option<String>,
    pub text: String,
    pub mode: WriteMode,
}

pub(crate) fn parse_write_text(arguments: &Value) -> Result<ParsedWriteText, Value> {
    let object = object_with_fields(arguments, &WRITE_TEXT_FIELDS)?;
    super::parse_state_view(object)?;
    let element_id = required_string(object, "element_id")?;
    let target = optional_target(object)?;
    // Empty text is allowed: replacing a value with nothing clears it.
    let text = match object.get("text") {
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(invalid("text", "wrong_type")),
        None => return Err(invalid("text", "missing_field")),
    };
    if text.chars().count() > 4_096 {
        return Err(invalid("text", "exceeds_maximum"));
    }
    let mode = match object.get("write_mode") {
        Some(Value::String(mode)) if mode == "replace_value" => WriteMode::ReplaceValue,
        Some(Value::String(mode)) if mode == "insert_at_caret" => WriteMode::InsertAtCaret,
        Some(Value::String(_)) => return Err(invalid("write_mode", "unknown_value")),
        Some(_) => return Err(invalid("write_mode", "wrong_type")),
        None => return Err(invalid("write_mode", "missing_field")),
    };
    Ok(ParsedWriteText {
        element_id,
        target,
        text,
        mode,
    })
}

/// How admitting an action on a session's application ended.
pub(crate) enum SessionAdmission {
    Admitted(ProcessGrant, GrantAdmission),
    /// The session's process is no longer the one answering to its bundle
    /// identity, so its ids and images name nothing.
    Gone,
    /// The grant was refused, or the application's identity could not be
    /// read; the reply says why.
    Refused(Value),
}

/// The resolved process when it is the one a session read, or how the
/// admission ends without it.
fn session_process(
    resolved: Result<ProcessGrant, Value>,
    same_process: impl Fn(&ProcessGrant) -> bool,
) -> Result<ProcessGrant, SessionAdmission> {
    match resolved {
        Ok(grant) if same_process(&grant) => Ok(grant),
        // The application's identity couldn't be read. That says nothing about
        // the element or image, whose ids may well still be good, and the
        // reply says that nothing was done.
        Err(reply) if reply["outcome"] == "consent_unavailable" => {
            Err(SessionAdmission::Refused(reply))
        }
        _ => Err(SessionAdmission::Gone),
    }
}

/// Hold the app grant for the application an element id or image names, and
/// confirm the process it was read from is still the one running.
///
/// The grant subject is the session's own bundle identity. The generation is
/// checked before asking, so nobody is asked about a process that has gone,
/// and again after a wait, so the action lands on the process the person
/// agreed about.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn admit_session_app(
    app_services: &Apps,
    executable: &super::ExecutableReader,
    consent: &ConsentContext,
    cancel: &CancelHandle,
    bundle_identity: &str,
    pid: u32,
    process_generation: &str,
    name_application_on_denial: bool,
) -> SessionAdmission {
    let same_process = |grant: &ProcessGrant| {
        grant.pid == pid && grant.process_generation_evidence == process_generation
    };
    let resolved = app_services.resolve_process(bundle_identity);
    if let Err(refusal) = consent.check_process(resolved.as_ref().ok()) {
        return SessionAdmission::Refused(refusal.reply(None));
    }
    let grant = match session_process(resolved, same_process) {
        Ok(grant) => grant,
        Err(ended) => return ended,
    };
    // A development build its driver may use is admitted as if an "always"
    // app grant were held: nobody is asked and nothing is stored.
    if super::operator_apps::admits_development_build(
        app_services,
        &consent.caller,
        executable,
        &grant,
    ) {
        return SessionAdmission::Admitted(grant, GrantAdmission::default());
    }
    let need = app_services.app_need(
        bundle_identity,
        &grant,
        app_services.application_name(&grant),
    );
    let admission = match app_services
        .computer_grants()
        .require_process(&grant, &need, consent, cancel)
        .await
    {
        Ok(admission) => admission,
        Err(ConsentRefusal::Cancelled) => {
            return SessionAdmission::Refused(json!({
                "outcome": "cancelled",
                "remedy": "The call was stopped while it waited for the person, so nothing was done. Call again only if you still need it.",
            }))
        }
        Err(refusal) => {
            return SessionAdmission::Refused(
                refusal.reply(name_application_on_denial.then_some(bundle_identity)),
            )
        }
    };
    let grant = if admission.waited {
        let current = app_services.resolve_process(bundle_identity);
        if let Err(refusal) = consent.check_process(current.as_ref().ok()) {
            return SessionAdmission::Refused(refusal.reply(None));
        }
        match session_process(current, same_process) {
            Ok(grant) => grant,
            Err(ended) => return ended,
        }
    } else {
        grant
    };
    SessionAdmission::Admitted(grant, admission)
}

#[cfg(target_os = "linux")]
fn addressed_floor(
    source: &dyn AppStateSource,
    handle: &ElementHandle,
    writing: bool,
) -> Option<Value> {
    let reason = source.semantic_action_floor(handle, writing).err()?;
    Some(super::linux::semantic_element_refusal(reason))
}

#[cfg(target_os = "linux")]
#[cfg_attr(any(test, desktop_fixtures), allow(clippy::too_many_arguments))]
fn check_linux_semantic_state(
    source: &dyn AppStateSource,
    sessions: &AppStateSessions,
    conversation: &str,
    grant: &ProcessGrant,
    handle: &ElementHandle,
    writing: bool,
    #[cfg(any(test, desktop_fixtures))] timing: Option<
        &std::sync::Mutex<super::linux::WriteTimingForTest>,
    >,
) -> Option<Value> {
    use cerebellum_computer::platform::linux::Source;
    use sha2::{Digest, Sha256};

    Source::token_grant(handle)?;
    if let Some(reply) = addressed_floor(source, handle, writing) {
        return Some(reply);
    }
    #[cfg(any(test, desktop_fixtures))]
    if let Some(before_focus) =
        timing.and_then(|timing| timing.lock().unwrap().before_current_focus.take())
    {
        before_focus();
    }
    let now = SeenMarks::read(source, grant);
    let seen = sessions.last_seen(conversation, grant);
    let readable = |marks: &SeenMarks| {
        matches!(
            (&marks.focused, &marks.window),
            (Reading::Read(_), Reading::Read(_))
        )
    };
    let reply = if !readable(&now) || seen.as_ref().is_none_or(|marks| !readable(marks)) {
        super::linux::semantic_element_refusal("focus_unreadable")
    } else if let Some(change) = seen.as_ref().and_then(|seen| person_change(seen, &now, false, None)) {
        state_changed_by_person_reply(&grant.bundle_identity, change)
    } else if writing && sessions.atspi_text_digest(conversation, grant, handle).is_some_and(|expected| {
        !matches!(source.text_value(handle), Ok(Some(text)) if <[u8; 32]>::from(Sha256::digest(text.as_bytes())) == expected)
    }) {
        json!({"outcome": "state_changed_by_person", "reason": "readback_mismatch",
            "remedy": "the element's value no longer matches the last read; read it again before writing"})
    } else {
        return None;
    };
    Some(reply)
}

#[cfg(not(target_os = "linux"))]
fn check_linux_semantic_state(
    _source: &dyn AppStateSource,
    _sessions: &AppStateSessions,
    _conversation: &str,
    _grant: &ProcessGrant,
    _handle: &ElementHandle,
    _writing: bool,
) -> Option<Value> {
    None
}

/// The role as the log may record it: an accessibility role constant, or
/// `AXUnknown`. A role is a string the application supplies, and the log
/// never records application text.
pub(super) fn activity_role(facts: &ElementFacts) -> &'static str {
    const KNOWN_ROLES: &[&str] = &[
        "AXApplication",
        "AXBrowser",
        "AXBusyIndicator",
        "AXButton",
        "AXCell",
        "AXCheckBox",
        "AXColorWell",
        "AXColumn",
        "AXComboBox",
        "AXDateField",
        "AXDisclosureTriangle",
        "AXDockItem",
        "AXDrawer",
        "AXGrid",
        "AXGroup",
        "AXGrowArea",
        "AXHelpTag",
        "AXImage",
        "AXIncrementor",
        "AXLayoutArea",
        "AXLayoutItem",
        "AXLevelIndicator",
        "AXLink",
        "AXList",
        "AXMatte",
        "AXMenu",
        "AXMenuBar",
        "AXMenuBarItem",
        "AXMenuButton",
        "AXMenuItem",
        "AXOutline",
        "AXPopUpButton",
        "AXPopover",
        "AXProgressIndicator",
        "AXRadioButton",
        "AXRadioGroup",
        "AXRelevanceIndicator",
        "AXRow",
        "AXRuler",
        "AXRulerMarker",
        "AXScrollArea",
        "AXScrollBar",
        "AXSheet",
        "AXSlider",
        "AXSplitGroup",
        "AXSplitter",
        "AXStaticText",
        "AXSystemWide",
        "AXTabGroup",
        "AXTable",
        "AXTextArea",
        "AXTextField",
        "AXToolbar",
        "AXValueIndicator",
        "AXWebArea",
        "AXWindow",
    ];
    let role = facts.role.as_deref();
    KNOWN_ROLES
        .iter()
        .copied()
        .find(|known| Some(*known) == role)
        .unwrap_or("AXUnknown")
}

/// A blocking worker must be able to check for a stop or a withdrawn grant
/// and mark the call as unsafe to replay, without the serving task's context.
#[derive(Clone)]
pub struct ElementEffects {
    work: CallWork,
    gate: Arc<dyn MutationGate>,
    witness: DispatchWitness,
    permitted: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ElementEffects {
    pub(in crate::computer_capability) fn new(
        work: CallWork,
        gate: Arc<dyn MutationGate>,
        witness: DispatchWitness,
    ) -> Self {
        Self {
            work,
            gate,
            witness,
            permitted: Arc::new(cerebellum_permissions::grant_enforcement::commit_checker()),
        }
    }

    /// Whether an effect would be allowed now. Unlike [`Self::permit`], asking changes
    /// nothing, so it can be asked before the app is read for the effect.
    pub(super) fn may_go_on(&self) -> bool {
        !self.work.dispatch_expired() && !self.gate.stopped() && (self.permitted)()
    }

    pub(super) fn permit(&self) -> Option<MayAct> {
        if self.work.dispatch_expired() {
            return None;
        }
        let leave = may_act(&*self.gate, &*self.permitted, &self.witness).ok()?;
        if self.work.dispatch_expired() || self.gate.stopped() {
            return None;
        }
        Some(leave)
    }

    pub(super) fn run<T>(
        &self,
        detail: Detail,
        effect: impl FnOnce(MayAct) -> T,
    ) -> Result<T, Value> {
        let leave = self
            .permit()
            .ok_or_else(super::quarantine::stopped_before_dispatch_reply)?;
        Ok(self.run_permitted(leave, detail, effect))
    }

    fn run_permitted<T>(
        &self,
        leave: MayAct,
        detail: Detail,
        effect: impl FnOnce(MayAct) -> T,
    ) -> T {
        let began = self.begin(detail);
        let result = effect(leave);
        self.returned(began);
        result
    }

    pub(super) fn begin(&self, detail: Detail) -> Option<cerebellum_core::activity::Begun> {
        let mut began = self.work.begin_effect()?;
        began.with(detail);
        Some(began)
    }

    pub(super) fn returned(&self, began: Option<cerebellum_core::activity::Begun>) {
        self.work.effect_returned(began);
    }
}

#[derive(Default)]
pub struct ElementReadback {
    pub(super) effects: ActionEffects,
    toggle: Option<ToggleReadback>,
    #[cfg(target_os = "macos")]
    background_lock: Option<super::fronting::FrontingLock>,
    #[cfg(windows)]
    windows_background_restore_admitted: bool,
}

/// The actions an element advertises, as a refusal may name them: only the
/// standard accessibility action constants, with any other name counted
/// rather than quoted, since an application can name a custom action with any
/// text it likes.
fn describe_actions(actions: &[String]) -> String {
    let standard: Vec<&str> = actions
        .iter()
        .map(String::as_str)
        .filter(|action| {
            action.len() <= 48
                && action.strip_prefix("AX").is_some_and(|rest| {
                    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphabetic())
                })
        })
        .collect();
    let custom = actions.len() - standard.len();
    let mut described = if standard.is_empty() {
        "no standard actions".to_string()
    } else {
        standard.join(", ")
    };
    if custom > 0 {
        described.push_str(&format!(" and {custom} custom action(s)"));
    }
    described
}

fn press_available(
    source: &dyn AppStateSource,
    facts: &ElementFacts,
    handle: &ElementHandle,
    capability: ComputerCapability,
) -> Result<&'static str, Value> {
    if is_blocked_menu_item(source, facts, handle) {
        return Err(blocked_menu_item_reply(facts.title.as_deref()));
    }
    // On ordinary content AXShowMenu opens a context menu, not the element's
    // primary action. Use it only for controls whose role is to open a menu.
    let action = if facts.actions.iter().any(|action| action == "AXPress") {
        "AXPress"
    } else if matches!(
        facts.role.as_deref(),
        Some("AXPopUpButton" | "AXMenuButton" | "AXComboBox")
    ) && facts.actions.iter().any(|action| action == "AXShowMenu")
    {
        "AXShowMenu"
    } else {
        return Err(json!({
            "outcome": "no_press_action",
            "reason": "press_not_offered",
            "remedy": format!(
                "this element offers {}, not a press for this role; nothing was done and the \
                 pointer was not used. Choose a nearby element that can be pressed, or call \
                 read_state for a fresh read",
                describe_actions(&facts.actions)
            ),
        }));
    };
    if capability == ComputerCapability::PressElement
        && source.reports_screen_geometry()
        && !super::action_effects::has_screen_position(source, handle)
        // Closed menu bar commands have no position but still accept AXPress.
        && !(facts.role.as_deref() == Some("AXMenuItem")
            && menu_bar_place(source, facts, handle).is_some())
    {
        return Err(json!({
            "outcome": "no_press_action",
            "remedy": "this element isn't visible on screen, so its effect can't be seen; nothing was pressed. Call read_state and choose a visible element, or ask the person",
        }));
    }
    Ok(action)
}

fn send_press(
    _leave: MayAct,
    source: &dyn AppStateSource,
    handle: &ElementHandle,
    action: &str,
) -> Result<(), ElementActionError> {
    if action == "AXShowMenu" {
        source.show_menu(handle)
    } else {
        source.press(handle)
    }
}

/// Press one element as a call does that `call` can stop, noted in `log`.
#[cfg(all(any(test, desktop_fixtures), target_os = "macos"))]
pub fn press_under_call(
    call: Arc<dyn super::call::DesktopCall>,
    log: &cerebellum_core::activity::ActivityLog,
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    handle: &ElementHandle,
) -> Value {
    let identity = super::activity::test_identity();
    let activity = Arc::new(super::activity::Activity::new(
        log,
        &identity,
        "computer.press_element",
    ));
    let effects = ElementEffects::new(
        CallWork::current().with_activity(Some(activity.clone())),
        Arc::new(super::quarantine::ArbiterGate(Some(call))),
        identity.witness,
    );
    let reply = press_blocking(
        source,
        &effects,
        &mut ElementReadback::default(),
        ComputerCapability::PressElement,
        grant,
        "e1",
        handle,
        None,
        None,
    );
    activity.end(reply["outcome"].as_str().unwrap());
    reply
}

/// Activate one element, preferring a press to opening its menu.
/// The caller adds any observed changes in the app to a completed reply.
#[allow(clippy::too_many_arguments)]
pub(super) fn press_blocking(
    source: &dyn AppStateSource,
    effects: &ElementEffects,
    readback: &mut ElementReadback,
    capability: ComputerCapability,
    grant: &ProcessGrant,
    element_id: &str,
    handle: &ElementHandle,
    imaged_window: Option<ImagedWindow>,
    fronted_baseline: Option<&dyn Fn() -> Option<bool>>,
) -> Value {
    #[cfg(target_os = "linux")]
    if let Some(reply) = addressed_floor(source, handle, false) {
        return reply;
    }
    let facts = match source.element_facts(handle) {
        Ok(facts) if facts.pid.is_none_or(|pid| pid == grant.pid) => facts,
        _ => return stale_element_reply(),
    };
    let action = match press_available(source, &facts, handle, capability) {
        Ok(action) => action,
        Err(reply) => return reply,
    };
    let toggle = (action != "AXShowMenu" && is_toggle(&facts)).then(|| {
        if let Some(baseline) = fronted_baseline {
            // Don't add a live query between the fronting bracket's last
            // person check and dispatch. The watched settle reads it after.
            ToggleReadback {
                before: baseline(),
                remaining: settle_bound(ComputerCapability::WriteText),
                result: Line::Unconfirmed,
            }
        } else {
            ToggleReadback::before(source, grant, handle)
        }
    });
    // Read just before dispatch, after the checks above: an action on an
    // element the application reports disabled does nothing, and saying so is
    // better than a completed reply with no effect. An unreadable state is
    // unknown, not disabled, so dispatch is still allowed.
    if source.element_enabled(handle) == Some(false) {
        let background = source
            .frontmost_pid()
            .is_some_and(|frontmost| frontmost != grant.pid);
        return element_disabled_reply(facts.title.as_deref(), element_id, background);
    }
    // The cursor animation and app activation can delay the press after the hit.
    if imaged_window.is_some_and(|window| {
        !hit_is_in_imaged_window(source, handle, Some(window.number))
            || !window.matches_current(source, grant)
    }) {
        return imaged_window_changed_reply();
    }
    readback.effects = ActionEffects::before(source, grant);
    #[cfg(target_os = "macos")]
    let arm =
        readback
            .effects
            .arm_background(readback.background_lock.as_ref(), &effects.work, grant);
    let dispatch = || {
        effects.run(Detail::Element(activity_role(&facts)), |leave| {
            #[cfg(target_os = "macos")]
            if let Some(arm) = &arm {
                return arm.sending_ax(|| send_press(leave, source, handle, action));
            }
            send_press(leave, source, handle, action)
        })
    };
    #[cfg(windows)]
    let dispatched = windows_background::sample_mutation(
        grant,
        readback.windows_background_restore_admitted,
        dispatch,
    );
    #[cfg(not(windows))]
    let dispatched = dispatch();
    #[cfg(windows)]
    let (dispatched, background_change) = match dispatched {
        Ok(result) => result,
        Err(reply) => return reply,
    };
    #[cfg(not(windows))]
    let dispatched = match dispatched {
        Ok(result) => result,
        Err(reply) => return reply,
    };
    readback.effects.sample(source, grant);
    let reply = match dispatched {
        Ok(()) => json!({"outcome": "completed"}),
        // The only error that can come from after the action was sent.
        Err(ElementActionError::Indeterminate) => maybe_sent_reply(action),
        Err(ElementActionError::Gone) => stale_element_reply(),
        #[cfg(target_os = "linux")]
        Err(ElementActionError::PlatformRefused(reason)) => {
            super::linux::semantic_element_refusal(reason)
        }
        // The screen locked, or its state became unreadable, between the
        // admission and the action: nothing was sent.
        #[cfg(windows)]
        Err(ElementActionError::PlatformRefused(
            cerebellum_computer::platform::windows::app_state::SCREEN_LOCKED,
        )) => super::screen_locked_reply(),
        Err(_) => json!({
            "outcome": "no_press_action",
            "reason": "press_refused",
            "remedy": if action == "AXShowMenu" {
                "the application refused to open the menu; read the state to see whether \
                 anything changed before trying again"
            } else {
                "the application refused the press; read the state to see whether \
                 anything changed before trying again"
            },
        }),
    };
    #[cfg(windows)]
    let reply = windows_background::apply(background_change, reply);
    if reply["outcome"] == "completed" {
        readback.toggle = toggle;
    }
    reply
}

fn is_toggle(facts: &ElementFacts) -> bool {
    matches!(
        facts.role.as_deref(),
        Some("AXCheckBox" | "AXRadioButton" | "AXSwitch" | "AXToggle")
    ) || matches!(facts.subrole.as_deref(), Some("AXSwitch" | "AXToggle"))
}

fn settled_toggle_value(read: &SessionRead, element_id: &str) -> Option<bool> {
    let mut nodes: Vec<_> = read.roots.iter().collect();
    while let Some(node) = nodes.pop() {
        if node.element_id.as_deref() == Some(element_id) {
            return node.description.toggle_value;
        }
        nodes.extend(&node.children);
    }
    None
}

struct ToggleReadback {
    before: Option<bool>,
    remaining: Duration,
    result: Line,
}

impl ToggleReadback {
    fn before(source: &dyn AppStateSource, grant: &ProcessGrant, handle: &ElementHandle) -> Self {
        let bound = settle_bound(ComputerCapability::WriteText);
        let start = Instant::now();
        let before = source.toggle_value(grant, handle, bound);
        Self {
            before,
            remaining: bound.saturating_sub(start.elapsed()),
            result: Line::Unconfirmed,
        }
    }

    fn confirm(
        &mut self,
        source: &dyn AppStateSource,
        grant: &ProcessGrant,
        handle: &ElementHandle,
        bound: Duration,
        mut stopped: impl FnMut() -> bool,
    ) {
        let mut last = None;
        let changed = poll_readback(Instant::now() + self.remaining.min(bound), |remaining| {
            if stopped() {
                last = None;
                return Some(None);
            }
            if remaining.is_zero() {
                return Some(None);
            }
            last = source.toggle_value(grant, handle, remaining);
            if stopped() {
                last = None;
                return Some(None);
            }
            match (self.before, last) {
                (Some(before), Some(after)) if before != after => Some(Some(after)),
                (None, _) => Some(None),
                _ => None,
            }
        })
        .flatten();
        self.result = match changed {
            Some(true) => Line::ToggleOn,
            Some(false) => Line::ToggleOff,
            None if last.is_some() && self.before == last => Line::ToggleUnchanged,
            None => Line::Unconfirmed,
        };
    }
}

fn poll_readback<T>(deadline: Instant, mut read: impl FnMut(Duration) -> Option<T>) -> Option<T> {
    loop {
        if let Some(result) = read(deadline.saturating_duration_since(Instant::now())) {
            return Some(result);
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        std::thread::sleep(SETTLE_POLL.min(deadline - now));
    }
}

/// The byte offset in `text` of a position counted in UTF-16 code units, the
/// way the accessibility API counts a selection. `None` when the position is
/// past the end or inside a character.
fn utf16_to_byte_offset(text: &str, utf16: usize) -> Option<usize> {
    let mut units = 0;
    for (byte, character) in text.char_indices() {
        if units == utf16 {
            return Some(byte);
        }
        units += character.len_utf16();
        if units > utf16 {
            return None;
        }
    }
    (units == utf16).then_some(text.len())
}

/// What the value must read back as after inserting `text` over the
/// selection `(start, length)` of `before`.
pub(crate) fn expected_after_insert(
    before: &str,
    selection: (usize, usize),
    text: &str,
) -> Option<String> {
    let start = utf16_to_byte_offset(before, selection.0)?;
    let end = utf16_to_byte_offset(before, selection.0.checked_add(selection.1)?)?;
    Some(format!("{}{}{}", &before[..start], text, &before[end..]))
}

fn send_text(
    _leave: MayAct,
    source: &dyn AppStateSource,
    handle: &ElementHandle,
    attribute: TextAttribute,
    text: &str,
) -> Result<(), ElementActionError> {
    source.write_text(handle, attribute, text)
}

pub(super) fn select_range(
    _leave: MayAct,
    source: &dyn AppStateSource,
    handle: &ElementHandle,
    range: (usize, usize),
) -> Result<(), ElementActionError> {
    source.select_range(handle, range)
}

/// Write text into one element and confirm it by
/// reading the value back until it matches or `readback_bound` passes.
///
/// Native fields may update asynchronously, so confirmation polls their value.
/// Web editors must never receive AXValue or AXSelectedText writes: those can
/// bypass the editor's state and leave the visible text impossible to edit.
#[cfg_attr(
    all(any(test, desktop_fixtures), target_os = "linux"),
    allow(clippy::too_many_arguments)
)]
pub(super) fn write_blocking(
    source: &dyn AppStateSource,
    effects: &ElementEffects,
    readback: &mut ElementReadback,
    grant: &ProcessGrant,
    handle: &ElementHandle,
    request: &ParsedWriteText,
    readback_bound: Duration,
    #[cfg(all(any(test, desktop_fixtures), target_os = "linux"))] timing: Option<
        &std::sync::Mutex<super::linux::WriteTimingForTest>,
    >,
) -> Value {
    let ParsedWriteText { text, mode, .. } = request;
    let (text, mode) = (text.as_str(), *mode);
    #[cfg(target_os = "linux")]
    if let Some(reply) = addressed_floor(source, handle, true) {
        return reply;
    }
    let facts = match source.element_facts(handle) {
        Ok(facts) if facts.pid.is_none_or(|pid| pid == grant.pid) => facts,
        _ => return stale_element_reply(),
    };
    // Decided before anything is written: a secure field is refused whatever
    // else about it would allow the write.
    if facts.is_secure() {
        return json!({
            "outcome": "secure_field_refused",
            "remedy": "this is a secure text field; nothing was written. Ask the person to fill \
                       it in themselves",
        });
    }
    match web_ancestry(source, grant, handle) {
        Some(true) => {
            return json!({
                "outcome": "web_content_needs_type",
                "reason": "web_content_needs_type",
                "remedy": "web editors must be typed into; press_element the field to place the caret, then use type, which appends at the caret and confirms by readback. To replace the whole text, press_element the field, then write_text with write_mode replace_value",
            });
        }
        Some(false) => {}
        None => return stale_element_reply(),
    }
    let (settable, attribute, action) = match mode {
        WriteMode::ReplaceValue => (facts.value_settable, TextAttribute::Value, "AXValue"),
        WriteMode::InsertAtCaret => (
            facts.selected_text_settable,
            TextAttribute::SelectedText,
            "AXSelectedText",
        ),
    };
    if !settable {
        return json!({
            "outcome": "element_not_settable",
            "remedy": "this element's text cannot be written through accessibility; nothing \
                       was written. Use type with this application as target to send keystrokes \
                       instead, or pick a settable element from read_state",
        });
    }
    let expected = match mode {
        WriteMode::ReplaceValue => text.to_string(),
        WriteMode::InsertAtCaret => {
            let before = source.text_value(handle);
            let selection = source.selected_range(handle);
            match (before, selection) {
                (Ok(Some(before)), Ok(Some(selection))) => {
                    match expected_after_insert(&before, selection, text) {
                        Some(expected) => expected,
                        None => {
                            return caret_unknown();
                        }
                    }
                }
                _ => return caret_unknown(),
            }
        }
    };
    // One attempt. Whether the application accepted the message or not, the
    // value read back is what decides, and nothing is retried as keystrokes.
    readback.effects = ActionEffects::before(source, grant);
    #[cfg(target_os = "macos")]
    let arm =
        readback
            .effects
            .arm_background(readback.background_lock.as_ref(), &effects.work, grant);
    let write = || {
        effects.run(Detail::Element(activity_role(&facts)), |leave| {
            #[cfg(target_os = "macos")]
            if let Some(arm) = &arm {
                return arm.sending_ax(|| send_text(leave, source, handle, attribute, text));
            }
            send_text(leave, source, handle, attribute, text)
        })
    };
    #[cfg(windows)]
    let written = windows_background::sample_mutation(
        grant,
        readback.windows_background_restore_admitted,
        write,
    );
    #[cfg(not(windows))]
    let written = write();
    #[cfg(windows)]
    let (written, background_change) = match written {
        Ok(result) => result,
        Err(reply) => return reply,
    };
    #[cfg(not(windows))]
    let written = match written {
        Ok(result) => result,
        Err(reply) => return reply,
    };
    #[cfg(target_os = "linux")]
    if let Err(ElementActionError::PlatformRefused(reason)) = written {
        return super::linux::semantic_element_refusal(reason);
    }
    #[cfg(windows)]
    if written
        == Err(ElementActionError::PlatformRefused(
            cerebellum_computer::platform::windows::app_state::SCREEN_LOCKED,
        ))
    {
        // The screen locked, or its state became unreadable, between the
        // admission and the write: nothing was sent.
        return windows_background::apply(background_change, super::screen_locked_reply());
    }
    readback.effects.sample(source, grant);
    let settle_started = Instant::now();
    let deadline = settle_started + readback_bound;
    let confirmed = written.is_ok()
        && poll_readback(deadline, |_| {
            readback.effects.sample(source, grant);
            matches!(source.text_value(handle), Ok(Some(after)) if after == expected).then_some(())
        })
        .is_some();
    #[cfg(all(any(test, desktop_fixtures), target_os = "linux"))]
    if let Some(timing) = timing {
        timing.lock().unwrap().settle = written.is_ok().then(|| settle_started.elapsed());
    }
    #[cfg(windows)]
    if matches!(written, Err(ElementActionError::Gone)) {
        return windows_background::apply(background_change, stale_element_reply());
    }
    let reply = if confirmed {
        json!({"outcome": "completed", "effect_status": "effect_observed"})
    } else if written == Err(ElementActionError::Indeterminate) {
        maybe_sent_reply(action)
    } else {
        json!({
            "outcome": "delivery_unconfirmed",
            "effect_status": "effect_indeterminate",
            "reason": if written.is_err() { "write_refused" } else { "readback_mismatch" },
            "remedy": "the element's value did not read back as the write should have left \
                       it; read the state before writing again, and do not retry by typing",
        })
    };
    #[cfg(windows)]
    let reply = windows_background::apply(background_change, reply);
    reply
}

#[cfg(windows)]
#[path = "element_actions/windows_background.rs"]
mod windows_background;

/// Follow only the addressed element's parents. Unlike a whole-app read,
/// these reads do not enable renderer accessibility through AXManualAccessibility.
/// Native and web fields can expose the same role, so an unknown or cyclic
/// ancestry must not be treated as native.
pub(super) fn web_ancestry(
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    handle: &ElementHandle,
) -> Option<bool> {
    let mut current = handle.clone();
    let mut visited: Vec<ElementHandle> = Vec::new();
    for _ in 0..64 {
        if visited.iter().any(|old| old.same_element(current.as_ref())) {
            return None;
        }
        let facts = source.element_facts(&current).ok()?;
        if facts.pid.is_some_and(|pid| pid != grant.pid) {
            return None;
        }
        match facts.role.as_deref()? {
            "AXWebArea" => return Some(true),
            "AXWindow" | "AXApplication" => return Some(false),
            _ => {}
        }
        let parent = source.element_parent(&current).ok()??;
        visited.push(current);
        current = parent;
    }
    None
}

fn caret_unknown() -> Value {
    json!({
        "outcome": "caret_position_unknown",
        "remedy": "the element's value or selection could not be read, so an insert could not be \
                   confirmed; nothing was written. Use write_mode replace_value instead",
    })
}

/// The result of hit-testing a point of an image.
pub(crate) enum PointHit {
    Element(ElementHandle),
    Nothing,
}

/// Find the element of the session's own application at a desktop point.
///
/// The hit test is scoped to that application, so an element of another
/// application on top of it is not what is found; an element reported as
/// belonging to another process anyway is treated as no hit.
pub(crate) fn hit_test(
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    point: (f64, f64),
) -> PointHit {
    match source.element_at_for_target(grant, point) {
        Ok(Some((handle, owner))) if owner.is_none_or(|owner| owner == grant.pid) => {
            PointHit::Element(handle)
        }
        _ => PointHit::Nothing,
    }
}

/// Give a hit element an id in the session so the diff can name it.
pub(crate) fn adopt(
    source: &dyn AppStateSource,
    sessions: &AppStateSessions,
    conversation_key: &str,
    grant: &ProcessGrant,
    handle: &ElementHandle,
) -> Result<String, Value> {
    match sessions.adopt(conversation_key, grant, handle) {
        Adoption::Numbered(id) => Ok(id),
        Adoption::Refusing => Err(blocked_menu_item_reply(
            source
                .element_facts(handle)
                .ok()
                .and_then(|facts| facts.title)
                .as_deref(),
        )),
        // Still pressable; it just cannot be named in the diff.
        Adoption::Full | Adoption::NoSession => Ok("unnumbered".to_string()),
    }
}

/// Whether a settle watches for the person's input while it polls.
pub enum PersonWatch<'a> {
    /// The settle always runs its course.
    #[cfg(any(test, desktop_fixtures))]
    NotWatched,
    /// The application is in front for this action. The closure is asked
    /// before and after every read and answers `true` once the person has
    /// acted; the settle then returns at once so the caller can restore.
    Watched(&'a mut dyn FnMut() -> bool),
    /// The action did not bring the application to the front, so the
    /// person's input goes where they aim it and is left to the next person
    /// check. Each read keeps the ordinary read budget
    /// ([`ReadBounds::default`]): a shorter one returns partial trees from
    /// slow applications such as Finder, and a partial tree would show up as
    /// removed lines in the reply and become the next baseline.
    ///
    /// The call may be answered while the settle runs, or the screen may lock.
    /// The closure is asked before and after every read and answers `true`
    /// once either happened. The settle then returns `None` without reading
    /// again or using the last read, so an answered call's worker does not
    /// keep its application marked busy, and an interface the lock hides is
    /// not taken for the action's effect.
    StopWhen(&'a dyn Fn() -> bool),
}

/// The element an action pressed, watched while the settle waits.
///
/// Some applications show a press on the pressed element itself a frame or
/// two after they redraw something else (a tab's value turns true after the
/// focus moved). Watching the element's own line lets the settle wait for
/// that, rather than stopping at the first redraw and replying before the
/// press shows.
#[derive(Clone, Copy)]
pub(crate) struct PressedElement<'a> {
    /// The element's id in the conversation's session, which names its line
    /// in the read taken before the press.
    pub(crate) element_id: &'a str,
    pub(crate) handle: &'a ElementHandle,
}

/// How far an action reply's "no change" can be trusted when its diff shows
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmptyDiff {
    /// The settle ran its whole bound without seeing a difference, and the
    /// last read was complete and equal to the read before the action.
    Confirmed,
    /// The settle stopped early on a difference the diff does not show, or
    /// its last read was partial: the effect may still be arriving.
    Unconfirmed,
    /// The settle ran out of time while the application was still changing.
    /// Even a diff that shows something may then miss the rest.
    StillChanging,
    /// The pressed element's own line changed, but the read the diff comes
    /// from does not show its new line.
    PressedElementChanged,
}

/// What a settle saw after an action: the read the reply's diff comes from,
/// and how far an empty diff in it can be trusted.
#[derive(Debug, Clone)]
pub(crate) struct SettledView {
    pub(crate) read: SessionRead,
    pub(crate) empty_diff: EmptyDiff,
    /// The press was on a menu item, and nothing outside the menus has changed
    /// yet.
    pub(crate) open_wait: Option<menu_settle::OpenWait>,
}

/// Wait for an effect without moving the baseline during polling. Only the
/// final read becomes the baseline and the conversation's last-seen focus,
/// so the reply's diff is always against the read taken before the action.
///
/// Without a pressed element to watch, the settle stops at the first read
/// that differs from that baseline. With one whose line the baseline holds,
/// it reads that element alone before each whole read, stops as soon as the
/// element's own line has changed, and otherwise stops on a difference only
/// once two reads in a row show the same tree: a redraw elsewhere can come a
/// frame before the press shows on the element.
///
/// A pressed item inside a menu has rules of its own, in [`menu_settle`]:
/// the menu that opens and closes with the press is not its effect.
///
/// With [`PersonWatch::Watched`], the settle returns without another read
/// once the person has acted. There is no final diff after interruption: an
/// AX read would delay the restore and could absorb the person's input into
/// the baseline. Each watched read is bounded by the time left in the settle
/// window, so the application is not held in front for the ordinary
/// four-second read budget, and a read that stops at that bound is partial:
/// it is neither shown nor adopted as the baseline, and the settle returns
/// `None` (no diff) rather than a wrong diff.
#[allow(clippy::too_many_arguments)]
pub(crate) fn settle_and_observe_view(
    source: &dyn AppStateSource,
    sessions: &AppStateSessions,
    conversation_key: &str,
    grant: &ProcessGrant,
    bound: Duration,
    expanding_menus: Option<&ElementEffects>,
    mut watch: PersonWatch<'_>,
    pressed: Option<PressedElement<'_>>,
    mut effects: Option<&mut ActionEffects>,
) -> Option<SettledView> {
    let deadline = Instant::now() + bound;
    let watched = matches!(watch, PersonWatch::Watched(_));
    let mut person_acted = || match &mut watch {
        #[cfg(any(test, desktop_fixtures))]
        PersonWatch::NotWatched => false,
        PersonWatch::Watched(acted) => acted(),
        PersonWatch::StopWhen(stopped) => stopped(),
    };
    if let Some((pressed, menu)) = pressed.and_then(|pressed| {
        let menu = sessions.menu_press(conversation_key, grant, pressed.element_id)?;
        Some((pressed, menu))
    }) {
        return menu_settle::settle(
            menu_settle::MenuSettle {
                source,
                sessions,
                conversation_key,
                grant,
                deadline,
                expanding_menus,
                fronted: watched,
                pressed,
                menu,
                menus_moved: false,
                said_before: None,
                returned_at: None,
            },
            &mut person_acted,
            effects,
        );
    }
    let before = sessions.latest(conversation_key, grant);
    let had_baseline = before.is_some();
    // The pressed element's line in the read before the press. Without it
    // there is nothing to compare the element against, so it is not watched.
    let pressed_before = pressed.and_then(|pressed| {
        let line = line_signature(&before.as_ref()?.roots, pressed.element_id)?;
        Some((pressed, line))
    });
    let mut previous_tree: Option<Vec<(u64, String)>> = None;
    loop {
        let interrupted = person_acted();
        if interrupted {
            return None;
        }
        let pressed_changed = pressed_before.as_ref().is_some_and(|(pressed, line)| {
            pressed_element_now(source, grant, pressed.handle, deadline).is_some_and(|now| {
                cerebellum_computer::app_state::render::describe(&now).signature() != *line
            })
        });
        let seen = SeenMarks::read(source, grant);
        let raw = settle_read(source, grant, expanding_menus, watched.then_some(deadline));
        if let Some(effects) = effects.as_deref_mut() {
            effects.sample(source, grant);
        }
        if person_acted() {
            return None;
        }
        match raw {
            // Only the shortened watched bound is treated as truncation.
            // Unreadable subtrees are not caused by that bound and are
            // adopted as before.
            Ok(read) if watched && read.limits_hit.any() => return None,
            Ok(read) => {
                let at_deadline = Instant::now() >= deadline;
                let differs = sessions.differs_from_baseline(conversation_key, grant, &read);
                let tree = pressed_before.is_some().then(|| tree_lines(&read));
                let stopped_changing = differs && tree.is_some() && tree == previous_tree;
                let done = at_deadline
                    || pressed_changed
                    || if pressed_before.is_some() {
                        stopped_changing
                    } else {
                        differs
                    };
                if done {
                    let observed = sessions.observe(conversation_key, grant, &read);
                    remember_settled(sessions, conversation_key, grant, seen);
                    let pressed_shown = pressed_before.as_ref().is_some_and(|(pressed, _)| {
                        let id = pressed.element_id;
                        observed.diff.changed.iter().any(|changed| changed == id)
                            || observed.diff.added.iter().any(|added| added == id)
                    });
                    let empty_diff = if pressed_changed && !pressed_shown {
                        EmptyDiff::PressedElementChanged
                    } else if !read.is_complete() {
                        EmptyDiff::Unconfirmed
                    } else if !had_baseline {
                        // With no earlier read the diff is empty by
                        // construction; a complete read is all there is.
                        EmptyDiff::Confirmed
                    } else if at_deadline && !differs && !pressed_changed {
                        EmptyDiff::Confirmed
                    } else {
                        EmptyDiff::Unconfirmed
                    };
                    return Some(SettledView {
                        read: observed,
                        empty_diff,
                        open_wait: None,
                    });
                }
                previous_tree = tree;
            }
            // Nothing could be read, so nothing is known about what changed.
            Err(_) => return None,
        }
        std::thread::sleep(SETTLE_POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

/// The line signature an element had in a read, found by its id.
fn line_signature(
    roots: &[cerebellum_computer::app_state::render::ObservedNode],
    element_id: &str,
) -> Option<String> {
    let mut stack: Vec<_> = roots.iter().collect();
    while let Some(node) = stack.pop() {
        if node.element_id.as_deref() == Some(element_id) {
            return Some(node.description.signature());
        }
        stack.extend(&node.children);
    }
    None
}

/// One whole read of a settle, bounded by `fronted_until` while the
/// application is in front and otherwise by the ordinary read budget.
fn settle_read(
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    expanding_menus: Option<&ElementEffects>,
    fronted_until: Option<Instant>,
) -> Result<RawAppState, AppStateReadError> {
    let mut bounds = ReadBounds::default();
    if let Some(deadline) = fronted_until {
        bounds.timeout = deadline.saturating_duration_since(Instant::now());
    }
    if let Some(effects) = expanding_menus {
        effects
            .run(Detail::Element("AXMenuBar"), |leave| {
                read_expanding_menus(leave, source, grant, bounds)
            })
            .unwrap_or(Err(AppStateReadError::Unreadable))
    } else {
        source.read_app_state(grant, bounds)
    }
}

fn read_expanding_menus(
    _leave: MayAct,
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    bounds: ReadBounds,
) -> Result<RawAppState, AppStateReadError> {
    source.read_app_state_expanding_menus(grant, bounds)
}

/// Remember the marks taken with a settle's last read as what the
/// conversation was shown.
fn remember_settled(
    sessions: &AppStateSessions,
    conversation_key: &str,
    grant: &ProcessGrant,
    seen: SeenMarks,
) {
    let mut seen = SeenMarks {
        after_agent_input: true,
        ..seen
    };
    // A missed reading says nothing about whether focus or the
    // window moved. Keep the last reading for that comparison,
    // and keep counting hardware input from when it was taken.
    let focus_unreadable = matches!(seen.focused, Reading::Unreadable);
    let window_unreadable = matches!(seen.window, Reading::Unreadable);
    if let Some(previous) = (focus_unreadable || window_unreadable)
        .then(|| sessions.last_seen(conversation_key, grant))
        .flatten()
    {
        if focus_unreadable && matches!(previous.focused, Reading::Read(_)) {
            seen.focused = previous.focused;
            seen.at = seen.at.min(previous.at);
        }
        if window_unreadable && matches!(previous.window, Reading::Read(_)) {
            seen.window = previous.window;
            seen.at = seen.at.min(previous.at);
        }
    }
    sessions.remember_seen(conversation_key, grant, seen);
}

/// The pressed element as it reads now, from a read of that element
/// alone (no children), bounded by the time left in the settle. `None` when
/// the time is up or the element cannot be read.
fn pressed_element_now(
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    handle: &ElementHandle,
    deadline: Instant,
) -> Option<RawElement> {
    let timeout = deadline.saturating_duration_since(Instant::now());
    if timeout.is_zero() {
        return None;
    }
    let bounds = ReadBounds {
        max_elements: 1,
        max_depth: 0,
        timeout,
    };
    let read = source
        .read_element_state(grant, handle, bounds, false)
        .ok()?;
    read.roots.into_iter().next()
}

/// Every element of a read with its line, in reading order: two reads with
/// the same lines show the same tree, so the application has stopped
/// changing between them.
fn tree_lines(read: &RawAppState) -> Vec<(u64, String)> {
    let mut lines = Vec::new();
    let mut stack: Vec<_> = read.roots.iter().rev().collect();
    while let Some(element) = stack.pop() {
        lines.push((
            element.handle.identity_hash(),
            cerebellum_computer::app_state::render::describe(element).signature(),
        ));
        stack.extend(element.children.iter().rev());
    }
    lines.push((read.unreadable_subtrees as u64, String::new()));
    lines
}

/// What an action reply says when the application could not be read after
/// the action: nothing is known of what changed, which is not "nothing
/// changed".
const DIFF_UNREADABLE: &str =
    "The application could not be read after the action, so what changed is unknown; \
     read_state to see its state.\n";

/// The line the read grammar gives a diff with nothing in it. Kept only when
/// the settle confirmed it ([`EmptyDiff::Confirmed`]).
pub(crate) const NO_CHANGE_SEEN: &str = "No change seen since the last read.\n";

/// What an empty diff says instead when the settle could not confirm that
/// nothing changed: it stopped on a difference the diff does not show, or
/// its last read was partial.
pub(crate) const CHANGE_UNCONFIRMED: &str =
    "No change confirmed yet: the application was still updating, or could not be read in \
     full, when this reply was taken, so the action's effect may not show here yet. \
     read_state again before acting or pressing again.\n";

/// What a reply adds to the changes it shows when the application was still
/// changing at the end of the settle.
pub(crate) const MORE_MAY_FOLLOW: &str =
    "The application was still changing when this reply was taken. Call read_state to see the rest.\n";

/// What a reply adds when the pressed element's own line changed but the
/// read its diff comes from does not show the new line.
pub(crate) const PRESSED_ELEMENT_CHANGED: &str =
    "The pressed element's own state changed, but the read after the press did not show \
     its new line. read_state to see it before acting or pressing again.\n";

/// Add what an action changed to its reply, as text in the read grammar,
/// with the cap's disclosure, the focused element and how much of the read
/// behind it could not be opened.
#[cfg(any(test, desktop_fixtures))]
#[cfg(any(test, desktop_fixtures))]
pub(crate) fn add_diff(reply: &mut Value, observed: Option<&SettledView>) {
    add_diff_view(reply, observed, &super::StateView::default());
}

#[cfg(test)]
mod settle_read_budget;

#[cfg(any(test, desktop_fixtures))]
pub fn add_no_observed_diff(reply: &mut Value) {
    add_diff(reply, None);
}

#[cfg(any(test, desktop_fixtures))]
pub fn settle_scripted_view(
    source: &dyn AppStateSource,
    sessions: &AppStateSessions,
    conversation: &str,
    grant: &ProcessGrant,
    bound: Duration,
    watch: PersonWatch<'_>,
) -> Option<()> {
    settle_and_observe_view(
        source,
        sessions,
        conversation,
        grant,
        bound,
        None,
        watch,
        None,
        None,
    )
    .map(|_| ())
}

pub(crate) fn add_diff_view(
    reply: &mut Value,
    settled: Option<&SettledView>,
    view: &super::StateView,
) -> Line {
    let Some(settled) = settled else {
        reply[STATE_TEXT_FIELD] = json!(DIFF_UNREADABLE);
        reply["unreadable_subtrees"] = json!(1);
        return Line::Unconfirmed;
    };
    let observed = &settled.read;
    use cerebellum_computer::app_state::render::{
        render_change_report_with_reserve, render_diff, StateHeader,
    };
    let narrowed = view.zoom.is_some() || !view.roles.is_empty() || view.text.is_some();
    let reserved = if matches!(
        reply["outcome"].as_str(),
        Some("completed" | "delivery_unconfirmed" | "dispatch_outcome_unknown" | "restore_failed")
    ) {
        Line::MaybeSent.bytes()
            + if narrowed {
                CHANGE_UNCONFIRMED.len()
            } else {
                match settled.empty_diff {
                    EmptyDiff::PressedElementChanged => PRESSED_ELEMENT_CHANGED.len(),
                    EmptyDiff::StillChanging => MORE_MAY_FOLLOW.len(),
                    EmptyDiff::Confirmed | EmptyDiff::Unconfirmed => 0,
                }
            }
    } else {
        0
    };
    let rendered = render_change_report_with_reserve(
        &StateHeader {
            app_name: "Application state",
            focused_element_id: observed.focused_element_id.as_deref(),
        },
        observed,
        &view.request(),
        reserved,
    );
    reply["state_report"] = json!(rendered.kind);
    if view.zoom.is_some() {
        reply["zoom_found"] = json!(rendered.zoom_found);
    }
    let mut text = rendered.text;
    let mut changed = rendered.kind == "replacement" || !narrowed && rendered.kind != "diff";
    if rendered.kind == "diff" {
        // "No change seen" is a claim that the read after the action equals
        // the read before it; it stays only where the settle confirmed that.
        let empty = text.starts_with(NO_CHANGE_SEEN);
        changed = !empty;
        match (settled.empty_diff, empty) {
            (EmptyDiff::Confirmed, _) => {}
            (EmptyDiff::Unconfirmed | EmptyDiff::StillChanging, true) => {
                text.replace_range(..NO_CHANGE_SEEN.len(), CHANGE_UNCONFIRMED);
            }
            (EmptyDiff::PressedElementChanged, true) => {
                text.replace_range(..NO_CHANGE_SEEN.len(), PRESSED_ELEMENT_CHANGED);
            }
            (EmptyDiff::PressedElementChanged, false) => text.push_str(PRESSED_ELEMENT_CHANGED),
            (EmptyDiff::StillChanging, false) => text.push_str(MORE_MAY_FOLLOW),
            (EmptyDiff::Unconfirmed, false) => {}
        }
    } else if narrowed {
        // A requested slice can hide every changed line. Use the same settled
        // read as the ordinary diff, not another read or just the matches.
        let diff = render_diff(
            &observed.roots,
            &observed.diff,
            observed.focused_element_id.as_deref(),
        );
        let status = if diff.text.starts_with(NO_CHANGE_SEEN) {
            match settled.empty_diff {
                EmptyDiff::Confirmed => NO_CHANGE_SEEN.to_string(),
                EmptyDiff::Unconfirmed | EmptyDiff::StillChanging => CHANGE_UNCONFIRMED.to_string(),
                EmptyDiff::PressedElementChanged => PRESSED_ELEMENT_CHANGED.to_string(),
            }
        } else {
            changed = true;
            // Count change lines, including those omitted by the diff cap,
            // but not the focused-element footer or the cap disclosure.
            let changed = diff
                .text
                .lines()
                .filter(|line| {
                    line.starts_with("+ ")
                        || line.starts_with("~ ")
                        || line.starts_with("Removed element IDs: ")
                })
                .count()
                + diff.truncation.map_or(0, |cap| cap.omitted_elements);
            let lines = if changed == 1 { "line" } else { "lines" };
            let mut status = format!(
                "{changed} {lines} changed; read_state without a filter to see them all.\n"
            );
            match settled.empty_diff {
                EmptyDiff::PressedElementChanged => status.push_str(PRESSED_ELEMENT_CHANGED),
                EmptyDiff::StillChanging => status.push_str(MORE_MAY_FOLLOW),
                EmptyDiff::Confirmed | EmptyDiff::Unconfirmed => {}
            }
            status
        };
        text.insert_str(0, &status);
    }
    reply[STATE_TEXT_FIELD] = json!(text);
    if let Some(truncation) = rendered.truncation {
        reply["truncation"] = json!({
            "reason": truncation.reason.as_str(),
            "omitted_elements": truncation.omitted_elements,
        });
    }
    if let Some(focused) = &observed.focused_element_id {
        reply["focused_element_id"] = json!(focused);
    }
    reply["unreadable_subtrees"] = json!(observed.unreadable_subtrees);
    if changed || settled.empty_diff == EmptyDiff::PressedElementChanged {
        Line::AppChanged
    } else if settled.empty_diff == EmptyDiff::Confirmed {
        Line::NoEffect
    } else {
        Line::Unconfirmed
    }
}

/// Whether an element action's `target` names the application the element
/// belongs to: its bundle identity, or the name it runs under.
///
/// A name is checked against the running applications; when they cannot be
/// read, a name cannot be confirmed or denied and is let through, because
/// the element already decides where the action lands. A bundle identity
/// needs no list to compare.
fn target_names_application(
    syntax: super::TargetSyntax,
    source: &dyn AppStateSource,
    target: &str,
    bundle_identity: &str,
    pid: u32,
) -> bool {
    let wanted = target.trim();
    if syntax.matches_identity(wanted, bundle_identity) {
        return true;
    }
    match source.running_apps() {
        Ok(apps) => apps
            .iter()
            .any(|app| app.pid == pid && super::target_resolution::same_name(&app.name, wanted)),
        Err(_) => !syntax.is_identity(wanted),
    }
}

/// The refusal for a `target` naming another application than the element's.
pub(crate) fn target_mismatch_reply(target: &str) -> Value {
    json!({
        "outcome": "target_mismatch",
        "target": target,
        "remedy": "target names a different application from the one this element or image \
                   belongs to, so nothing was done; drop target, or use an id read from the \
                   application target names",
    })
}

/// Who presses, for which call, and through which capability.
struct PressCall<'a> {
    identity: JournalIdentity,
    app_services: &'a Apps,
    consent: &'a ConsentContext,
    cancel: &'a CancelHandle,
    sessions: Arc<AppStateSessions>,
    capability: ComputerCapability,
}

enum PressTarget {
    Element {
        element_id: String,
        handle: ElementHandle,
    },
    Point {
        point: (f64, f64),
        /// The window-server number of the window the image shows; `None`
        /// when the image was registered without one.
        window_number: Option<u32>,
        imaged_window: Option<ImagedWindow>,
        /// The application's name, for the refusal's remedy.
        application_name: String,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct ImagedWindow {
    number: u32,
    frame: [f64; 4],
}

impl ImagedWindow {
    fn matches_current(self, source: &dyn AppStateSource, grant: &ProcessGrant) -> bool {
        self.frame.iter().all(|value| value.is_finite())
            && self.frame[2] > 0.0
            && self.frame[3] > 0.0
            && source.window_frame(grant, self.number) == Some(self.frame)
    }
}

fn imaged_window_changed_reply() -> Value {
    json!({
        "outcome": "state_changed_by_person",
        "reason": "window_changed",
        "remedy": "The window moved, resized, or its position could not be verified. Nothing was pressed. Call read_state again with include_image and choose a point on the new image.",
    })
}

/// Whether the element a point hit sits in the window the image shows.
///
/// The hit test is scoped to the application, not to a window, so it finds
/// the topmost element of that application at the point in any of its
/// windows: with a second window of the same application in front, that is
/// an element the image does not show. Only a positive identification of the
/// hit element's window as the imaged one counts; a window that cannot be
/// read, or an image with no remembered window, is not a match.
pub(crate) fn hit_is_in_imaged_window(
    source: &dyn AppStateSource,
    handle: &ElementHandle,
    window_number: Option<u32>,
) -> bool {
    match window_number {
        Some(expected) => source.element_window_number(handle) == Some(expected),
        None => false,
    }
}

/// The refusal for a point that does not land in the window the image shows,
/// or whose window could not be confirmed. Nothing was pressed or posted.
pub fn point_in_another_window_reply(application_name: &str, posted: &str) -> Value {
    json!({
        "outcome": "point_in_another_window",
        "remedy": format!(
            "the point lands on a different window of {application_name} than the image shows, \
             or that window could not be confirmed, so {posted}; read the app again and act by \
             element id, or bring that window forward"
        ),
    })
}

impl<B, D> super::ComputerPlane<B, D>
where
    B: cerebellum_computer::capture::CaptureBackend + Send + 'static,
    D: cerebellum_computer::platform::PlatformDriver + 'static,
{
    /// `computer.press_element`: press an element named by a state read.
    pub(super) async fn serve_press_element<C: cerebellum_core::clock::MonotonicClock>(
        &self,
        arguments: &Value,
        context: super::ServeContext<'_, C>,
    ) -> Value {
        let parsed = match parse_press_element(arguments) {
            Ok(parsed) => parsed,
            Err(refusal) => return refusal,
        };
        if !parsed.batch {
            return self
                .serve_press_single(
                    &parsed.element_ids[0],
                    parsed.target,
                    parsed.view,
                    context,
                    Vec::new(),
                )
                .await
                .into_reply();
        }
        let sessions = context.apps.app_state_sessions();
        let conversation = &context.identity.conversation_key;
        // A batch holds the first application's serialization lane throughout.
        // Refuse a different application's id at its step rather than acting
        // in an application whose lane this call does not own.
        let first = sessions.resolve(conversation, &parsed.element_ids[0]);
        let grant = match first {
            cerebellum_computer::app_state::session::ElementResolution::Live {
                bundle_identity,
                pid,
                process_generation,
                ..
            } => Some(ProcessGrant {
                bundle_identity,
                pid,
                process_generation_evidence: process_generation,
            }),
            _ => None,
        };
        let before = grant
            .as_ref()
            .and_then(|grant| sessions.latest_before_batch(conversation, grant));
        let mut steps = Vec::new();
        #[cfg(windows)]
        let mut background_change = None;
        let mut reply = json!({"outcome":"completed"});
        let mut acted = false;
        let mut unreadable = false;
        // Whether any step's own settle left its effect unconfirmed: the
        // combined diff below can then not claim that nothing changed either.
        let mut step_empty_diff = EmptyDiff::Confirmed;
        // Only the last step counts: a later settle has seen what an earlier
        // one missed.
        let mut still_changing = false;
        let mut single_line = None;
        // A batch brings its application forward at most once: the step that
        // needs it fronts, presses the rest of the batch with the application
        // in front, and makes one restore decision after the last of them.
        let mut batch_ending = None;
        let mut effects = Vec::new();
        let work = super::quarantine::CallWork::current();
        let mut index = 0;
        'steps: while index < parsed.element_ids.len() {
            let id = &parsed.element_ids[index];
            // Once the call has been answered, no later step starts: not its
            // press, and not the reads that would precede it.
            if index > 0 && work.must_end() {
                reply = super::quarantine::stopped_before_dispatch_reply();
                reply["stopped_at"] = json!(index + 1);
                break;
            }
            let different_app = match (grant.as_ref(), sessions.resolve(conversation, id)) {
                (
                    Some(first),
                    cerebellum_computer::app_state::session::ElementResolution::Live {
                        bundle_identity,
                        pid,
                        process_generation,
                        ..
                    },
                ) => {
                    first.bundle_identity != bundle_identity
                        || first.pid != pid
                        || first.process_generation_evidence != process_generation
                }
                _ => false,
            };
            let done = if different_app {
                PressDone::alone(target_mismatch_reply("batch application"))
            } else {
                let later = grant.as_ref().map_or_else(Vec::new, |first| {
                    same_application_steps(
                        sessions,
                        conversation,
                        first,
                        &parsed.element_ids[index + 1..],
                    )
                });
                self.serve_press_single(
                    id,
                    parsed.target.clone(),
                    super::StateView::default(),
                    context.clone(),
                    later,
                )
                .await
            };
            if done.ending.is_some() {
                batch_ending = done.ending;
            }
            if parsed.element_ids.len() == 1 {
                single_line = done.line;
            }
            for line in done.effects {
                if !effects.contains(&line) {
                    effects.push(line);
                }
            }
            for (offset, step_reply) in std::iter::once(done.reply).chain(done.later).enumerate() {
                let step = index + offset;
                reply = step_reply;
                #[cfg(windows)]
                if let Some(fronting) = reply.get("fronting") {
                    background_change = Some(fronting.clone());
                }
                let success = reply["outcome"] == "completed";
                acted |= success;
                unreadable |= success && reply[STATE_TEXT_FIELD] == DIFF_UNREADABLE;
                let step_text = reply[STATE_TEXT_FIELD].as_str().unwrap_or_default();
                still_changing = success && step_text.contains(MORE_MAY_FOLLOW);
                if success && step_text.contains(PRESSED_ELEMENT_CHANGED) {
                    step_empty_diff = EmptyDiff::PressedElementChanged;
                } else if success
                    && step_text.starts_with(CHANGE_UNCONFIRMED)
                    && step_empty_diff == EmptyDiff::Confirmed
                {
                    step_empty_diff = EmptyDiff::Unconfirmed;
                }
                steps.push(json!({
                    "step": step + 1,
                    "element_id": parsed.element_ids[step],
                    "outcome": reply["outcome"],
                }));
                if !success {
                    reply["stopped_at"] = json!(step + 1);
                    break 'steps;
                }
            }
            index = steps.len();
        }
        let mut combined_line = Line::Unconfirmed;
        if acted {
            if unreadable {
                add_diff_view(&mut reply, None, &parsed.view);
            } else if let Some((grant, after)) = grant
                .as_ref()
                .and_then(|grant| Some((grant, sessions.latest(conversation, grant)?)))
            {
                let combined = if let Some(before) = before {
                    sessions.changes_since(conversation, grant, &before, after)
                } else {
                    after
                };
                reply.as_object_mut().unwrap().remove("truncation");
                let empty_diff = match step_empty_diff {
                    EmptyDiff::PressedElementChanged => step_empty_diff,
                    _ if still_changing => EmptyDiff::StillChanging,
                    EmptyDiff::Confirmed if !combined.complete => EmptyDiff::Unconfirmed,
                    _ => step_empty_diff,
                };
                combined_line = add_diff_view(
                    &mut reply,
                    Some(&SettledView {
                        read: combined,
                        empty_diff,
                        open_wait: None,
                    }),
                    &parsed.view,
                );
            }
        }
        reply["steps"] = json!(steps);
        #[cfg(windows)]
        if let Some(fronting) = background_change {
            reply["fronting"] = fronting;
        }
        if let Some(ending) = &batch_ending {
            if reply["outcome"] == "dispatch_outcome_unknown" && ending.restore_failed() {
                Line::MaybeSent.prepend(&mut reply);
            }
        }
        let line =
            (reply["outcome"] == "completed").then_some(single_line.unwrap_or(combined_line));
        if let Some(ending) = &batch_ending {
            ending.apply(&mut reply);
        }
        append_lines(&mut reply, &effects);
        if let Some(line) = line {
            line.prepend(&mut reply);
        }
        reply
    }

    async fn serve_press_single<C: cerebellum_core::clock::MonotonicClock>(
        &self,
        element_id: &str,
        target: Option<String>,
        view: super::StateView,
        context: super::ServeContext<'_, C>,
        later: Vec<PressStep>,
    ) -> PressDone {
        let element_id = element_id.to_owned();
        let super::ServeContext {
            cancel,
            identity,
            apps: app_services,
            consent,
            ..
        } = context;
        let sessions = app_services.app_state_sessions().clone();
        let conversation_key = identity.conversation_key.clone();
        let (handle, bundle_identity, pid, generation) =
            match sessions.resolve(&conversation_key, &element_id) {
                cerebellum_computer::app_state::session::ElementResolution::Live {
                    handle,
                    bundle_identity,
                    pid,
                    process_generation,
                } => (handle, bundle_identity, pid, process_generation),
                cerebellum_computer::app_state::session::ElementResolution::Refusing => {
                    return PressDone::alone(blocked_menu_item_reply(
                        sessions
                            .refused_label(&conversation_key, &element_id)
                            .as_deref(),
                    ))
                }
                cerebellum_computer::app_state::session::ElementResolution::Stale => {
                    return PressDone::alone(stale_element_reply())
                }
                cerebellum_computer::app_state::session::ElementResolution::PreviousRun => {
                    return PressDone::alone(previous_run_reply())
                }
            };
        let binding = ProcessGrant {
            pid,
            bundle_identity,
            process_generation_evidence: generation,
        };
        if let Some(refusal) = self.check_element_target(target, &binding).await {
            let _ = consent.check_process(None);
            return PressDone::alone(refusal);
        }
        let (grant, admission) = match self
            .admit_element_session(app_services, &consent, &cancel, binding)
            .await
        {
            SessionAdmission::Admitted(grant, admission) => (grant, admission),
            SessionAdmission::Gone => return PressDone::alone(stale_element_reply()),
            SessionAdmission::Refused(reply) => return PressDone::alone(reply),
        };
        if let Some(locked) = self.locked_after_wait(admission.waited, &admission) {
            return PressDone::alone(locked);
        }
        if !self.uses_linux_semantics() {
            if let Some(mut refusal) = self
                .refuse_if_person_changed(
                    app_services,
                    &conversation_key,
                    &grant,
                    ActsOn::NamedElement,
                )
                .await
            {
                crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut refusal);
                return PressDone::alone(refusal);
            }
        }
        let mut done = self
            .press_and_diff(
                PressCall {
                    identity,
                    app_services,
                    consent: &consent,
                    cancel: &cancel,
                    sessions,
                    capability: ComputerCapability::PressElement,
                },
                grant,
                PressTarget::Element { element_id, handle },
                view,
                later,
            )
            .await;
        // Settled per press, so each step of a batch names its own end.
        let work = super::quarantine::CallWork::current();
        for reply in std::iter::once(&mut done.reply).chain(&mut done.later) {
            work.settle_for_lock(ComputerCapability::PressElement, reply);
        }
        crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut done.reply);
        done
    }

    /// `computer.press_point`: press whatever element of the image's own
    /// application is at a pixel of that image.
    pub(super) async fn serve_press_point<C: cerebellum_core::clock::MonotonicClock>(
        &self,
        arguments: &Value,
        context: super::ServeContext<'_, C>,
    ) -> Value {
        let parsed = match parse_press_point(arguments) {
            Ok(parsed) => parsed,
            Err(refusal) => return refusal,
        };
        let view = super::parse_state_view(arguments.as_object().expect("parsed object"))
            .expect("validated view");
        let super::ServeContext {
            cancel,
            identity,
            apps: app_services,
            consent,
            ..
        } = context;
        let sessions = app_services.app_state_sessions().clone();
        let conversation_key = identity.conversation_key.clone();
        let image_unknown = || {
            json!({
                "outcome": "image_reference_unknown",
                "remedy": "this image_id names no image this conversation holds for a running \
                           application; call read_state with include_image and use that image",
            })
        };
        let Some(image) = sessions.resolve_image(&conversation_key, &parsed.image_id) else {
            return image_unknown();
        };
        if let Some(refusal) = self
            .check_target(parsed.target.clone(), &image.bundle_identity, image.pid)
            .await
        {
            return refusal;
        }
        if parsed.x >= u64::from(image.width_px) || parsed.y >= u64::from(image.height_px) {
            return json!({
                "outcome": "point_out_of_bounds",
                "remedy": format!(
                    "the point must lie inside the image, which is {} by {} pixels",
                    image.width_px, image.height_px
                ),
            });
        }
        let (grant, admission) = match admit_session_app(
            app_services,
            &self.process_executable,
            &consent,
            &cancel,
            &image.bundle_identity,
            image.pid,
            &image.process_generation,
            true,
        )
        .await
        {
            SessionAdmission::Admitted(grant, admission) => (grant, admission),
            SessionAdmission::Gone => return image_unknown(),
            SessionAdmission::Refused(reply) => return reply,
        };
        if let Some(locked) = self.locked_after_wait(admission.waited, &admission) {
            return locked;
        }
        if let Some(mut refusal) = self
            .refuse_if_person_changed(
                app_services,
                &conversation_key,
                &grant,
                ActsOn::NamedElement,
            )
            .await
        {
            crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut refusal);
            return refusal;
        }
        let point = image
            .mapping
            .pixel_to_desktop(parsed.x as f64, parsed.y as f64);
        let geometry = sessions.image_window_geometry(&conversation_key, &parsed.image_id);
        let window_number = geometry.map(|(number, _)| number);
        let imaged_window =
            geometry.and_then(|(number, frame)| frame.map(|frame| ImagedWindow { number, frame }));
        let application_name = app_services.application_name(&grant);
        let mut reply = self
            .press_and_diff(
                PressCall {
                    identity,
                    app_services,
                    consent: &consent,
                    cancel: &cancel,
                    sessions,
                    capability: ComputerCapability::PressPoint,
                },
                grant,
                PressTarget::Point {
                    point,
                    window_number,
                    imaged_window,
                    application_name,
                },
                view,
                Vec::new(),
            )
            .await
            .into_reply();
        crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
        reply
    }

    /// `computer.write_text`: write text into an element through
    /// accessibility and confirm it by reading the value back.
    pub(super) async fn serve_write_text<C: cerebellum_core::clock::MonotonicClock>(
        &self,
        arguments: &Value,
        context: super::ServeContext<'_, C>,
    ) -> Value {
        let parsed = match parse_write_text(arguments) {
            Ok(parsed) => parsed,
            Err(refusal) => return refusal,
        };
        let view = super::parse_state_view(arguments.as_object().expect("parsed object"))
            .expect("validated view");
        let super::ServeContext {
            cancel,
            identity,
            apps: app_services,
            consent,
            grantee,
            clock,
            now_ms,
        } = context;
        let sessions = app_services.app_state_sessions().clone();
        let conversation_key = identity.conversation_key.clone();
        let (handle, bundle_identity, pid, generation) =
            match sessions.resolve(&conversation_key, &parsed.element_id) {
                cerebellum_computer::app_state::session::ElementResolution::Live {
                    handle,
                    bundle_identity,
                    pid,
                    process_generation,
                } => (handle, bundle_identity, pid, process_generation),
                cerebellum_computer::app_state::session::ElementResolution::PreviousRun => {
                    return previous_run_reply()
                }
                // A session-ending menu item has no text to write, and its id
                // was never shown; it names nothing writable.
                _ => return stale_element_reply(),
            };
        let binding = ProcessGrant {
            pid,
            bundle_identity: bundle_identity.clone(),
            process_generation_evidence: generation,
        };
        if let Some(refusal) = self
            .check_element_target(parsed.target.clone(), &binding)
            .await
        {
            let _ = consent.check_process(None);
            return refusal;
        }
        let (grant, admission) = match self
            .admit_element_session(app_services, &consent, &cancel, binding)
            .await
        {
            SessionAdmission::Admitted(grant, admission) => (grant, admission),
            SessionAdmission::Gone => return stale_element_reply(),
            SessionAdmission::Refused(reply) => return reply,
        };
        if let Some(locked) = self.locked_after_wait(admission.waited, &admission) {
            return locked;
        }
        if !self.uses_linux_semantics() {
            if let Some(mut refusal) = self
                .refuse_if_person_changed(
                    app_services,
                    &conversation_key,
                    &grant,
                    ActsOn::NamedElement,
                )
                .await
            {
                crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut refusal);
                return refusal;
            }
        }
        let work = super::quarantine::CallWork::current();
        if let Some(mut busy) = work.bind(&self.serializer.quarantine, &grant).await {
            crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut busy);
            return busy;
        }
        if parsed.mode == WriteMode::ReplaceValue && !self.uses_linux_semantics() {
            let source = self.app_state_source.clone();
            let check_grant = grant.clone();
            let check_handle = handle.clone();
            let check_work = work.clone();
            let web = tokio::task::spawn_blocking(move || {
                let _ax = check_work.bound_ax();
                let facts = source.element_facts(&check_handle).ok()?;
                (!facts.is_secure())
                    .then(|| web_ancestry(source.as_ref(), &check_grant, &check_handle))
                    .flatten()
            })
            .await
            .unwrap_or(None);
            if web == Some(true) {
                let replacement = super::web_replace::WebReplacement {
                    handle,
                    grant: grant.clone(),
                    text: parsed.text.clone(),
                };
                let (capability, mut input) = if parsed.text.is_empty() {
                    (
                        ComputerCapability::Keys,
                        json!({"target": bundle_identity, "keys": ["backspace"]}),
                    )
                } else {
                    (
                        ComputerCapability::Type,
                        json!({"target": bundle_identity, "text": parsed.text}),
                    )
                };
                for field in ["zoom", "text_filter", "role_filter"] {
                    if let Some(value) = arguments.get(field) {
                        input[field] = value.clone();
                    }
                }
                let mut reply = Box::pin(self.serve_synthetic_prepared(
                    capability,
                    &input,
                    super::ServeContext {
                        cancel,
                        identity,
                        apps: app_services,
                        consent,
                        grantee,
                        clock,
                        now_ms,
                    },
                    Some(replacement),
                ))
                .await;
                // Before the keystroke evidence is folded into this row's
                // fields, while the reply still says what was posted.
                work.settle_for_lock(ComputerCapability::WriteText, &mut reply);
                return super::web_replace::write_reply(reply);
            }
        }
        let foreground = self
            .front_for_foreground(
                super::fronting::FrontCall {
                    grant: &grant,
                    consent: &consent,
                    cancel: &cancel,
                    app_services,
                    conversation_key: &conversation_key,
                    input_follows: true,
                },
                &identity.witness,
            )
            .await;
        if let Some(mut refusal) =
            foreground.and_then(|front| front.refusal(&app_services.application_name(&grant)))
        {
            crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut refusal);
            return refusal;
        }
        let source = self.app_state_source.clone();
        let settle = settle_bound(ComputerCapability::WriteText);
        // The preview shows the addressed element's own window, whether or
        // not it is the focused one.
        let arrival = self.badges(app_services.application_name(&grant)).schedule(
            super::cursor::Identity::current(identity.agent_project_id.clone()),
            cerebellum_computer::cursor::CursorKind::Write,
            grant.clone(),
            super::cursor::ReadAim {
                preferred: Some(handle.clone()),
                focused: None,
            },
            None,
            super::cursor::WindowChoice::Element,
        );
        let watch = arrival.watch();
        if let Err(held) = self
            .hold_for_badge(
                arrival,
                &cancel,
                app_services,
                &conversation_key,
                &grant,
                ActsOn::NamedElement,
            )
            .await
        {
            let mut refusal = held.reply();
            crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut refusal);
            return refusal;
        }
        let gate = BadgeGate::new(work.gate_for(&grant), watch);
        let effects = ElementEffects::new(work.clone(), gate.clone(), identity.witness);
        #[cfg(all(any(test, desktop_fixtures), target_os = "linux"))]
        let timing = self
            .linux_session
            .as_ref()
            .and_then(|session| session.write_timing_for_test.clone());
        #[cfg(windows)]
        let restore_admitted = self.windows_background_restore_admitted;
        #[cfg(target_os = "macos")]
        let background_lock = self.self_fronting_lock(foreground.is_none());
        let mut reply = tokio::task::spawn_blocking(move || {
            let _ax = work.bound_ax();
            let mut readback = ElementReadback {
                #[cfg(target_os = "macos")]
                background_lock,
                #[cfg(windows)]
                windows_background_restore_admitted: restore_admitted,
                ..ElementReadback::default()
            };
            let refusal = check_linux_semantic_state(
                source.as_ref(),
                &sessions,
                &conversation_key,
                &grant,
                &handle,
                true,
                #[cfg(all(any(test, desktop_fixtures), target_os = "linux"))]
                timing.as_deref(),
            );
            let written = refusal.unwrap_or_else(|| {
                write_blocking(
                    source.as_ref(),
                    &effects,
                    &mut readback,
                    &grant,
                    &handle,
                    &parsed,
                    settle,
                    #[cfg(all(any(test, desktop_fixtures), target_os = "linux"))]
                    timing.as_deref(),
                )
            });
            let mut reply = if gate.refused_for_end() {
                cancelled_before_dispatch_reply()
            } else {
                written
            };
            if matches!(
                reply["outcome"].as_str(),
                Some("completed" | "delivery_unconfirmed")
            ) {
                let observed = settle_and_observe_view(
                    source.as_ref(),
                    &sessions,
                    &conversation_key,
                    &grant,
                    settle,
                    sessions
                        .zoom_expands_menus(&conversation_key, &grant, view.zoom.as_deref())
                        .then_some(&effects),
                    PersonWatch::StopWhen(&|| work.screen_locked()),
                    None,
                    Some(&mut readback.effects),
                );
                add_diff_view(&mut reply, observed.as_ref(), &view);
            }
            append_lines(&mut reply, &readback.effects.lines);
            reply
        })
        .await
        .unwrap_or_else(|_| maybe_sent_reply("write_text"));
        if let Some(front) = foreground {
            front.fronting.apply(&mut reply);
        }
        crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
        reply
    }

    /// Hold an action until its badge is on what it acts on, so the action
    /// and the badge's tap happen together. When a badge was drawn, the
    /// person had time to use the application while it travelled, so that is
    /// asked again here, right before the action is sent. `Err` says why the
    /// action will not be sent; nothing was sent for it.
    ///
    /// The wait counts against the call's work budget: past the work
    /// deadline, or once the call's dispatch gate closes, the action is not
    /// sent and the reply is the usual before-dispatch one.
    pub(super) async fn hold_for_badge(
        &self,
        arrival: Arrival,
        cancel: &CancelHandle,
        app_services: &Apps,
        conversation_key: &str,
        grant: &ProcessGrant,
        acts_on: ActsOn,
    ) -> Result<(), Held> {
        let screen_window = arrival.screen_window();
        let badge = arrival.watch();
        if !badge_landing(arrival, cancel).await? {
            return Ok(());
        }
        // A drawn on-screen badge gave the person time to minimize the target
        // or hide its app. Do not press into the window that has since left.
        // No-picture actions and background previews keep their usual dispatch.
        if let Some(window) = screen_window.get() {
            let source = self.app_state_source.clone();
            let checked = grant.clone();
            let window = window.clone();
            let work = super::quarantine::CallWork::current();
            let visible = tokio::task::spawn_blocking(move || {
                let _ax = work.bound_ax();
                source.application_hidden(&checked) == Some(false)
                    && source.window_minimized(&window) == Some(false)
            })
            .await;
            if !matches!(visible, Ok(true)) {
                if let Some(badge) = badge {
                    badge.hide();
                }
                return Err(Held::Refused(json!({
                    "outcome": "state_changed_by_person",
                    "reason": "window_changed",
                    "remedy": "The target window left the screen while the badge travelled, or its visibility could no longer be read. Nothing was sent. Call read_state, then act on what it shows.",
                })));
            }
        }
        match self
            .refuse_if_person_changed(app_services, conversation_key, grant, acts_on)
            .await
        {
            Some(refusal) => Err(Held::Refused(refusal)),
            None => Ok(()),
        }
    }

    /// The refusal for an action on an application the person used since
    /// this conversation was last shown it, or `None` when it may go ahead.
    ///
    /// Asked after the grant is held and before anything is sent, so a
    /// refusal has done nothing and a read followed by a retry is safe. The
    /// element and keystroke rows ask it; reads, waits and takeover pointer
    /// actions do not. The takeover actions are left out because they
    /// already refuse while the person is active.
    pub(super) async fn refuse_if_person_changed(
        &self,
        app_services: &Apps,
        conversation_key: &str,
        grant: &ProcessGrant,
        acts_on: ActsOn,
    ) -> Option<Value> {
        let source = self.app_state_source.clone();
        let sessions = app_services.app_state_sessions().clone();
        let conversation_key = conversation_key.to_string();
        let checked = grant.clone();
        let check = move || {
            person_check_before_action(
                source.as_ref(),
                &sessions,
                &conversation_key,
                &checked,
                acts_on,
            )
        };
        #[cfg(all(windows, feature = "desk-probe", debug_assertions))]
        let check = cerebellum_windows::desk_trace::carry(check);
        let change = tokio::task::spawn_blocking(check).await;
        #[cfg(all(windows, feature = "desk-probe", debug_assertions))]
        if change.is_err() {
            cerebellum_windows::desk_note!("person_check.observer", "branch=worker_did_not_return");
        }
        match change {
            Ok(Ok(PersonCheck::Changed(change))) => Some(state_changed_by_person_reply(
                &app_services.application_name(grant),
                change,
            )),
            Ok(Ok(PersonCheck::Unreadable)) => Some(person_change_unreadable_reply()),
            Ok(Ok(PersonCheck::Unchanged)) => None,
            Ok(Ok(PersonCheck::AppMovedFocus(line))) => {
                super::quarantine::CallWork::current().disclose(line);
                None
            }
            _ => Some(json!({
                "outcome": "observer_unavailable",
                "reason": "hardware_input_observer_unavailable",
                "remedy": "The module could not tell whether the person is using this app. \
                           Nothing was sent. Call read_state again after the hardware observer \
                           recovers to establish a new covered interval. Check hardwareInputObserver \
                           in module health; if Input Monitoring is switched off for it, switch it on \
                           and restart Browser and Computer Use with `ck module restart cerebellum` before reading again.",
            })),
        }
    }

    /// The refusal for an element action whose `target` names another
    /// application than the one the element or image belongs to, or `None`
    /// when it names that one or there is no target. Checked before any
    /// grant is asked for, so nobody is asked about an action that will not
    /// happen.
    async fn check_target(
        &self,
        target: Option<String>,
        bundle_identity: &str,
        pid: u32,
    ) -> Option<Value> {
        let target = target?;
        let source = self.app_state_source.clone();
        let bundle_identity = bundle_identity.to_string();
        let checked = target.clone();
        let syntax = self.target_syntax();
        let matches = tokio::task::spawn_blocking(move || {
            target_names_application(syntax, source.as_ref(), &checked, &bundle_identity, pid)
        })
        .await
        .unwrap_or(false);
        (!matches).then(|| target_mismatch_reply(&target))
    }

    async fn check_element_target(
        &self,
        target: Option<String>,
        binding: &ProcessGrant,
    ) -> Option<Value> {
        #[cfg(target_os = "linux")]
        if let Some(session) = &self.linux_session {
            if let Err(reason) = session.verify_bound(binding).await {
                return Some(super::linux::semantic_element_refusal(reason));
            }
            let target = target?;
            return match session.select_visible(&target).await {
                Ok((current, _)) if &current == binding => None,
                Err(reply) if reply["reason"] == "operator_app_blocked" => Some(reply),
                Err(reply) if reply["reason"] == APP_UPDATED => {
                    Some(super::linux::semantic_element_refusal(APP_UPDATED))
                }
                Err(reply) if reply["reason"] == "ambiguous_app" => Some(json!({
                    "outcome": "target_mismatch", "reason": "ambiguous_app",
                    "remedy": "choose an application name that matches just one running instance"})),
                _ => Some(target_mismatch_reply(&target)),
            };
        }
        self.check_target(target, &binding.bundle_identity, binding.pid)
            .await
    }

    async fn admit_element_session(
        &self,
        app_services: &Apps,
        consent: &ConsentContext,
        cancel: &CancelHandle,
        binding: ProcessGrant,
    ) -> SessionAdmission {
        #[cfg(target_os = "linux")]
        if let Some(session) = &self.linux_session {
            return match session
                .admit_bound(app_services, binding, None, consent, cancel)
                .await
            {
                Ok((grant, admission)) => SessionAdmission::Admitted(grant, admission),
                Err(crate::computer_capability::apps::AppRefusal::Resolution(reply)) => {
                    let reason = match reply["reason"].as_str() {
                        Some("no_supported_session") => "no_supported_session",
                        Some("operator_app_blocked") => "operator_app_blocked",
                        Some(APP_UPDATED) => APP_UPDATED,
                        _ if reply["outcome"] == "screen_locked" => "screen_locked",
                        _ => "stale_reference",
                    };
                    SessionAdmission::Refused(super::linux::semantic_element_refusal(reason))
                }
                Err(crate::computer_capability::apps::AppRefusal::Consent(
                    ConsentRefusal::Cancelled,
                )) => SessionAdmission::Refused(cancelled_before_dispatch_reply()),
                Err(crate::computer_capability::apps::AppRefusal::Consent(refusal)) => {
                    SessionAdmission::Refused(refusal.reply(None))
                }
            };
        }
        admit_session_app(
            app_services,
            &self.process_executable,
            consent,
            cancel,
            &binding.bundle_identity,
            binding.pid,
            &binding.process_generation_evidence,
            false,
        )
        .await
    }

    /// Press an element and, when the press went through, wait for its effect
    /// and add the diff. The press waits for the agent's badge to reach the
    /// element first, so the badge's tap and the press happen together.
    async fn press_and_diff(
        &self,
        call: PressCall<'_>,
        grant: ProcessGrant,
        target: PressTarget,
        view: super::StateView,
        later: Vec<PressStep>,
    ) -> PressDone {
        let PressCall {
            identity,
            app_services,
            consent,
            cancel,
            sessions,
            capability,
        } = call;
        let work = super::quarantine::CallWork::current();
        if let Some(busy) = work.bind(&self.serializer.quarantine, &grant).await {
            return PressDone::alone(busy);
        }
        let source = self.app_state_source.clone();
        let settle = settle_bound(capability);
        // Capture the acting agent on the async side: Tokio task-local
        // session identity does not follow work onto a blocking thread.
        let cursor_identity = super::cursor::Identity::current(identity.agent_project_id.clone());
        let conversation_key = identity.conversation_key.clone();
        // A point names no element, so the element under it is found first.
        let (element_id, handle, point, imaged_window) = match target {
            PressTarget::Element { element_id, handle } => (element_id, handle, None, None),
            PressTarget::Point {
                point,
                window_number,
                imaged_window,
                application_name,
            } => {
                let (source, sessions, grant, identity, work) = (
                    source.clone(),
                    sessions.clone(),
                    grant.clone(),
                    identity.clone(),
                    work.clone(),
                );
                let found = tokio::task::spawn_blocking(move || {
                    let _ax = work.bound_ax();
                    let another_window = || {
                        point_in_another_window_reply(
                            &application_name,
                            "nothing was pressed and the pointer was not used",
                        )
                    };
                    {
                        if window_number.is_none() {
                            return Err(another_window());
                        }
                        if !imaged_window
                            .is_some_and(|window| window.matches_current(source.as_ref(), &grant))
                        {
                            return Err(imaged_window_changed_reply());
                        }
                        match hit_test(source.as_ref(), &grant, point) {
                            // A window the image does not show gets no new element id.
                            PointHit::Element(handle)
                                if !hit_is_in_imaged_window(source.as_ref(), &handle, window_number) =>
                            {
                                Err(another_window())
                            }
                            PointHit::Element(handle) => {
                                adopt(source.as_ref(), &sessions, &identity.conversation_key, &grant, &handle)
                                    .map(|id| (id, handle))
                            }
                            PointHit::Nothing => Err(json!({
                                "outcome": "no_element_at_point",
                                "remedy": "nothing of this application is at that point; nothing was pressed \
                                           and the pointer was not used. Read the state again and choose an element",
                            })),
                        }
                    }
                })
                .await
                .unwrap_or_else(|_| Err(person_change_unreadable_reply()));
                match found {
                    Ok((id, handle)) => (id, handle, Some([point.0, point.1]), imaged_window),
                    Err(reply) => return PressDone::alone(reply),
                }
            }
        };
        // Check refusals that cannot benefit from fronting before drawing a
        // Pressing badge. Recheck at dispatch as the element may change while
        // the badge travels.
        let preflight = {
            let source = source.clone();
            let grant = grant.clone();
            let handle = handle.clone();
            let work = work.clone();
            tokio::task::spawn_blocking(move || {
                let _ax = work.bound_ax();
                #[cfg(target_os = "linux")]
                if let Some(reply) = addressed_floor(source.as_ref(), &handle, false) {
                    return Some(reply);
                }
                match source.element_facts(&handle) {
                    Ok(facts) if facts.pid.is_none_or(|pid| pid == grant.pid) => {
                        press_available(source.as_ref(), &facts, &handle, capability).err()
                    }
                    _ => Some(stale_element_reply()),
                }
            })
            .await
            .unwrap_or_else(|_| Some(stale_element_reply()))
        };
        if let Some(refusal) = preflight {
            return PressDone::alone(refusal);
        }
        let foreground = self
            .front_for_foreground(
                super::fronting::FrontCall {
                    grant: &grant,
                    consent,
                    cancel,
                    app_services,
                    conversation_key: &identity.conversation_key,
                    input_follows: true,
                },
                &identity.witness,
            )
            .await;
        if let Some(refusal) =
            foreground.and_then(|front| front.refusal(&app_services.application_name(&grant)))
        {
            return PressDone::alone(refusal);
        }
        // A press can bring its application forward only when the element
        // reads disabled while the application is in the background, and
        // only in background mode: foreground mode has already brought it
        // forward. The pre-read is one blocking hop, before any lock.
        let mut needs_front = false;
        let admission = self.fronting_admission(consent, false);
        if admission.mode == AppUse::Background && admission.may_front().is_ok() {
            let (source, work, handle) = (source.clone(), work.clone(), handle.clone());
            let pre_read = tokio::task::spawn_blocking(move || {
                let _ax = work.bound_ax();
                cerebellum_computer::dispatch::PressPreRead {
                    enabled: source.element_enabled(&handle),
                    frontmost: source.frontmost_pid(),
                }
            })
            .await;
            match pre_read {
                Ok(pre_read) => needs_front = pre_read.needs_front(grant.pid),
                Err(_) => return PressDone::alone(stale_element_reply()),
            }
        }
        // The preview shows the pressed element's own window: for a point
        // press, the element found under the point.
        let badges = self.badges(app_services.application_name(&grant));
        let arrival = badges.schedule(
            cursor_identity,
            cerebellum_computer::cursor::CursorKind::Press,
            grant.clone(),
            super::cursor::ReadAim {
                preferred: Some(handle.clone()),
                focused: None,
            },
            point,
            super::cursor::WindowChoice::Element,
        );
        let watch = arrival.watch();
        if let Err(held) = self
            .hold_for_badge(
                arrival,
                cancel,
                app_services,
                &conversation_key,
                &grant,
                ActsOn::NamedElement,
            )
            .await
        {
            return PressDone::alone(held.reply());
        }
        let gate = BadgeGate::new(work.gate_for(&grant), watch);
        let effects = ElementEffects::new(work.clone(), gate.clone(), identity.witness.clone());
        if needs_front {
            let later = (!later.is_empty()).then(|| {
                fronted_press::later_steps(
                    &badges,
                    app_services,
                    &self.process_executable,
                    consent,
                    &grant,
                    &identity.agent_project_id,
                    later,
                )
            });
            return self
                .press_fronted(FrontedPress {
                    identity,
                    app_services,
                    consent,
                    cancel,
                    sessions,
                    capability,
                    grant,
                    element_id,
                    handle,
                    imaged_window,
                    effects,
                    gate,
                    work,
                    settle,
                    view,
                    later,
                })
                .await;
        }
        #[cfg(windows)]
        let restore_admitted = self.windows_background_restore_admitted;
        #[cfg(target_os = "macos")]
        let background_lock = self.self_fronting_lock(foreground.is_none());
        let (mut reply, effects, line) = tokio::task::spawn_blocking(move || {
            let _ax = work.bound_ax();
            let mut readback = ElementReadback {
                #[cfg(target_os = "macos")]
                background_lock,
                #[cfg(windows)]
                windows_background_restore_admitted: restore_admitted,
                ..ElementReadback::default()
            };
            let press_at = Instant::now();
            let refusal = check_linux_semantic_state(
                source.as_ref(),
                &sessions,
                &identity.conversation_key,
                &grant,
                &handle,
                false,
                #[cfg(all(any(test, desktop_fixtures), target_os = "linux"))]
                None,
            );
            let mut reply = refusal.unwrap_or_else(|| {
                press_blocking(
                    source.as_ref(),
                    &effects,
                    &mut readback,
                    capability,
                    &grant,
                    &element_id,
                    &handle,
                    imaged_window,
                    None,
                )
            });
            if gate.refused_for_end() {
                reply = cancelled_before_dispatch_reply();
            }
            let mut line = None;
            let observed = if reply["outcome"] == "completed" {
                if let Some(toggle) = readback.toggle.as_mut() {
                    toggle.confirm(source.as_ref(), &grant, &handle, Duration::MAX, || {
                        work.must_end()
                    });
                }
                let observed = settle_and_observe_view(
                    source.as_ref(),
                    &sessions,
                    &identity.conversation_key,
                    &grant,
                    settle,
                    sessions
                        .zoom_expands_menus(
                            &identity.conversation_key,
                            &grant,
                            view.zoom.as_deref(),
                        )
                        .then_some(&effects),
                    PersonWatch::StopWhen(&|| work.screen_locked()),
                    Some(PressedElement {
                        element_id: &element_id,
                        handle: &handle,
                    }),
                    Some(&mut readback.effects),
                );
                let diff_line = add_diff_view(&mut reply, observed.as_ref(), &view);
                line = Some(
                    readback
                        .toggle
                        .as_ref()
                        .map_or(diff_line, |toggle| toggle.result),
                );
                observed
            } else {
                None
            };
            if view.zoom.is_none() && view.roles.is_empty() && view.text.is_none() {
                if let Some(observed) = &observed {
                    certify_press_reply_windows(
                        source.as_ref(),
                        &sessions,
                        &grant,
                        &identity.conversation_key,
                        &observed.read,
                        &reply,
                        press_at,
                    );
                }
            }
            (reply, readback.effects.lines, line)
        })
        .await
        .unwrap_or_else(|_| (maybe_sent_reply("press"), Vec::new(), None));
        if let Some(front) = foreground {
            front.fronting.apply(&mut reply);
        }
        PressDone {
            effects,
            line,
            ..PressDone::alone(reply)
        }
    }
}

mod menu_settle;

#[path = "fronted_menu.rs"]
mod fronted_menu;
#[path = "fronted_press.rs"]
mod fronted_press;
use fronted_press::{FrontedEnding, FrontedPress, PressStep};

/// What one press ended with, or, when the press brought its application
/// forward in a batch, what that fronted run of the batch's presses did.
struct PressDone {
    reply: Value,
    effects: Vec<String>,
    line: Option<Line>,
    /// The replies of the later batch steps the fronted run attempted, in
    /// order; empty for a press that ran alone.
    later: Vec<Value>,
    /// How the fronted run ended. It belongs on the reply that ends the
    /// action: the press's own for a single press, the batch's for a batch.
    ending: Option<FrontedEnding>,
}

impl PressDone {
    fn alone(reply: Value) -> Self {
        Self {
            reply,
            effects: Vec::new(),
            line: None,
            later: Vec::new(),
            ending: None,
        }
    }

    /// The reply of a press that is the whole action.
    fn into_reply(self) -> Value {
        let mut reply = self.reply;
        let mut line = self.line;
        if let Some(ending) = &self.ending {
            if reply["outcome"] == "dispatch_outcome_unknown" && ending.restore_failed() {
                line = Some(Line::MaybeSent);
            }
            ending.apply(&mut reply);
        }
        append_lines(&mut reply, &self.effects);
        if let Some(line) = line {
            line.prepend(&mut reply);
        }
        reply
    }
}

/// The later steps of a batch that a fronted run may press: the ids after the
/// current one, up to the first that does not name a live element of the
/// batch's application. That one is left to the batch, which refuses it at
/// its own step once the run is over.
fn same_application_steps(
    sessions: &AppStateSessions,
    conversation_key: &str,
    first: &ProcessGrant,
    ids: &[String],
) -> Vec<PressStep> {
    ids.iter()
        .map_while(|id| match sessions.resolve(conversation_key, id) {
            cerebellum_computer::app_state::session::ElementResolution::Live {
                handle,
                bundle_identity,
                pid,
                process_generation,
            } if bundle_identity == first.bundle_identity
                && pid == first.pid
                && process_generation == first.process_generation_evidence =>
            {
                Some(PressStep {
                    element_id: id.clone(),
                    handle,
                })
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_computer::app_state::source::{
        AppStateReadError, FixtureElementToken, RawAppState,
    };
    use cerebellum_core::activity::ActivityLog;
    use std::sync::Mutex;

    struct MenuSource {
        role: Option<&'static str>,
        actions: Vec<String>,
        calls: Mutex<Vec<&'static str>>,
        enabled: bool,
        indeterminate: bool,
        title: Option<String>,
        value: Mutex<String>,
    }

    impl MenuSource {
        fn new(actions: &[&str]) -> Self {
            Self {
                role: Some("AXPopUpButton"),
                actions: actions.iter().map(|action| (*action).into()).collect(),
                calls: Mutex::new(Vec::new()),
                enabled: true,
                indeterminate: false,
                title: None,
                value: Mutex::new(String::new()),
            }
        }
    }

    impl AppStateSource for MenuSource {
        fn reports_screen_geometry(&self) -> bool {
            true
        }
        fn element_frame(&self, _: &ElementHandle) -> Option<[f64; 4]> {
            Some([10.0, 10.0, 20.0, 20.0])
        }
        fn display_frames(&self) -> Option<Vec<[f64; 4]>> {
            Some(vec![[0.0, 0.0, 100.0, 100.0]])
        }
        fn read_app_state(
            &self,
            _: &ProcessGrant,
            _: ReadBounds,
        ) -> Result<RawAppState, AppStateReadError> {
            unreachable!("dispatch does not read the state tree")
        }

        fn element_facts(
            &self,
            handle: &ElementHandle,
        ) -> Result<ElementFacts, ElementActionError> {
            let parent = handle.same_element(&FixtureElementToken(2));
            Ok(ElementFacts {
                role: if parent {
                    Some("AXApplication")
                } else {
                    self.role
                }
                .map(str::to_owned),
                actions: self.actions.clone(),
                title: self.title.clone(),
                value_settable: true,
                ..Default::default()
            })
        }

        fn element_parent(
            &self,
            _: &ElementHandle,
        ) -> Result<Option<ElementHandle>, ElementActionError> {
            Ok(Some(Arc::new(FixtureElementToken(2))))
        }

        fn write_text(
            &self,
            _: &ElementHandle,
            _: TextAttribute,
            text: &str,
        ) -> Result<(), ElementActionError> {
            *self.value.lock().unwrap() = text.into();
            Ok(())
        }

        fn text_value(&self, _: &ElementHandle) -> Result<Option<String>, ElementActionError> {
            Ok(Some(self.value.lock().unwrap().clone()))
        }

        fn element_enabled(&self, _: &ElementHandle) -> Option<bool> {
            Some(self.enabled)
        }

        fn press(&self, _: &ElementHandle) -> Result<(), ElementActionError> {
            self.calls.lock().unwrap().push("AXPress");
            Ok(())
        }

        fn show_menu(&self, _: &ElementHandle) -> Result<(), ElementActionError> {
            self.calls.lock().unwrap().push("AXShowMenu");
            if self.indeterminate {
                Err(ElementActionError::Indeterminate)
            } else {
                Ok(())
            }
        }
    }

    fn fixture_grant() -> ProcessGrant {
        ProcessGrant {
            pid: 42,
            bundle_identity: "com.example.Editor".into(),
            process_generation_evidence: "generation-42".into(),
        }
    }

    fn press_fixture(source: &MenuSource) -> Value {
        let effects = ElementEffects::new(
            CallWork::current(),
            Arc::new(cerebellum_computer::dispatch::OpenGate),
            cerebellum_core::dispatch_witness::DispatchWitness::armed(),
        );
        fixture_press(source, &effects)
    }

    fn fixture_press(source: &MenuSource, effects: &ElementEffects) -> Value {
        let handle: ElementHandle = Arc::new(FixtureElementToken(1));
        press_blocking(
            source,
            effects,
            &mut ElementReadback::default(),
            ComputerCapability::PressElement,
            &fixture_grant(),
            "e1",
            &handle,
            None,
            None,
        )
    }

    fn activity_fixture(
        log: &ActivityLog,
        capability: &str,
    ) -> (Arc<super::super::activity::Activity>, ElementEffects) {
        let identity = super::super::activity::test_identity();
        let activity = Arc::new(super::super::activity::Activity::new(
            log, &identity, capability,
        ));
        let work = CallWork::current().with_activity(Some(activity.clone()));
        work.note_app(&fixture_grant().bundle_identity);
        (
            activity,
            ElementEffects::new(
                work,
                Arc::new(cerebellum_computer::dispatch::OpenGate),
                cerebellum_core::dispatch_witness::DispatchWitness::armed(),
            ),
        )
    }

    #[test]
    fn an_element_press_does_not_wait_for_a_blocked_log_writer() {
        use std::{io, sync::mpsc};

        struct BlockedWriter(mpsc::SyncSender<()>, mpsc::Receiver<()>);
        impl io::Write for BlockedWriter {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                let _ = self.0.try_send(());
                let _ = self.1.recv();
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (entered, blocked) = mpsc::sync_channel(1);
        let (release, blocker) = mpsc::channel::<()>();
        let log = ActivityLog::with_test_writer(BlockedWriter(entered, blocker));
        let (activity, _) = activity_fixture(&log, "computer.press_element");
        activity.end("completed");
        blocked
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
        let mut source = MenuSource::new(&["AXPress"]);
        source.role = Some("AXButton");
        let (activity, effects) = activity_fixture(&log, "computer.press_element");
        let (done, reply) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = fixture_press(&source, &effects);
            activity.end(result["outcome"].as_str().unwrap());
            done.send((result, source.calls.into_inner().unwrap()))
                .unwrap();
        });
        let result = reply.recv_timeout(Duration::from_secs(1));
        drop(release);
        worker.join().unwrap();
        let (reply, calls) = result.expect("press finished while the writer was blocked");
        assert_eq!(reply["outcome"], "completed", "{reply}");
        assert_eq!(calls, ["AXPress"]);
    }

    #[test]
    fn element_activity_contains_no_typed_text_title_path_or_filename() {
        let marks = [
            "typed_9762",
            "title_9762",
            "/home/private_9762/",
            "filename_9762.txt",
        ];
        let matches = |lines: &str| {
            marks
                .into_iter()
                .filter(|mark| lines.contains(mark))
                .count()
        };
        assert_eq!(
            matches(&json!({"text": marks.join(" ")}).to_string()),
            marks.len()
        );

        let log = ActivityLog::in_memory();
        let (activity, effects) = activity_fixture(&log, "computer.write_text");
        let handle: ElementHandle = Arc::new(FixtureElementToken(1));
        let mut source = MenuSource::new(&[]);
        source.role = Some("AXTextField");
        source.title = Some(marks[1].into());
        let text = format!("{} {}{}", marks[0], marks[2], marks[3]);
        let reply = write_blocking(
            &source,
            &effects,
            &mut ElementReadback::default(),
            &fixture_grant(),
            &handle,
            &ParsedWriteText {
                element_id: "e1".into(),
                target: None,
                text: text.clone(),
                mode: WriteMode::ReplaceValue,
            },
            Duration::from_secs(1),
            #[cfg(target_os = "linux")]
            None,
        );
        assert_eq!(reply["outcome"], "completed", "{reply}");
        assert_eq!(*source.value.lock().unwrap(), text);
        activity.end("completed");
        assert!(log.flush(Duration::from_secs(1)));
        let lines = log.lines();
        assert!(
            lines.contains("computer.write_text") && lines.contains("AXTextField"),
            "{lines}"
        );
        assert_eq!(matches(&lines), 0, "{lines}");
    }

    #[test]
    fn withdrawn_permission_at_the_element_boundary_sends_nothing() {
        struct Gate(Arc<AtomicBool>);
        impl MutationGate for Gate {
            fn begin_mutation(&self) -> bool {
                self.0.store(true, Ordering::SeqCst);
                true
            }
            fn stopped(&self) -> bool {
                false
            }
        }
        let log = ActivityLog::in_memory();
        let (activity, mut effects) = activity_fixture(&log, "computer.press_element");
        let gate_asked = Arc::new(AtomicBool::new(false));
        effects.gate = Arc::new(Gate(gate_asked.clone()));
        let witness = effects.witness.clone();
        effects.permitted = Arc::new(move || {
            assert!(gate_asked.load(Ordering::SeqCst));
            assert!(!witness.committed());
            false
        });
        let source = MenuSource::new(&["AXPress"]);
        let reply = fixture_press(&source, &effects);
        assert_eq!(reply["outcome"], "action_deadline_exceeded", "{reply}");
        assert!(source.calls.lock().unwrap().is_empty());
        assert!(!effects.witness.committed());
        activity.end(reply["outcome"].as_str().unwrap());
        assert!(log.flush(Duration::from_secs(1)));
        let note: Value = serde_json::from_str(log.lines().trim()).unwrap();
        assert_eq!(note["do"], "note");
    }

    #[test]
    fn a_menu_only_element_dispatches_show_menu() {
        for role in ["AXPopUpButton", "AXMenuButton", "AXComboBox"] {
            let mut source = MenuSource::new(&["AXShowMenu", "AXScrollToVisible"]);
            source.role = Some(role);
            let reply = press_fixture(&source);
            assert_eq!(reply["outcome"], "completed", "{role}: {reply}");
            assert_eq!(*source.calls.lock().unwrap(), ["AXShowMenu"]);
        }
    }

    #[test]
    fn a_context_menu_only_element_is_not_pressed() {
        for role in [
            Some("AXStaticText"),
            Some("AXGroup"),
            Some("AXButton"),
            Some("AXLink"),
            Some("AXUnknown"),
            None,
        ] {
            let mut source = MenuSource::new(&["AXShowMenu"]);
            source.role = role;
            let reply = press_fixture(&source);
            assert_eq!(reply["outcome"], "no_press_action", "{role:?}: {reply}");
            assert_eq!(reply["reason"], "press_not_offered", "{reply}");
            assert!(source.calls.lock().unwrap().is_empty(), "{role:?}");
        }
    }

    #[test]
    fn a_press_action_takes_precedence_over_show_menu() {
        let source = MenuSource::new(&["AXShowMenu", "AXPress"]);
        let reply = press_fixture(&source);
        assert_eq!(reply["outcome"], "completed", "{reply}");
        assert_eq!(*source.calls.lock().unwrap(), ["AXPress"]);
    }

    #[test]
    fn a_disabled_menu_button_never_dispatches() {
        let mut source = MenuSource::new(&["AXShowMenu"]);
        source.enabled = false;
        assert_eq!(press_fixture(&source)["outcome"], "element_disabled");
        assert!(source.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_menu_dispatch_timeout_names_show_menu_and_is_not_safe_to_retry() {
        let mut source = MenuSource::new(&["AXShowMenu"]);
        source.indeterminate = true;
        let reply = press_fixture(&source);
        assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
        assert_eq!(reply["detail"]["call"], "AXShowMenu");
        assert_eq!(reply["detail"]["dispatched"], true);
        assert_eq!(*source.calls.lock().unwrap(), ["AXShowMenu"]);
    }

    /// Offsets are UTF-16 code units, so a caret after an emoji (two units)
    /// lands after it in the UTF-8 text rather than inside it.
    #[test]
    fn an_insert_after_a_non_bmp_character_is_placed_after_it() {
        assert_eq!(
            expected_after_insert("a😀b", (3, 0), "X").as_deref(),
            Some("a😀Xb")
        );
        assert_eq!(expected_after_insert("a😀b", (2, 0), "X"), None);
        assert_eq!(
            expected_after_insert("hello", (1, 3), "EY").as_deref(),
            Some("hEYo")
        );
        assert_eq!(expected_after_insert("hi", (1, 5), "X"), None);
    }

    #[test]
    fn an_unread_identity_is_not_a_stale_element() {
        let grant = ProcessGrant {
            pid: 42,
            bundle_identity: "win-unsigned:fixture".into(),
            process_generation_evidence: "7".into(),
        };
        let same = |current: &ProcessGrant| current == &grant;
        assert!(matches!(session_process(Ok(grant.clone()), same), Ok(found) if found == grant));

        let unread = json!({
            "outcome": "consent_unavailable",
            "detail": {"reason": "app_identity_unreadable"},
            "remedy": "the application's identity could not be read; nothing was done, retry",
        });
        assert!(matches!(
            session_process(Err(unread.clone()), same),
            Err(SessionAdmission::Refused(reply)) if reply == unread
        ));

        let restarted = ProcessGrant {
            process_generation_evidence: "8".into(),
            ..grant.clone()
        };
        for gone in [Ok(restarted), Err(json!({"outcome": "not_running"}))] {
            assert!(matches!(
                session_process(gone, same),
                Err(SessionAdmission::Gone)
            ));
        }
    }

    #[test]
    fn only_standard_action_names_are_quoted() {
        assert_eq!(
            describe_actions(&["AXShowMenu".into(), "Name:open\nevil".into()]),
            "AXShowMenu and 1 custom action(s)"
        );
        assert_eq!(describe_actions(&[]), "no standard actions");
    }
}
