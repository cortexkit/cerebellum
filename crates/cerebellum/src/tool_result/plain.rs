//! The words a model reads for one reply.
//!
//! A tool-result/v1 reader shows the model only the reply's text and image parts;
//! the full reply travels beside them as structured content for programs.
//! Everything here therefore turns a reply object into plain sentences and
//! compact `name: value` lines, and never into JSON: a model handed a JSON
//! fragment spends attention parsing punctuation, and the operator's rule is
//! that none reaches it. Identifiers, codes, counts and flags that only a
//! program acts on stay in the structured copy; what a model needs to choose
//! its next call (an id to pass back, why a call was refused, what to do
//! next) is written out here.

use super::refusal_text;
use serde_json::{Map, Value};

/// Above this many bytes, the names of installed applications that are not
/// running are left out of the `list_apps` text and only counted. A full
/// Applications folder runs to several hundred names, which costs the model
/// thousands of tokens on every listing when it nearly always wants a running
/// application or one it can name.
const INSTALLED_NAMES_MAX_BYTES: usize = 3 * 1024;

/// A string, number or boolean as words, or a list of them joined with
/// commas. Objects and lists holding objects have no plain form here, so they
/// are left to the caller to describe member by member.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(true) => Some("yes".into()),
        Value::Bool(false) => Some("no".into()),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Array(_) | Value::Object(_) => None,
                other => scalar(other),
            })
            .collect::<Option<Vec<_>>>()
            .map(|items| items.join(", ")),
        Value::Null | Value::Object(_) => None,
    }
}

/// A code such as `state_changed_by_person` as the words it is made of.
fn words(code: &str) -> String {
    code.replace('_', " ")
}

/// Text as a sentence: first letter upper case and closing punctuation, so
/// remedies written as clauses read as sentences after the line before them.
pub(super) fn sentence(text: &str) -> String {
    let text = text.trim();
    let mut characters = text.chars();
    let Some(first) = characters.next() else {
        return String::new();
    };
    // A remedy may open with an action or field name (`list_apps shows…`),
    // which the model must type exactly, so such a word keeps its case.
    let first_word = text.split_whitespace().next().unwrap_or_default();
    let mut out: String = if first_word.contains(['_', '.']) {
        text.to_string()
    } else {
        first.to_uppercase().chain(characters).collect()
    };
    if !out.ends_with(['.', '!', '?', ':']) {
        out.push('.');
    }
    out
}

fn text<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

/// Which embedded sites the navigation guard left out of a page in the person's
/// Chrome, while the call itself finished.
fn embedded_blocked_line(object: &Map<String, Value>) -> Option<String> {
    let mut sites: Vec<String> = object
        .get("embedded_blocked")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    match object.get("embedded_blocked_more").and_then(Value::as_u64) {
        Some(1) => sites.push("1 more site".into()),
        Some(more) if more > 1 => sites.push(format!("{more} more sites")),
        _ => {}
    }
    let last = sites.pop()?;
    let sites = if sites.is_empty() {
        last
    } else {
        format!("{} and {last}", sites.join(", "))
    };
    Some(format!("Parts of this page from {sites} weren't loaded, because those sites aren't approved. That's fine unless you need them."))
}

/// What happened, for outcomes that say more than "it worked". `None` for a
/// plain success, which needs no line at all, and for a refusal whose remedy
/// already says what was observed.
fn outcome_line(code: &str, object: &Map<String, Value>) -> Option<String> {
    use crate::browser_choice::launch::{OFF_MESSAGE, STABLE_ABSENT_MESSAGE, UNVERIFIED_MESSAGE};

    let target = text(object, "target");
    let reason = text(object, "reason").or_else(|| {
        object
            .get("detail")
            .and_then(|detail| text_of(detail, "reason"))
    });
    Some(match code {
        "ok" | "completed" | "ready" => return None,
        "ability_failed" => {
            let detail = object.get("detail");
            let field = |key| {
                detail.and_then(|detail| text_of(detail, key))
                    .map(crate::ability_runtime::guest_text)
                    .filter(|value| !value.is_empty())
            };
            let message = field("message");
            let code = field("code");
            match (message, code) {
                (Some(message), Some(code)) => format!("The ability reported: {message:?} ({code:?})."),
                (Some(message), None) => format!("The ability reported: {message:?}."),
                (None, Some(code)) => format!("The ability reported error code {code:?}."),
                (None, None) => "Ability failed.".into(),
            }
        }
        "ability_deadline" => {
            crate::ability_catalog::wording::refusal_text(code)?.message.into()
        }
        "declined" => "The user declined, so nothing was done.".into(),
        "ability_setup_declined" => "The system asked the user for permission to this app's data, and the user declined or didn't answer, so nothing was read or changed. Don't try again unless the user asks for it.".into(),
        "ability_mail_limited" => "The user limited you to the mail assigned to you, so this mail ability isn't available to you. Only the user can lift the limit, in Alfonso.".into(),
        "ability_mail_limit_unknown" => "Browser and Computer Use couldn't check whether your mail access is limited, so it did nothing. Try again in a few minutes. If it still can't then, ask the user to update CortexKit.".into(),
        "ability_out_of_reach" if object.get("detail").and_then(|d| text_of(d, "kind")) == Some("site") => {
            "The ability is not allowed to use that site.".into()
        }
        "action_deadline_exceeded" => "The browser action ran out of time.".into(),
        _ if object.get("detail").and_then(|d| text_of(d, "kind")) == Some("browser_launch") => {
            let stage = object.get("detail").and_then(|d| {
                if text_of(d, "reason_code") == Some("deadline_expired") {
                    return Some("deadline_expired");
                }
                text_of(d, "launch_stage").or_else(|| text_of(d, "cause")).or_else(|| text_of(d, "reason_code")).or_else(|| text_of(d, "stage"))
            });
            match stage {
                Some("handshake_deadline" | "deadline_expired") => "The ability's browser did not start in time.".into(),
                Some("handshake_pipe_closed" | "pipe_closed") => "The browser connection closed before the ability's browser was ready.".into(),
                Some("handshake_child_exit" | "child_exit") => "The ability's browser exited before it was ready.".into(),
                Some("spawn") => "Browser and Computer Use could not start the browser process for this ability.".into(),
                Some("verify_image" | "verify_install") => "Browser and Computer Use could not verify the browser for this ability.".into(),
                Some(stage) => format!("The ability's browser did not start: {} ({}).", words(code), words(stage)),
                None => format!("The ability's browser did not start: {}.", words(code)),
            }
        }
        "profile_startup_indeterminate" if text(object, "cause") == Some("child_exit") => {
            super::BROWSER_ENDED.into()
        }
        "identity_unverifiable" if text(object, "reason_code") == Some("deadline_expired") => {
            "The browser did not start in time.".into()
        }
        "identity_unverifiable" | "executable_identity_mismatch" => UNVERIFIED_MESSAGE.into(),
        "executable_missing" => match text(object, "reason") {
            Some(reason @ (OFF_MESSAGE | STABLE_ABSENT_MESSAGE | UNVERIFIED_MESSAGE)) => reason.into(),
            _ => "Executable missing.".into(),
        },
        // Keep the code for programs. A failed focus check doesn't tell us
        // whether the field is secure.
        "secure_field_refused" if reason == Some("focus_unreadable") => {
            "Could not check the focused field.".into()
        }
        "secure_field_refused" if reason == Some("focus_not_moved") => {
            "The Tab in the text didn't move to another field.".into()
        }
        // These person checks saw a focus, window or value change, or input
        // while the app was in front, none of which shows who caused it. The
        // remedy names what was seen, so no line blames the person.
        "state_changed_by_person"
            if matches!(
                reason,
                Some("focus_changed" | "window_changed" | "input_seen" | "readback_mismatch")
            ) && text(object, "remedy").is_some_and(|remedy| !remedy.trim().is_empty()) =>
        {
            return None
        }
        // The message says what went wrong, which the remedy after it relies
        // on.
        "capture_launch_failed" => {
            sentence(text(object, "message").unwrap_or("Capture launch failed."))
        }
        // The app may be open but hidden, which the remedy says.
        "not_running"
            if text(object, "remedy")
                .is_some_and(crate::computer_capability::hidden_apps::app_might_be_open) =>
        {
            return None
        }
        "consent_pending" => match text(object, "ask_id") {
            Some(ask) => format!("Waiting for the person to answer a consent question (ask_id {ask})."),
            None => "Waiting for the person to answer a consent question.".into(),
        },
        "no_running_app_named"
            if text(object, "remedy") == Some(crate::computer_capability::INCOMPLETE_APP_LIST_REMEDY) =>
        {
            return None;
        }
        "no_running_app_named" => match target {
            Some(target) => format!("No running app is named {target}."),
            None => "No running app has that name.".into(),
        },
        "ambiguous_app" => {
            let names = object
                .get("candidates")
                .and_then(Value::as_array)
                .map(|candidates| {
                    candidates
                        .iter()
                        .map(|candidate| {
                            let name = text_of(candidate, "name").unwrap_or("unnamed");
                            match text_of(candidate, "bundle_identity") {
                                Some(bundle) => format!("{name} ({bundle})"),
                                None => name.to_string(),
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let subject = target.unwrap_or("The name");
            if names.is_empty() {
                format!("{subject} matches more than one app.")
            } else {
                format!("{subject} matches more than one app: {names}.")
            }
        }
        "invalid_request" => match (text(object, "field"), text(object, "reason")) {
            (Some(field), Some(reason)) => {
                format!("Invalid request: {field} is {}.", words(reason))
            }
            (Some(field), None) => format!("Invalid request: {field} is not accepted."),
            _ => "Invalid request.".into(),
        },
        "predicate_satisfied" => "The condition held.".into(),
        "timeout" => "Timed out: the condition was checked and never held.".into(),
        "indeterminate" => "Indeterminate: the target could not be read, which is not evidence that the condition is false.".into(),
        other => sentence(&words(other)),
    })
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn effect_line(status: &str, object: &Map<String, Value>) -> Option<String> {
    Some(match status {
        "effect_observed" => "The effect was observed.".into(),
        "no_effect_observed" => "No effect was observed.".into(),
        "not_dispatched" => "Nothing reached the app, so it is safe to retry.".into(),
        "effect_indeterminate" => match object.get("posts_returned").and_then(Value::as_u64) {
            Some(posts) => format!(
                "Whether it took effect is unknown; {posts} input posts returned before it stopped."
            ),
            None => "Whether it took effect is unknown.".into(),
        },
        _ => return None,
    })
}

/// Turn the structured wait record into the sentence the model reads.
/// Predicate kinds and read failures are codes in structured content, not
/// text for a model to parse as JSON.
fn wait_evidence_line(evidence: &str, outcome: Option<&str>) -> Option<String> {
    let evidence: Value = serde_json::from_str(evidence).ok()?;
    let status = evidence.get("status")?.as_str()?;
    let predicate = evidence
        .get("predicate")
        .and_then(|predicate| predicate.get("kind"))
        .and_then(Value::as_str)
        .map(|kind| match kind {
            "element_present" => "element presence",
            "element_absent" => "element absence",
            "element_focused" => "element focus",
            "element_value_equals" => "element value equality",
            "element_enabled_is" => "element enabled state",
            _ => "requested element",
        });

    if outcome == Some("cancelled") {
        return Some(match predicate {
            Some(predicate) => {
                format!(
                    "The wait for the {predicate} predicate was cancelled before it could finish."
                )
            }
            None => "The wait was cancelled before it could finish.".into(),
        });
    }

    match (outcome.unwrap_or(status), predicate) {
        ("predicate_satisfied" | "settled", Some(predicate)) => {
            Some(format!("The {predicate} predicate was satisfied."))
        }
        ("timeout" | "timed_out", Some(predicate)) => Some(format!(
            "The {predicate} predicate was not satisfied before the wait timed out."
        )),
        ("indeterminate", Some(predicate)) => {
            let unreadable = evidence
                .get("readback")
                .and_then(|readback| readback.get("unreadable_subtrees"))
                .and_then(Value::as_u64);
            if let Some(unreadable) = unreadable.filter(|count| *count > 0) {
                let parts = if unreadable == 1 { "part" } else { "parts" };
                Some(format!(
                    "The accessibility tree was incomplete ({unreadable} {parts} unreadable), so the {predicate} predicate could not be confirmed."
                ))
            } else {
                let reason = evidence
                    .get("reason")
                    .and_then(wait_reason_words)
                    .unwrap_or_else(|| "the target could not be read completely".into());
                Some(format!(
                    "The {predicate} predicate could not be confirmed because {reason}."
                ))
            }
        }
        ("indeterminate", None) => {
            let reason = evidence
                .get("reason")
                .and_then(wait_reason_words)
                .unwrap_or_else(|| "wait polling was unavailable".into());
            Some(format!(
                "The wait result could not be determined because {reason}."
            ))
        }
        _ => None,
    }
}

fn wait_reason_words(reason: &Value) -> Option<String> {
    let reason = match reason {
        Value::Object(object) => object.get("reason").and_then(Value::as_str)?.to_owned(),
        Value::String(reason) => {
            if let Ok(Value::Object(object)) = serde_json::from_str(reason) {
                object.get("reason").and_then(Value::as_str)?.to_owned()
            } else {
                reason.to_owned()
            }
        }
        _ => return None,
    };
    Some(
        match reason.as_str() {
            "partial_accessibility_tree" => "some accessibility parts could not be read",
            "read_deadline_exceeded" => {
                "the accessibility tree could not be read completely within the time limit"
            }
            "target_not_inspectable" => "the target application could not be read",
            "target_gone" => "the target application is no longer running",
            "target_replaced" => "the target application restarted during the read",
            "accessibility_permission_required" => "accessibility permission is required",
            "predicate_attribute_unavailable" => {
                "the requested accessibility attribute is unavailable"
            }
            "scoped_accessibility_read_unsupported" => {
                "scoped accessibility reading is unsupported on this platform"
            }
            "polling_task_unavailable" => "wait polling could not start",
            "cancelled_while_awaiting_consent" => {
                "the wait was cancelled while consent was pending"
            }
            _ => "the target could not be read completely",
        }
        .to_owned(),
    )
}

/// The caption that goes with an image part, and the facts a later
/// coordinate call must echo: its id and its pixel size.
fn image_caption(object: &Map<String, Value>) -> Option<String> {
    let image = object.get("image")?.as_object()?;
    let dimension = |key: &str| {
        image
            .get(&format!("{key}_px"))
            .or_else(|| image.get(key))
            .or_else(|| object.get(&format!("image_{key}_px")))
            .and_then(Value::as_u64)
    };
    let mut caption = match text(image, "image_id") {
        Some(id) => format!("Image {id}"),
        None => "Image".to_string(),
    };
    if let (Some(width), Some(height)) = (dimension("width"), dimension("height")) {
        caption.push_str(&format!(", {width}×{height} px"));
    }
    caption.push('.');
    Some(caption)
}

/// What a person's-browser cause code says happened, in words. The code comes
/// from the extension's closed vocabulary: `input.<event>.<main|subframe>` for a
/// trusted page input event that wasn't the agent's own,
/// `navigation.<main|subframe>` for a navigation the agent did not start,
/// `unrecognized` when the extension sent a code outside that vocabulary, and
/// `unknown` when it sent none. `None` for any other text.
fn cause_meaning(code: &str) -> Option<String> {
    let place = |frame: &str, page: &str, embedded: &str| match frame {
        "main" => Some(page.to_owned()),
        "subframe" => Some(embedded.to_owned()),
        _ => None,
    };
    Some(match code.split('.').collect::<Vec<_>>().as_slice() {
        ["input", event, frame] => {
            let what = match *event {
                "pointerdown" | "pointerup" | "mousedown" | "mouseup" | "click" => "a click",
                "dblclick" => "a double click",
                "keydown" | "keypress" | "keyup" => "a key press",
                "beforeinput" | "input" => "a change in a field",
                "wheel" => "a turn of the mouse wheel",
                "touchstart" | "touchend" => "a touch",
                _ => return None,
            };
            let place = place(frame, "on the page", "in an embedded page")?;
            format!("After your last read there was {what} {place}, not from you")
        }
        ["navigation", frame] => {
            let place = place(frame, "in the tab", "in an embedded frame")?;
            format!("After your last read another page was opened {place}, not by you")
        }
        ["unrecognized"] => {
            "The Alfonso extension saw a use of the page, but named it with a word this tool doesn't know".into()
        }
        ["unknown"] => {
            "The Alfonso extension saw a use of the page, but didn't say what it was".into()
        }
        _ => return None,
    })
}

/// Which person check stopped a person's-browser action, from the `detail` of
/// a `state_changed_by_person` reply: the extension's code for what last moved
/// the tab's interaction epoch, or which parts of the tab's committed document
/// changed. Without this line a model cannot tell a person's input from the
/// page reacting to the agent's own input. `None` for any other detail.
fn signal_line(detail: &Map<String, Value>) -> Option<String> {
    match text(detail, "check")? {
        "interaction_epoch" => {
            let cause = text(detail, "cause").unwrap_or("unknown");
            Some(match cause_meaning(cause) {
                Some(meaning) => format!("{meaning} (signal: {cause})."),
                None => format!("Signal: {cause}."),
            })
        }
        "committed_document" => {
            let changed = [
                ("history_entry_changed", "history entry"),
                ("history_index_changed", "history position"),
                ("history_length_changed", "history length"),
                ("url_changed", "URL"),
                ("loader_changed", "document loader"),
            ]
            .into_iter()
            .filter(|(key, _)| detail.get(*key).and_then(Value::as_bool) == Some(true))
            .map(|(_, part)| part)
            .collect::<Vec<_>>();
            Some(if changed.is_empty() {
                "Signal: committed_document (the tab's committed document changed).".into()
            } else {
                format!(
                    "Signal: committed_document (the tab's committed document changed: {}).",
                    changed.join(", ")
                )
            })
        }
        _ => None,
    }
}

/// What a refusal's `detail` adds that a model can act on. The rest of it
/// (internal step names, node ids, classifier facts) is diagnostics for
/// programs and stays structured.
fn detail_lines(detail: &Map<String, Value>, remedy: Option<&str>, lines: &mut Vec<String>) {
    if let Some(reason) = text(detail, "reason") {
        lines.push(format!("Reason: {}.", words(reason)));
    }
    if let (Some(method), Some(message)) = (text(detail, "method"), text(detail, "message")) {
        let message = message.trim_end_matches('.');
        lines.push(format!("Chrome rejected {method}: {message}."));
    }
    if let Some(signal) = signal_line(detail) {
        lines.push(signal);
    }
    match (text(detail, "field"), text(detail, "reason_code")) {
        (Some(field), Some(code)) => lines.push(format!("Field {field}: {}.", words(code))),
        (Some(field), None) => lines.push(format!("Field: {field}.")),
        (None, Some(code)) if text(detail, "reason").is_none() => {
            lines.push(format!("Reason: {}.", words(code)))
        }
        _ => {}
    }
    if let Some(permission) = text(detail, "permission") {
        lines.push(format!("Missing permission: {}.", words(permission)));
    }
    if let Some(label) = text(detail, "grant_label") {
        lines.push(format!("Grant asked for: {label}."));
    }
    if let Some(origin) = text(detail, "attempted_origin") {
        lines.push(format!("Site: {origin}."));
    }
    if let Some(hazard) = text(detail, "missing_hazard") {
        lines.push(format!("Undisclosed hazard: {hazard}."));
    }
    if let Some(request) = detail.get("grant_request").and_then(Value::as_object) {
        // The refusal's remedy names detail.grant_request, so the line keeps
        // that name and spells out the arguments open_grant takes.
        let members = ["origins", "hazards", "severity_tier"]
            .into_iter()
            .filter_map(|key| {
                let value = scalar(request.get(key)?)?;
                Some(format!(
                    "{key} {}",
                    if value.is_empty() {
                        "none".into()
                    } else {
                        value
                    }
                ))
            })
            .collect::<Vec<_>>();
        if !members.is_empty() {
            lines.push(format!("detail.grant_request: {}.", members.join("; ")));
        }
    }
    match (
        text(detail, "step"),
        detail.get("dispatched").and_then(Value::as_bool),
    ) {
        (Some(step), Some(false)) => lines.push(format!(
            "It stopped at the {} step; nothing was dispatched.",
            words(step)
        )),
        (Some(step), Some(true)) => lines.push(format!(
            "It stopped at the {} step, after input was dispatched.",
            words(step)
        )),
        _ => {}
    }
    if text(detail, "held_state") == Some("unknown") {
        lines.push("Whether input is still held down is unknown.".into());
    }
    // A remedy that points at `detail.<name>` needs that value in front of
    // the model, which cannot see the structured copy it names. The keys
    // above are skipped only when their own line printed them: `step`
    // prints only beside `dispatched`, and `reason_code` not beside a
    // `reason` without a `field`.
    let step_said = detail.get("dispatched").is_some_and(Value::is_boolean);
    let code_said = text(detail, "field").is_some() || text(detail, "reason").is_none();
    let said = [
        "reason",
        "field",
        "permission",
        "grant_label",
        "attempted_origin",
        "missing_hazard",
        "grant_request",
        "dispatched",
        "held_state",
        "check",
        "cause",
    ];
    for (key, value) in detail {
        if said.contains(&key.as_str())
            || (key == "step" && step_said)
            || (key == "reason_code" && code_said)
            || !remedy.is_some_and(|remedy| remedy.contains(&format!("detail.{key}")))
        {
            continue;
        }
        if let Some(value) = scalar(value) {
            lines.push(format!("detail.{key}: {value}"));
        } else if let Some(members) = value.as_object().and_then(object_members) {
            lines.push(format!("detail.{key}: {members}."));
        }
    }
}

/// An object's scalar members as `name value` pairs in name order,
/// `credential false; financial false; tier 2`, so a remedy that says to resubmit an object (a severity) can be
/// followed from the text alone. Booleans print as `true` and `false`, the
/// literals the resubmitted argument takes. A member that is itself an
/// object, or an array holding one, is left to the structured copy. `None`
/// when no member prints.
fn object_members(object: &Map<String, Value>) -> Option<String> {
    let members = object
        .iter()
        .filter_map(|(name, value)| {
            let value = match value {
                Value::Bool(flag) => flag.to_string(),
                Value::String(text) if text.is_empty() => "none".into(),
                Value::Array(items) if items.is_empty() => "none".into(),
                other => scalar(other)?,
            };
            Some(format!("{name} {value}"))
        })
        .collect::<Vec<_>>();
    (!members.is_empty()).then(|| members.join("; "))
}

/// The `list_apps` view: running applications one per line with what a
/// target needs, then installed ones by name only.
fn list_apps_text(object: &Map<String, Value>, apps: &[Value]) -> String {
    // Names are application text: one line each, so no name can pose as
    // another entry.
    let field = |app: &Value, key: &str| {
        text_of(app, key).map(cerebellum_computer::app_state::render::one_line)
    };
    let mut running = Vec::new();
    let mut installed = Vec::new();
    for app in apps {
        let name = field(app, "name").unwrap_or_default();
        if app.get("running").and_then(Value::as_bool) == Some(true) {
            let mut line = name;
            if let Some(bundle) = field(app, "bundle_identity") {
                line.push_str(&format!(" · {bundle}"));
            }
            if let Some(pid) = app.get("pid").and_then(Value::as_i64) {
                line.push_str(&format!(" · pid {pid}"));
            }
            if app.get("frontmost").and_then(Value::as_bool) == Some(true) {
                line.push_str(" · frontmost");
            }
            running.push(line);
        } else {
            installed.push(name);
        }
    }
    let mut out = String::new();
    if running.is_empty() {
        out.push_str("No running app is listed.\n");
    } else {
        out.push_str("Running apps:\n");
        for line in &running {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !installed.is_empty() {
        let block = installed.join(", ");
        if block.len() <= INSTALLED_NAMES_MAX_BYTES {
            out.push_str(&format!(
                "Installed, not running ({}): {block}\n",
                installed.len()
            ));
        } else {
            out.push_str(&format!(
                "{} installed apps that are not running are not shown; call list_apps with text_filter to find one by name or app id.\n",
                installed.len()
            ));
        }
    }
    if object.get("truncated").and_then(Value::as_bool) == Some(true) {
        out.push_str("The list stops at 500 apps.\n");
    }
    out
}

/// The main body of a reply: the application or page state, or the app
/// list. `None` when the reply carries neither.
pub(super) fn body(object: &Map<String, Value>) -> Option<String> {
    if let Some(apps) = object.get("apps").and_then(Value::as_array) {
        return Some(list_apps_text(object, apps));
    }
    // If the reply has no top-level page text, use text from its optional read_page object.
    text(object, "state_text")
        .or_else(|| {
            object
                .get("read_page")
                .and_then(Value::as_object)
                .and_then(|read_page| text(read_page, "state_text"))
        })
        .map(str::to_owned)
}

/// Every fact line for a reply, in reading order: what happened, the
/// remedy, then the few facts the next call needs. `settlement_note` false
/// leaves out the lines saying page settlement was not confirmed, which would
/// otherwise print for every person's-browser reply reporting `settled:
/// false` (see `super::omit_settlement_note`).
pub(super) fn facts(
    object: &Map<String, Value>,
    login_notice: Option<String>,
    settlement_note: bool,
    sent_unconfirmed: Option<super::Posted>,
) -> Vec<String> {
    let mut lines = Vec::new();
    let outcome = text(object, "outcome");
    let failed = sent_unconfirmed.is_none() && outcome.is_some_and(|code| !super::is_success(code));
    #[cfg(any(test, module_fixtures, organizer_changes_reviewed))]
    let own_text = crate::ability_use::organizer::replies::own_text(object);
    #[cfg(not(any(test, module_fixtures, organizer_changes_reviewed)))]
    let own_text: Option<&str> = None;
    let worded = login_notice.is_some() || own_text.is_some();
    if let Some(own_text) = own_text {
        lines.push(own_text.into());
    } else if sent_unconfirmed == Some(super::Posted::Keys) {
        lines.push("Keys were sent to the app, but their effect couldn't be confirmed.".into());
        lines.push("Call read_state to see the result before you send them again.".into());
    } else if sent_unconfirmed == Some(super::Posted::Text) {
        // The remedy says how much of the text was confirmed and what to do.
    } else if let Some(notice) = login_notice {
        lines.push(notice);
    } else if let Some(line) = outcome.and_then(|code| outcome_line(code, object)) {
        lines.push(line);
    }
    // A reply's own sentence says more than its code: which sender a Fonso may
    // use instead, which permission is missing, or who else got the email.
    if let Some(message) = text(object, "message")
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .filter(|message| !lines.iter().any(|line| line.contains(message)))
    {
        lines.push(message.into());
    }
    let remedy = text(object, "remedy")
        .filter(|remedy| !remedy.trim().is_empty())
        .filter(|remedy| *remedy != crate::computer_capability::stop_reply::STOPPED_DISPATCH_REMEDY)
        .filter(|remedy| !lines.iter().any(|line| line == *remedy));
    if let Some(remedy) = remedy {
        // Some remedies are only the next call's name, `close`.
        if remedy.trim().contains(char::is_whitespace) {
            lines.push(sentence(remedy));
        } else {
            lines.push(format!("Next: {}.", remedy.trim()));
        }
        // The remedy says what to do. Say what happened too, unless the remedy
        // already does.
        if let Some(cause) =
            refusal_text::cause_line(object).filter(|cause| failed && !remedy.contains(cause))
        {
            lines.push(cause.into());
        }
    } else if failed && !worded {
        lines.extend(
            refusal_text::text(object)
                .filter(|advice| !lines.iter().any(|line| line.contains(advice.as_str()))),
        );
    }
    if let Some(name) = text(object, "matched_app") {
        lines.push(format!("Using the running app {name}."));
    }
    if let Some(focused) = text(object, "focused_element_id") {
        lines.push(format!("Focused: {focused}."));
    }
    match object.get("unreadable_subtrees").and_then(Value::as_u64) {
        Some(1) => lines.push("1 part couldn't be read.".into()),
        Some(count) if count > 1 => lines.push(format!("{count} parts couldn't be read.")),
        _ => {}
    }
    if let Some(line) = text(object, "effect_status")
        .filter(|status| {
            // The text above already says so.
            !(sent_unconfirmed.is_some() || own_text.is_some()) || *status != "effect_indeterminate"
        })
        .and_then(|status| effect_line(status, object))
    {
        lines.push(line);
    }
    if text(object, "browser") == Some("user")
        && object.get("input_dispatched").and_then(Value::as_bool) == Some(true)
    {
        lines.push("Input was dispatched to the person's browser.".into());
    }
    if text(object, "browser") == Some("user") {
        // The tab handle identifies a tab the agent can use.
        if let Some(connected) = object.get("connected").and_then(Value::as_bool) {
            lines.push(if connected {
                "The Alfonso extension in Chrome is connected.".into()
            } else {
                "The Alfonso extension in Chrome is not connected.".into()
            });
            let tabs = object.get("tabs").and_then(Value::as_array);
            if let Some(tabs) = tabs.filter(|tabs| !tabs.is_empty()) {
                for tab in tabs {
                    let Some(handle) = text_of(tab, "tab") else {
                        continue;
                    };
                    let claimed = text_of(tab, "claim") == Some("claimed_by_this_route");
                    // A null site is a page without one. No `site` at all means
                    // the extension named none that could be shown.
                    let place = match tab.get("site") {
                        Some(Value::String(site)) => Some(format!("is on {site}")),
                        Some(Value::Null) => Some("shows a page without a site".into()),
                        _ => None,
                    };
                    lines.push(match (place, claimed) {
                        (Some(place), true) => {
                            format!("Available tab {handle} {place}. You claimed it.")
                        }
                        (Some(place), false) => format!(
                            "Available tab {handle} {place}. The person handed it over and no Fonso uses it."
                        ),
                        (None, true) => format!("Available tab {handle} is claimed."),
                        (None, false) => format!("Available tab {handle} is not claimed."),
                    });
                }
            } else {
                lines.push("No tabs are available. Ask the person to move a tab into the Fonso group or hand one over with the toolbar button.".into());
            }
        }
    }
    if text(object, "browser") == Some("user") && text(object, "outcome") == Some("ok") {
        if let Some(origin) = text(object, "origin") {
            lines.push(format!("Site access is authorized for {origin}."));
        }
    }
    // A login fill names the fields it filled and the site, never what went
    // into them; the reply holds nothing more for the model to read.
    if let (Some("ok"), Some(filled)) = (outcome, object.get("filled").and_then(Value::as_array)) {
        let fields = filled
            .iter()
            .filter_map(Value::as_str)
            .map(|field| match field {
                "otp" => "one-time code",
                other => other,
            })
            .collect::<Vec<_>>();
        if !fields.is_empty() {
            lines.push(match text(object, "origin") {
                Some(origin) => format!(
                    "Filled from the saved login on {origin}: {}.",
                    fields.join(", ")
                ),
                None => format!("Filled from the saved login: {}.", fields.join(", ")),
            });
            lines.extend(text(object, "note").map(str::to_owned));
        }
    }
    if text(object, "browser") != Some("user") && text(object, "outcome") == Some("ready") {
        let session = text(object, "browser_session_id").unwrap_or("unknown");
        lines.push(format!("Own browser session {session} is ready."));
        if let Some(disposition) = text(object, "profile_disposition") {
            lines.push(format!("Profile disposition: {}.", words(disposition)));
        }
        if let Some(lease) = object.get("lease").and_then(Value::as_object) {
            if let Some(timeout) = lease.get("idle_timeout_ms").and_then(Value::as_u64) {
                lines.push(format!("Idle timeout: {timeout} ms."));
            }
            if let Some(expiry) = text(lease, "idle_expires_at") {
                lines.push(format!("Idle lease expires at {expiry}."));
            }
        }
    }
    if settlement_note && object.get("settled").and_then(Value::as_bool) == Some(false) {
        lines.push("Page settlement was not confirmed.".into());
        if let Some(reason) = text(object, "settlement_reason") {
            lines.push(sentence(reason));
        }
    }
    if object
        .get("popup_activated_briefly")
        .and_then(Value::as_bool)
        == Some(true)
    {
        lines.push("A popup was activated briefly.".into());
    }
    if object.get("refs_truncated").and_then(Value::as_bool) == Some(true) {
        lines.push("Some actionable references were left out; take another snapshot with filters or zoom before acting on missing controls.".into());
    }
    if let Some(frames) = object
        .get("omitted_frames")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
    {
        lines.push(format!("Omitted {frames} embedded page frames."));
    }
    lines.extend(embedded_blocked_line(object));
    if let Some(steps) = object.get("steps").and_then(Value::as_array) {
        let steps = steps
            .iter()
            .map(|step| {
                let number = step.get("step").and_then(Value::as_u64).unwrap_or(0);
                let element = text_of(step, "element_id").unwrap_or("?");
                let outcome = text_of(step, "outcome").map(words).unwrap_or_default();
                format!("{number} {element} {outcome}")
            })
            .collect::<Vec<_>>();
        if !steps.is_empty() {
            lines.push(format!("Steps: {}.", steps.join("; ")));
        }
    }
    if let Some(step) = object.get("stopped_at").and_then(Value::as_u64) {
        lines.push(format!(
            "Stopped at step {step}; later presses were not attempted."
        ));
    }
    if text(object, "state_report") == Some("replacement") {
        lines.push("Most of the window changed, so this is its new outline.".into());
    }
    if object.get("zoom_found").and_then(Value::as_bool) == Some(false) {
        lines.push("The zoomed element is not there after the action.".into());
    }
    if let Some(truncation) = object.get("truncation") {
        let omitted = truncation
            .get("omitted_elements")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if text_of(truncation, "reason") == Some("label_truncated") && omitted == 0 {
            lines.push("Some long labels were shortened.".into());
        } else {
            lines.push(format!(
                "Shortened to fit the reply: {omitted} elements left out; zoom or filter to see them."
            ));
        }
    }
    if object.get("apps").is_none()
        && object.get("truncated").and_then(Value::as_bool) == Some(true)
    {
        lines.push("The text was cut short to fit the reply.".into());
    }
    if let Some(caption) = image_caption(object) {
        lines.push(caption);
    }
    if let Some(unavailable) = object.get("image_unavailable") {
        if let Some(reason) = text_of(unavailable, "reason") {
            let detail = unavailable.get("detail");
            let stop = object
                .get("fronting")
                .and_then(|f| text_of(f, "not_fronted_reason"));
            // A missed heartbeat and a failed permission check have the same
            // outcome here. Don't tell the person to change a permission.
            if reason == "fronting_unavailable" && stop == Some("observer_unavailable") {
                lines.push(
                    "No image: Computer Use could not check for user input, so it did not bring \
                     the app forward. If you need a picture, try read_state again once."
                        .into(),
                );
            } else {
                lines.push(image_unavailable_line(reason, detail));
            }
            if let Some(detail) = detail {
                // The before- and after-capture stages are already in the line
                // above. Their codes say `covered` even when visibility was
                // only unreadable, so they are left to the structured copy.
                let stage = text_of(detail, "stage").filter(|stage| {
                    !matches!(*stage, "covered_before_capture" | "covered_after_capture")
                });
                if let Some(stage) = stage {
                    lines.push(match text_of(detail, "prepare_error") {
                        Some(kind) => format!("Image withholding stage: {stage} ({kind})."),
                        None => format!("Image withholding stage: {stage}."),
                    });
                }
            }
        }
    }
    let read_page = object.get("read_page").and_then(Value::as_object);
    // A navigation that committed reports a page read it could not take
    // beside its own outcome, so say why the read is missing, what to do
    // instead, and which person check stopped it, if one did.
    if let Some(read) =
        read_page.filter(|read| text(read, "outcome").is_some_and(|code| !super::is_success(code)))
    {
        let why = text(read, "reason")
            .or_else(|| text(read, "outcome"))
            .unwrap_or_default();
        lines.push(format!("The page read was not taken: {}.", words(why)));
        if let Some(remedy) = text(read, "remedy").filter(|remedy| !remedy.trim().is_empty()) {
            lines.push(sentence(remedy));
        } else {
            lines.extend(refusal_text::text(read));
        }
        if let Some(signal) = read
            .get("detail")
            .and_then(Value::as_object)
            .and_then(signal_line)
        {
            lines.push(signal);
        }
    }
    let snapshot_id = text(object, "snapshot_id")
        .or_else(|| read_page.and_then(|read_page| text(read_page, "snapshot_id")));
    if let Some(snapshot) = snapshot_id {
        // A snapshot's own header already names its id; say it once.
        let state = text(object, "state_text")
            .or_else(|| read_page.and_then(|read_page| text(read_page, "state_text")));
        if !state.is_some_and(|state| state.contains(snapshot)) {
            lines.push(format!("snapshot_id: {snapshot}"));
        }
    }
    for key in ["browser_session_id", "tab"] {
        if key == "browser_session_id"
            && text(object, "browser") != Some("user")
            && text(object, "outcome") == Some("ready")
        {
            continue;
        }
        if let Some(value) = object.get(key).and_then(scalar) {
            lines.push(format!("{key}: {value}"));
        }
    }
    if let Some(url) = text(object, "url_final") {
        lines.push(format!("Now at {url}."));
    }
    if outcome != Some("consent_pending") {
        if let Some(ask) = text(object, "ask_id") {
            lines.push(format!("ask_id: {ask}"));
        }
    }
    if let Some(ms) = object.get("expires_in_ms").and_then(Value::as_u64) {
        lines.push(format!("Expires in {} s.", ms.div_ceil(1000)));
    }
    if let Some(terminal) = text(object, "terminal_outcome") {
        lines.push(format!("The session ended: {}.", words(terminal)));
    }
    if let Some(revoked) = object
        .get("revoked")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
    {
        lines.push(format!("Revoked: {revoked}."));
    }
    if let Some(pid) = object.get("pid").and_then(Value::as_i64) {
        lines.push(format!("pid {pid}."));
    }
    if object.get("has_window").and_then(Value::as_bool) == Some(false) {
        lines.push("It has no window yet.".into());
    }
    if outcome
        .is_some_and(|code| matches!(code, "launched" | "launched_no_window" | "already_running"))
        && object.get("frontmost").and_then(Value::as_bool) == Some(true)
    {
        lines.push("It made itself frontmost.".into());
    }
    if let Some(note) = text(object, "launch_note") {
        lines.push(sentence(note));
    }
    if let Some(evidence) = text(object, "evidence") {
        lines.push(
            wait_evidence_line(evidence, outcome)
                .unwrap_or_else(|| format!("Evidence: {evidence}.")),
        );
    }
    if text(object, "running_list") == Some("partial") {
        lines.push(
            "Not every running app could be identified, so an app that isn't listed may still be running."
                .into(),
        );
    }
    if text(object, "installed_list") == Some("partial") {
        lines.push(
            "Not every installed app could be read in time, so the installed list is partial."
                .into(),
        );
    }
    if text(object, "screen_lock_state") == Some("unknown") {
        lines.push("Whether the screen was locked could not be read; an empty or missing element may mean it was.".into());
    }
    if object.get("grant_persisted").and_then(Value::as_bool) == Some(false) {
        lines.push(
            "The allow-always answer holds for this conversation only; it could not be saved."
                .into(),
        );
    }
    if failed {
        refusal_lines(object, outcome.unwrap_or_default(), &mut lines);
    }
    lines
}

/// What a refusal adds beyond its sentence and remedy: the request field or
/// application it is about, and the detail that tells the model how to fix it.
fn refusal_lines(object: &Map<String, Value>, code: &str, lines: &mut Vec<String>) {
    if code == "internal_failure" {
        // The flat reply is often all the caller sees. Keep the diagnostic
        // identity even when the structured failure uses a top-level code.
        let detail = object.get("detail").and_then(Value::as_object);
        let identifier = [
            ("Stage", text(object, "stage")),
            ("Reason code", text(object, "reason_code")),
            ("Stage", detail.and_then(|detail| text(detail, "stage"))),
            (
                "Reason code",
                detail.and_then(|detail| text(detail, "reason_code")),
            ),
        ]
        .into_iter()
        .find_map(|(label, value)| {
            value
                .filter(|value| !value.trim().is_empty())
                .map(|value| (label, value))
        });
        lines.push(match identifier {
            Some((label, value)) => format!("{label}: {value}."),
            None => "Stage: unavailable (no stage or reason_code supplied).".into(),
        });
    }
    if code != "invalid_request" {
        if let Some(field) = text(object, "field") {
            lines.push(format!("Field: {field}."));
        }
        if let Some(reason) = text(object, "reason") {
            if !lines.iter().any(|line| line == reason) {
                lines.push(format!("Reason: {}.", words(reason)));
            }
        }
    }
    if !matches!(code, "no_running_app_named" | "ambiguous_app") {
        if let Some(target) = text(object, "target") {
            lines.push(format!("Target: {target}."));
        }
    }
    if let Some(bundle) = text(object, "bundle_identity") {
        lines.push(format!("App: {bundle}."));
    }
    if code != "ambiguous_app" {
        if let Some(candidates) = object.get("candidates").and_then(Value::as_array) {
            let names = candidates
                .iter()
                .filter_map(|candidate| text_of(candidate, "name"))
                .collect::<Vec<_>>();
            if !names.is_empty() {
                lines.push(format!("Candidates: {}.", names.join(", ")));
            }
        }
    }
    if let Some(instances) = object.get("instances").and_then(Value::as_array) {
        let instances = instances
            .iter()
            .filter_map(|instance| {
                let pid = instance.get("pid")?.as_i64()?;
                let windows = instance
                    .get("window_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                Some(format!("pid {pid} ({windows} windows)"))
            })
            .collect::<Vec<_>>();
        if !instances.is_empty() {
            lines.push(format!("Running instances: {}.", instances.join(", ")));
        }
    }
    if let Some(chord) = text(object, "chord") {
        lines.push(format!("Chord: {chord}."));
    }
    if let Some(scheme) = text(object, "scheme") {
        lines.push(format!("Scheme: {scheme}."));
    }
    if let Some(reason) = object
        .get("unreadable")
        .and_then(|unreadable| text_of(unreadable, "reason"))
    {
        lines.push(format!("Why: {}.", words(reason)));
    }
    if let Some(stage) = text(object, "stage").filter(|_| code != "internal_failure") {
        lines.push(format!("Stage: {}.", words(stage)));
    }
    if let Some(detail) = object.get("detail").and_then(Value::as_object) {
        detail_lines(detail, text(object, "remedy"), lines);
    }
}

/// Why the picture is missing, in words. The fronting limit is per call, not
/// a quota, and is named only when the read reports the limit it used.
///
/// `window_covered_may_be_stale` is the code for every picture that could not
/// be shown to match the window as it is now. A cover is only one way that
/// happens (the check can also be unreadable, or fail to prepare), so the
/// line names the check that failed, and when it ran, never a cover.
fn image_unavailable_line(reason: &str, detail: Option<&Value>) -> String {
    let administrator = cerebellum_computer::dispatch::NotFrontedReason::AdministratorWindowInFront;
    if reason == administrator.as_str() {
        return administrator.remedy().to_owned();
    }
    let stage = detail.and_then(|detail| text_of(detail, "stage"));
    if reason == "window_covered_may_be_stale" {
        return match stage {
            Some("covered_before_capture") => {
                "No image: the check before capture could not confirm that the whole window was \
                 visible, so no picture was taken."
            }
            Some("covered_after_capture") => {
                "No image: the check after capture could not confirm that the whole window was \
                 visible, so the picture was withheld."
            }
            Some("dock_witness") => {
                "No image: a window that macOS keeps over the screen, the Dock's or \
                 Notification Center's, lies over this window, and the check before capture could \
                 not see through it, so no picture was taken."
            }
            Some("prepare_failed") => {
                "No image: the visibility check could not be prepared before the app was brought \
                 forward, so no picture was taken."
            }
            _ => {
                "No image: the picture could not be confirmed to show the window as it is now, so \
                 it was withheld."
            }
        }
        .into();
    }
    if reason == "fronting_bound_exceeded" {
        let bound_ms = detail.and_then(|detail| detail["bound_ms"].as_u64());
        return match bound_ms {
            Some(bound) => format!(
                "No image: the app took longer than {bound} ms to come to the front and be \
                 captured, so the image was withheld and the previous app put back. This limit \
                 applies per call; try again."
            ),
            None => "No image: the app took too long to come to the front and be captured, so \
                     the image was withheld. Try again."
                .into(),
        };
    }
    format!("No image: {}.", words(reason))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fact_lines(reply: Value) -> Vec<String> {
        facts(reply.as_object().unwrap(), None, true, None)
    }

    #[test]
    fn an_incomplete_running_list_does_not_claim_the_app_is_absent() {
        let remedy = "The list of running apps could not be read completely. Try again once.";
        let lines = fact_lines(json!({
            "outcome": "no_running_app_named",
            "target": "Fixture",
            "remedy": remedy,
        }));
        assert_eq!(lines, [remedy]);
    }

    #[test]
    fn an_omitted_installed_app_list_suggests_a_platform_neutral_app_id() {
        let reply = json!({
            "apps": [{"name": "a".repeat(INSTALLED_NAMES_MAX_BYTES + 1), "running": false}],
        });
        assert_eq!(
            body(reply.as_object().unwrap()).unwrap(),
            "No running app is listed.\n1 installed apps that are not running are not shown; call list_apps with text_filter to find one by name or app id.\n"
        );
    }

    #[test]
    fn a_remedy_naming_an_object_detail_prints_its_members() {
        let lines = fact_lines(json!({
            "outcome": "invalid_request",
            "remedy": "resubmit with detail.required as the severity; a grant must cover that severity for this target",
            "detail": {
                "field": "severity",
                "reason_code": "severity_below_floor",
                "required": {"tier": 2, "credential": false, "financial": false},
            },
        }));
        assert!(
            lines.contains(&"detail.required: credential false; financial false; tier 2.".into()),
            "{lines:#?}"
        );
    }

    #[test]
    fn launch_refusals_explain_off_absence_and_verification_once() {
        let off = "Fonso browser is off. To turn it on, set Fonso browser to Automatic in Settings, then restart Browser and Computer Use with `ck module restart cerebellum`.";
        let absent = "The stable version of Google Chrome wasn’t found on this computer. Install it, then try again.";
        let unverified = "Couldn’t verify Google Chrome on this computer. Check the Chrome installation before trying again.";
        for (outcome, reason, remedy, expected) in [
            ("executable_missing", Some(off), None, off),
            ("executable_missing", Some(absent), None, absent),
            ("identity_unverifiable", Some(unverified), None, unverified),
            (
                "identity_unverifiable",
                Some("configured_digest_invalid"),
                Some(unverified),
                unverified,
            ),
            ("executable_identity_mismatch", None, None, unverified),
        ] {
            let facts = fact_lines(json!({"outcome":outcome, "reason":reason, "remedy":remedy}));
            assert_eq!(
                facts.iter().filter(|line| line.contains(expected)).count(),
                1,
                "{facts:?}"
            );
            assert!(facts
                .iter()
                .all(|line| !line.contains("browser.expected_identity")
                    && !line.contains("browser.executable_path")));
        }
    }

    #[test]
    fn a_remedy_naming_a_step_prints_it_without_a_dispatched_flag() {
        let lines = fact_lines(json!({
            "outcome": "internal_error",
            "remedy": "the CDP step in detail.step could not supply a valid response; if it persists, report detail.reason_code and detail.step",
            "detail": {"reason_code": "cdp_failure", "step": "DOM.querySelector"},
        }));
        assert!(
            lines.contains(&"detail.step: DOM.querySelector".into()),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_detail_the_remedy_does_not_name_stays_structured() {
        let lines = fact_lines(json!({
            "outcome": "authorization_denied",
            "remedy": "retry the browser action",
            "detail": {"required": {"tier": 2, "credential": false, "financial": false}},
        }));
        assert!(
            !lines.iter().any(|line| line.contains("detail.required")),
            "{lines:#?}"
        );
    }

    #[test]
    fn stale_image_explanation_names_the_failed_check_and_the_withholding_stage() {
        let lines = fact_lines(json!({
            "outcome": "completed",
            "image_unavailable": {
                "reason": "window_covered_may_be_stale",
                "detail": {"stage": "prepare_failed", "prepare_error": "dock_capture_lookup"}
            }
        }));
        assert!(
            lines.contains(
                &"No image: the visibility check could not be prepared before the app was \
                  brought forward, so no picture was taken."
                    .into()
            ),
            "{lines:#?}"
        );
        assert!(lines
            .contains(&"Image withholding stage: prepare_failed (dock_capture_lookup).".into()));
    }

    /// The stage's code names the Dock, but either system window can fail it.
    #[test]
    fn a_failed_sample_before_the_front_names_both_windows_it_may_be_about() {
        let line = image_unavailable_line(
            "window_covered_may_be_stale",
            Some(&json!({"stage": "dock_witness"})),
        );
        assert!(line.contains("Dock"), "{line}");
        assert!(line.contains("Notification Center"), "{line}");
        assert!(line.ends_with("no picture was taken."), "{line}");
    }

    #[test]
    fn a_fronting_refusal_alone_does_not_imply_a_failed_input_check() {
        for reason in ["fronting_unavailable", "person_active"] {
            let lines = fact_lines(json!({
                "outcome": "completed",
                "image_unavailable": {"reason":"fronting_unavailable"},
                "fronting": {"fronted":false, "not_fronted_reason":reason}
            }));
            assert!(
                lines.contains(&"No image: fronting unavailable.".into()),
                "{lines:?}"
            );
        }
    }

    #[test]
    fn an_overrun_fronting_bound_names_its_allowance_and_says_it_is_per_call() {
        for bound in [200, 175] {
            let lines = fact_lines(json!({
                "outcome": "completed",
                "image_unavailable": {
                    "reason": "fronting_bound_exceeded",
                    "detail": {"bound_ms": bound}
                }
            }));
            assert!(lines.contains(&format!(
                "No image: the app took longer than {bound} ms to come to the front and be \
                 captured, so the image was withheld and the previous app put back. This limit \
                 applies per call; try again."
            )));
        }
        assert_eq!(
            image_unavailable_line("restore_failed", None),
            "No image: restore failed."
        );
    }

    #[test]
    fn an_overrun_without_an_applied_bound_names_no_time_limit() {
        let lines = fact_lines(json!({
            "outcome": "completed",
            "image_unavailable": {"reason": "fronting_bound_exceeded"}
        }));
        assert!(lines.contains(
            &"No image: the app took too long to come to the front and be captured, so the image \
              was withheld. Try again."
                .into()
        ));
    }
}
