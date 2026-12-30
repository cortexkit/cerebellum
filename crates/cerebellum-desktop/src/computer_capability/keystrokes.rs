//! What the keystroke rows check and report around a dispatch: the secure
//! field check before anything is posted, what a background target needs,
//! how a fronting bracket's result reads on the wire, and whether typed text
//! can be shown to have arrived.

use cerebellum_computer::app_state::source::{
    AppStateSource, ElementHandle, RawElement, ReadBounds,
};
use cerebellum_computer::dispatch::{BracketReport, BracketStop, DispatchError, RestoreStatus};
use cerebellum_computer::platform::{
    HeldStateDisposition, PlatformDriver, ProcessEventRefusal, ProcessGrant,
};
use serde_json::{json, Value};

/// What a keystroke refusal says once typing may have begun: a post call
/// returned or failed, or a key may still be held. Post counts are input
/// events, not characters, so the sentence names no amount.
pub(crate) const INPUT_MAY_HAVE_REACHED: &str =
    "Some input may have reached the app. Check the field before typing again.";

pub(super) fn parse_type_request(
    object: &serde_json::Map<String, Value>,
) -> Result<super::ParsedSynthetic, Value> {
    use super::{
        invalid_synthetic_request, required_text, synthetic_field_reason, AccessibilityElementName,
        ActionKind, ParsedSynthetic, SyntheticAction,
    };

    let target = required_text(object, "target")?;
    let text = match object.get("text") {
        Some(Value::String(text)) => text.clone(),
        other => {
            return Err(invalid_synthetic_request(
                "text",
                synthetic_field_reason(other),
            ))
        }
    };
    if text.is_empty() {
        // An empty type plans zero events, so returning success for it would
        // be a handler reporting an action it never performed.
        return Err(invalid_synthetic_request("text", "empty_value"));
    }
    // The tool schema limit stays at 4096; the paced runtime limit leaves
    // room for readback before the caller cancels its request.
    if text.chars().count() > crate::computer_capability::budgets::TYPE_MAX_CHARACTERS {
        let mut refused = invalid_synthetic_request("text", "exceeds_maximum");
        refused["remedy"] = json!(format!(
            "Type at most {} characters per call; split longer text into several calls.",
            crate::computer_capability::budgets::TYPE_MAX_CHARACTERS,
        ));
        return Err(refused);
    }
    // Unicode typing follows the target's own insertion-point convention,
    // which replaces an active selection as ordinary typing does. Choosing
    // between replacing and inserting is what write_text's write_mode is for.
    Ok(ParsedSynthetic {
        action: SyntheticAction::type_text(text),
        target: target.clone(),
        chord: None,
        action_kind: ActionKind::Compose,
        placeholder_element: AccessibilityElementName::Identifier(target),
    })
}

pub(super) fn application_route<D: PlatformDriver>(
    admission: super::fronting::Admission,
    frontmost: bool,
    shortcut: bool,
    system_wide: bool,
) -> super::fronting::ChordRoute {
    use super::fronting::chord_route;
    if cfg!(windows) && D::uses_windows_input_bracket() {
        // Windows cannot deliver per process. An attended app grant may
        // use the temporary bracket, never app-use foreground mode.
        return chord_route(
            super::fronting::Admission {
                app_use_fronting_admitted: admission.bracket_admitted,
                ..admission
            },
            false,
            true,
            system_wide,
        );
    }
    chord_route(admission, frontmost, shortcut, system_wide)
}

/// Whether a shortcut acts outside the application it is meant for, so that it
/// needs the takeover permission. On Windows, Windows itself is asked whether
/// any program has registered the shortcut. Elsewhere a fixed list decides.
pub(super) fn shortcut_leaves_app(
    key: cerebellum_computer::platform::synthetic::SyntheticKey,
    modifiers: cerebellum_computer::platform::synthetic::SyntheticKeyModifiers,
    _windows_bracket: bool,
) -> bool {
    #[cfg(windows)]
    if _windows_bracket {
        return cerebellum_computer::platform::windows::fronting::chord_leaves_app(key, modifiers);
    }
    super::current_blocked_chord_platform()
        .and_then(|platform| super::system_wide_chord(modifiers, key, platform))
        .is_some()
}

pub(super) fn input_failure_detail(object: &serde_json::Map<String, Value>) -> bool {
    #[cfg(target_os = "linux")]
    if object.get("detail").is_some_and(|detail| {
        detail.get("reason").is_some_and(Value::is_string)
            && matches!(
                detail.get("held_state").and_then(Value::as_str),
                Some("none_held" | "released" | "unknown")
            )
    }) {
        return true;
    }
    cfg!(windows)
        && object
            .get("detail")
            .and_then(|detail| detail.get("reason"))
            .and_then(Value::as_str)
            .is_some_and(|reason| {
                matches!(
                    reason,
                    "observer_lost"
                        | "person_active"
                        | "foreground_changed"
                        | "target_elevated"
                        | "secure_field_focused"
                        | "focus_unreadable"
                        | "focus_not_known"
                        | "focus_changed"
                        | "caret_changed"
                        | "caret_unavailable"
                        | "caret_too_long"
                        | "grapheme_too_long"
                        | "held_input_unconfirmed"
                        | "piece_uncertain"
                        | "input_empty"
                        | "input_unsupported"
                        | "key_unsupported"
                        | "character_not_typable"
                        | "modifier_chord_needs_foreground"
                )
            })
}

#[cfg(windows)]
pub(super) fn windows_chord_refusal<D: PlatformDriver>(
    key: cerebellum_computer::platform::synthetic::SyntheticKey,
    modifiers: cerebellum_computer::platform::synthetic::SyntheticKeyModifiers,
) -> Option<Value> {
    (D::uses_windows_input_bracket() && !cerebellum_computer::platform::windows::fronting::chord_supported(key, modifiers)).then(|| json!({
        "outcome": "synthetic_unavailable",
        "reason": "key_unsupported",
        "remedy": "Windows app-scoped input cannot deliver this chord. Use an application control instead.",
    }))
}

/// The refusal of a text with a control character, which an app could act on
/// instead of entering it. Linux gives the same reason for a character it has
/// no key for.
#[cfg(windows)]
pub(super) fn windows_text_refusal<D: PlatformDriver>(text: &str) -> Option<Value> {
    let typable = cerebellum_computer::platform::windows::fronting::text_typable;
    (D::uses_windows_input_bracket() && !typable(text)).then(|| {
        json!({
            "outcome": "invalid_request",
            "field": "text",
            "reason": "character_not_typable",
            "remedy": "The text holds a control character that can't be typed, so nothing was \
                       typed. Take it out, then call type again. Tabs and line breaks are fine.",
        })
    })
}

#[cfg(windows)]
pub(super) fn windows_input_reply<D: PlatformDriver>(
    reply: &mut Value,
    hooks: Option<&super::fronting::CellHooks>,
    bracket: Option<&BracketReport>,
    shortcut: bool,
    typed_text: Option<String>,
) -> Option<String> {
    if D::uses_windows_input_bracket()
        && apply_windows_input_result(
            reply,
            shortcut,
            hooks.and_then(super::fronting::CellHooks::input_progress),
            bracket,
        )
    {
        None
    } else {
        typed_text
    }
}

#[cfg(windows)]
const BATCHED_TEXT_REMEDY: &str =
    "Part of this text was sent in a way that can go wrong on a very slow computer. Check it with read_state.";

/// What a reply says of a text that was sent to the end, but of which not all
/// was seen in the app. `parts` are the pieces it was sent in.
fn text_unconfirmed(confirmed: usize, parts: usize) -> String {
    let (seen, rest) = match confirmed {
        0 => (
            "None of the text was confirmed.".to_owned(),
            "It was sent, but not seen in the app",
        ),
        _ => (
            format!("{confirmed} of {parts} parts of the text were confirmed."),
            "The others were sent, but not seen in the app",
        ),
    };
    format!("{seen} {rest}. {READ_BEFORE_TYPING}")
}

const READ_BEFORE_TYPING: &str = "Call read_state before you type again.";

/// Say it in a reply that doesn't yet. A platform that types a text in one
/// piece and reads the field back afterwards knows only that it wasn't all there.
pub(super) fn say_text_unconfirmed(reply: &mut Value) {
    let said = reply["remedy"].as_str().unwrap_or_default();
    if !said.contains(READ_BEFORE_TYPING) {
        reply["remedy"] = json!(format!("{} {said}", text_unconfirmed(0, 1)).trim_end());
    }
}

/// What the person used when their own input stopped ours.
#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
enum PersonUsed {
    /// Our hooks saw it, and kept it from the app.
    KeyboardOrMouse,
    /// No hook sees a touch. The app got it.
    Screen,
}

/// The remedy of an input action that the person's own input stopped. `sent`,
/// the remedy so far, comes first: it says that some input may have arrived.
#[cfg(any(windows, test))]
fn person_stop_remedy(sent: Option<&str>, used: PersonUsed, shortcut: bool) -> String {
    let (what, lost) = match used {
        PersonUsed::KeyboardOrMouse => (
            "keyboard or mouse",
            " What they pressed or moved just then was not delivered.",
        ),
        PersonUsed::Screen => ("screen", ""),
    };
    let stopped = if shortcut { "the shortcut" } else { "typing" };
    let sent = sent.map(|sent| format!("{sent} ")).unwrap_or_default();
    format!(
        "{sent}The person used the {what}, so {stopped} stopped.{lost} Call read_state before \
         you go on."
    )
}

#[cfg(windows)]
fn apply_windows_input_result(
    reply: &mut Value,
    shortcut: bool,
    progress: Option<cerebellum_computer::platform::WindowsInputProgress>,
    bracket: Option<&BracketReport>,
) -> bool {
    use cerebellum_computer::platform::windows::fronting::SHORTCUT_LEAVES_APP;

    let failure = bracket.and_then(|report| match report.stop.as_ref()? {
        BracketStop::PostFailed(failure) => Some(failure),
        _ => None,
    });
    if let Some(cerebellum_computer::platform::process_event::SequencePostFailure {
        refusal: ProcessEventRefusal::WindowServerUnreadable { reason },
        held_state,
        posts_returned,
    }) = failure
    {
        let outcome = match reason.as_str() {
            "secure_field_focused" | "focus_unreadable" => "secure_field_refused",
            "focus_not_known" => super::windows_input_field::FOCUS_NOT_KNOWN,
            SHORTCUT_LEAVES_APP => SHORTCUT_LEAVES_APP,
            "person_active" => "state_changed_by_person",
            "observer_lost" => "observer_unavailable",
            "held_input_unconfirmed" => "held_state_unknown",
            _ if *held_state == HeldStateDisposition::Unknown => "held_state_unknown",
            _ => "dispatch_failed",
        };
        if reply["outcome"] != "restore_failed" {
            reply["outcome"] = json!(outcome);
        }
        reply["reason"] = json!(reason);
        // The module refuses for these reasons too, before it asks the driver,
        // and the agent has to read the same way out. Once something was sent,
        // or a window was left in front, the remedy that says so stays.
        let same_refusal = match reason.as_str() {
            "secure_field_focused" => Some(FocusRefusal::Secure.reply()),
            "focus_unreadable" => Some(FocusRefusal::Unreadable.reply()),
            SHORTCUT_LEAVES_APP => Some(system_chord_refusal()),
            _ => None,
        };
        let nothing_sent =
            *posts_returned == 0 && bracket.is_some_and(|bracket| bracket.posts_returned == 0);
        if let Some(refusal) =
            same_refusal.filter(|_| nothing_sent && reply["outcome"] != "restore_failed")
        {
            reply["remedy"] = refusal["remedy"].clone();
            if let Some(reply) = reply.as_object_mut() {
                // Before the first front, this failure otherwise reads as a
                // window list that couldn't be read.
                reply.remove("unreadable");
            }
        }
        reply["detail"] = json!({
            "reason": reason,
            "held_state": match held_state {
                HeldStateDisposition::NoneHeld => "none_held",
                HeldStateDisposition::Released { .. } => "released",
                HeldStateDisposition::Unknown => "unknown",
            },
        });
    }
    let used = if progress.is_some_and(|progress| progress.person_input_swallowed) {
        Some(PersonUsed::KeyboardOrMouse)
    } else {
        (reply["reason"] == "person_active").then_some(PersonUsed::Screen)
    };
    let person_stop = used.map(|used| person_stop_remedy(reply["remedy"].as_str(), used, shortcut));
    let Some(progress) = progress else {
        if let Some(remedy) = person_stop {
            reply["remedy"] = json!(remedy);
        }
        return false;
    };
    let sent_to_the_end =
        reply["outcome"] == "completed" || reply["outcome"] == "delivery_unconfirmed";
    if progress.batched && sent_to_the_end {
        // The caret moved as far as it should, but the text may be wrong.
        reply["outcome"] = json!("delivery_unconfirmed");
        reply["effect_status"] = json!("effect_indeterminate");
    } else if reply["outcome"] == "delivery_unconfirmed"
        && progress.confirmed != 0
        && progress.unverified == 0
        && progress.uncertain.is_none()
    {
        reply["outcome"] = json!("completed");
        reply["effect_status"] = json!("effect_observed");
    }
    let mut summary = if !shortcut && reply["outcome"] == "delivery_unconfirmed" {
        text_unconfirmed(progress.confirmed, progress.confirmed + progress.unverified)
    } else {
        format!(
            "Confirmed pieces: {}; unverified pieces: {}.",
            progress.confirmed, progress.unverified
        )
    };
    if progress.batched {
        summary = format!("{BATCHED_TEXT_REMEDY} {summary}");
    }
    if let Some(piece) = progress.uncertain {
        summary.push_str(&format!(
            " Piece {piece} may have been partly delivered; do not replay it."
        ));
    }
    if progress.person_input_swallowed && reply["outcome"] != "restore_failed" {
        reply["outcome"] = json!("state_changed_by_person");
    }
    reply["remedy"] = json!(match (person_stop, reply["remedy"].as_str()) {
        (Some(stop), _) => format!("{stop} {summary}"),
        (None, Some(remedy)) => format!("{summary} {remedy}"),
        (None, None) => summary,
    });
    // Only the bracket's in-front caret check is consumption evidence. A
    // later read from the background cannot upgrade a Windows input result.
    true
}

#[cfg(all(windows, test))]
mod windows_result_tests {
    use super::*;
    use cerebellum_computer::platform::{
        vocabulary::validate_capability_result, WindowsInputProgress,
    };

    #[test]
    fn windows_chord_refusal_is_selected_by_the_driver_not_the_host() {
        use cerebellum_computer::platform::{
            synthetic::{SyntheticKey, SyntheticKeyModifiers},
            windows::WindowsPlatformDriver,
            UnsupportedPlatformDriver,
        };

        let modifiers = SyntheticKeyModifiers {
            command: true,
            ..SyntheticKeyModifiers::NONE
        };
        let refusal = windows_chord_refusal::<WindowsPlatformDriver>(SyntheticKey::C, modifiers)
            .expect("the native driver has no Windows mapping for Command");
        assert_eq!(refusal["reason"], "key_unsupported");
        assert!(
            windows_chord_refusal::<UnsupportedPlatformDriver>(SyntheticKey::C, modifiers)
                .is_none()
        );
    }

    #[test]
    fn windows_control_character_refusal_names_the_text_and_the_way_out() {
        use cerebellum_computer::platform::{
            windows::WindowsPlatformDriver, UnsupportedPlatformDriver,
        };

        assert_eq!(
            windows_text_refusal::<WindowsPlatformDriver>("a\tb\r\nc\rd"),
            None
        );
        assert_eq!(
            windows_text_refusal::<UnsupportedPlatformDriver>("\u{16}"),
            None
        );
        let refusal = windows_text_refusal::<WindowsPlatformDriver>("name\u{16}").unwrap();
        assert_eq!(refusal["field"], "text");
        assert_eq!(refusal["reason"], "character_not_typable");
        let envelope = super::super::synthetic_wire_envelope(refused_before_posting(refusal));
        assert_eq!(envelope["effect_status"], "not_dispatched");
        validate_capability_result("computer.type", &envelope).unwrap();
    }

    #[test]
    fn windows_input_reports_only_confirmed_caret_consumption_as_completed() {
        for (progress, outcome, capability) in [
            (
                WindowsInputProgress {
                    confirmed: 2,
                    ..Default::default()
                },
                "completed",
                "computer.type",
            ),
            (
                WindowsInputProgress {
                    unverified: 1,
                    ..Default::default()
                },
                "delivery_unconfirmed",
                "computer.keys",
            ),
            (
                WindowsInputProgress {
                    confirmed: 3,
                    unverified: 2,
                    ..Default::default()
                },
                "delivery_unconfirmed",
                "computer.type",
            ),
            (
                WindowsInputProgress {
                    person_input_swallowed: true,
                    uncertain: Some(2),
                    confirmed: 1,
                    ..Default::default()
                },
                "state_changed_by_person",
                "computer.type",
            ),
        ] {
            let mut reply = super::super::synthetic_success_reply(
                "global_none",
                true,
                "effect_indeterminate",
                None,
            );
            assert!(apply_windows_input_result(
                &mut reply,
                false,
                Some(progress),
                None
            ));
            assert_eq!(reply["outcome"], outcome);
            assert_eq!(
                reply["effect_status"],
                if outcome == "completed" {
                    "effect_observed"
                } else {
                    "effect_indeterminate"
                }
            );
            validate_capability_result(capability, &super::super::synthetic_wire_envelope(reply))
                .unwrap();
        }
    }

    #[test]
    fn windows_unknown_focus_says_that_nothing_was_sent() {
        for (restore, outcome) in [
            (RestoreStatus::Restored, "focus_not_known"),
            (
                RestoreStatus::Failed {
                    left_in_front: Some(200),
                },
                "restore_failed",
            ),
        ] {
            let failure = cerebellum_computer::platform::process_event::SequencePostFailure {
                posts_returned: 0,
                refusal: ProcessEventRefusal::WindowServerUnreadable {
                    reason: "focus_not_known".into(),
                },
                held_state: HeldStateDisposition::NoneHeld,
            };
            let bracket = BracketReport {
                previous_frontmost: Some(100),
                chunks: 1,
                units_posted: 0,
                posts_returned: 0,
                generation_verifications: 0,
                longest_fronted_interval_ms: 40,
                slowest_unit_ms: 0,
                slowest_restore_ms: 20,
                restore,
                stop: Some(BracketStop::PostFailed(failure.clone())),
                waiting_out_slow_post: false,
                waiting_out_slow_restore: false,
                restore_calibrated: false,
                restore_started_by_cutoff: false,
            };
            let refusal = DispatchError::SyntheticSequenceFailed {
                posts_returned: 0,
                refusal: failure.refusal,
                held_state: failure.held_state,
            };
            assert_eq!(post_call_made(&refusal, Some(&bracket)), Some(false));
            let mut reply =
                refused_before_posting(dispatch_refusal_reply(&refusal, Some(&bracket)));
            if outcome == "restore_failed" {
                reply["outcome"] = json!(outcome);
            }
            apply_windows_input_result(
                &mut reply,
                false,
                Some(WindowsInputProgress::default()),
                Some(&bracket),
            );
            assert_eq!(reply["outcome"], outcome);
            assert_eq!(reply["reason"], "focus_not_known");
            assert_eq!(reply["effect_status"], "not_dispatched");
            super::super::windows_input_field::name_in_reply(&mut reply, "the text field", false);
            for capability in ["computer.type", "computer.keys"] {
                validate_capability_result(
                    capability,
                    &super::super::synthetic_wire_envelope(reply.clone()),
                )
                .unwrap();
            }
        }
    }

    /// A refusal of the driver: before the front of an app that is behind, in
    /// front, or after `posts` events of the text went out.
    fn driver_refusal(reason: &str, chunks: u32, posts: u64) -> Value {
        let failure = cerebellum_computer::platform::process_event::SequencePostFailure {
            posts_returned: posts,
            refusal: ProcessEventRefusal::WindowServerUnreadable {
                reason: reason.into(),
            },
            held_state: HeldStateDisposition::NoneHeld,
        };
        let bracket = BracketReport {
            previous_frontmost: Some(100),
            chunks,
            units_posted: 0,
            posts_returned: posts,
            generation_verifications: 0,
            longest_fronted_interval_ms: 40,
            slowest_unit_ms: 0,
            slowest_restore_ms: 20,
            restore: RestoreStatus::NotNeeded,
            stop: Some(BracketStop::PostFailed(failure.clone())),
            waiting_out_slow_post: false,
            waiting_out_slow_restore: false,
            restore_calibrated: false,
            restore_started_by_cutoff: false,
        };
        let refusal = DispatchError::SyntheticSequenceFailed {
            posts_returned: posts,
            refusal: failure.refusal,
            held_state: failure.held_state,
        };
        let mut reply = dispatch_refusal_reply(&refusal, Some(&bracket));
        if post_call_made(&refusal, Some(&bracket)) == Some(false) {
            reply = refused_before_posting(reply);
        }
        apply_windows_input_result(
            &mut reply,
            false,
            Some(WindowsInputProgress::default()),
            Some(&bracket),
        );
        super::super::synthetic_wire_envelope(reply)
    }

    #[test]
    fn windows_driver_refusals_carry_the_remedy_of_the_module() {
        for (reason, module) in [
            ("secure_field_focused", FocusRefusal::Secure.reply()),
            ("focus_unreadable", FocusRefusal::Unreadable.reply()),
            ("modifier_chord_needs_foreground", system_chord_refusal()),
        ] {
            for chunks in [0, 1] {
                let reply = driver_refusal(reason, chunks, 0);
                assert_eq!(reply["outcome"], module["outcome"], "{reply}");
                assert_eq!(reply["reason"], reason, "{reply}");
                assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
                assert!(reply.get("unreadable").is_none(), "{reply}");
                let remedy = reply["remedy"].as_str().unwrap();
                assert!(
                    remedy.ends_with(module["remedy"].as_str().unwrap()),
                    "{remedy}"
                );
                validate_capability_result("computer.keys", &reply).unwrap();
            }
            let sent = driver_refusal(reason, 1, 2);
            assert!(
                sent["remedy"]
                    .as_str()
                    .unwrap()
                    .contains(INPUT_MAY_HAVE_REACHED),
                "{sent}"
            );
        }
    }

    #[test]
    fn windows_batched_packets_tell_the_reader_to_check_the_text() {
        let progress = WindowsInputProgress {
            batched: true,
            confirmed: 1,
            unverified: 2,
            ..Default::default()
        };
        for observed in ["effect_observed", "effect_indeterminate"] {
            let mut reply =
                super::super::synthetic_success_reply("global_none", true, observed, None);
            assert!(apply_windows_input_result(
                &mut reply,
                false,
                Some(progress),
                None
            ));
            assert_eq!(reply["outcome"], "delivery_unconfirmed");
            assert_eq!(reply["effect_status"], "effect_indeterminate");
            assert!(reply["remedy"]
                .as_str()
                .unwrap()
                .contains(BATCHED_TEXT_REMEDY));
            validate_capability_result("computer.type", &reply).unwrap();
        }
    }

    #[test]
    fn windows_touch_that_stops_typing_is_named_behind_what_was_sent() {
        let stopped = |posts_returned, uncertain| {
            let failure = cerebellum_computer::platform::process_event::SequencePostFailure {
                posts_returned,
                refusal: ProcessEventRefusal::WindowServerUnreadable {
                    reason: "person_active".into(),
                },
                held_state: HeldStateDisposition::NoneHeld,
            };
            let bracket = BracketReport {
                previous_frontmost: Some(100),
                chunks: 1,
                units_posted: 0,
                posts_returned,
                generation_verifications: 0,
                longest_fronted_interval_ms: 40,
                slowest_unit_ms: 0,
                slowest_restore_ms: 20,
                restore: RestoreStatus::Restored,
                stop: Some(BracketStop::PostFailed(failure.clone())),
                waiting_out_slow_post: false,
                waiting_out_slow_restore: false,
                restore_calibrated: false,
                restore_started_by_cutoff: false,
            };
            let refusal = DispatchError::SyntheticSequenceFailed {
                posts_returned,
                refusal: failure.refusal,
                held_state: failure.held_state,
            };
            let mut reply = dispatch_refusal_reply(&refusal, Some(&bracket));
            let progress = WindowsInputProgress {
                uncertain,
                ..Default::default()
            };
            apply_windows_input_result(&mut reply, false, Some(progress), Some(&bracket));
            assert_eq!(reply["outcome"], "state_changed_by_person");
            assert_eq!(reply["reason"], "person_active");
            reply["remedy"].as_str().unwrap().to_owned()
        };
        assert!(stopped(0, None).starts_with(
            "The person used the screen, so typing stopped. Call read_state before you go on."
        ));
        assert!(stopped(2, Some(1)).starts_with(&format!(
            "{INPUT_MAY_HAVE_REACHED} The person used the screen, so typing stopped. Call \
             read_state before you go on."
        )));
    }
}

/// Mark a keystroke refusal as one that made no post call at all.
///
/// A refusal otherwise reads `effect_indeterminate`, which tells a caller
/// the keys may have landed, so it will not retry. When no post call was
/// made nothing can have reached the application, and saying
/// `not_dispatched` is what lets a caller retry instead of stopping. This
/// is deliberately a different word from `no_effect_observed`, which claims
/// the effect was looked for and not seen -- that does not make a retry
/// safe, since the keys may still arrive.
///
/// Call this only where it is certain no post call was made: before the
/// dispatch, or where [`post_call_made`] answers `Some(false)`.
///
/// The remedy is left as the refusal wrote it: the effect status is the
/// signal, and the computer tool's description tells the model what
/// `not_dispatched` means.
pub fn refused_before_posting(mut reply: Value) -> Value {
    reply["effect_status"] = json!("not_dispatched");
    reply["posts_returned"] = json!(0);
    reply
}

/// Whether a keystroke dispatch that ended in `refusal` made any post call,
/// or `None` when that is not known.
///
/// `posts_returned` alone is NOT the answer, although it looks like it: it
/// counts post calls that returned, so a sequence whose very first post
/// call failed reports 0 even though a call was made -- and a failed post
/// call is uncertain, the event may have gone out. Only refusals that stop
/// before the call (a routing check such as the process having gone, or a
/// cancel seen before posting) leave 0 meaning "no call was made". Releases
/// posted to undo held keys are post calls too.
///
/// The count comes from the fronting bracket's report when there was one,
/// and otherwise from the sequence report the refusal carries. Any other
/// refusal carries no count, so whether it posted is unknown and it must
/// stay `effect_indeterminate`.
pub fn post_call_made(refusal: &DispatchError, bracket: Option<&BracketReport>) -> Option<bool> {
    let failed_call =
        |refusal: &ProcessEventRefusal| matches!(refusal, ProcessEventRefusal::PostCallFailed(_));
    let released = |held: &HeldStateDisposition| matches!(held, HeldStateDisposition::Released { posts_returned } if *posts_returned > 0);
    let from_refusal = match refusal {
        DispatchError::Cancelled {
            posts_returned,
            held_state,
        } => Some(*posts_returned > 0 || released(held_state)),
        DispatchError::SyntheticSequenceFailed {
            posts_returned,
            refusal,
            held_state,
        } => Some(*posts_returned > 0 || failed_call(refusal) || released(held_state)),
        // The driver returned from delivery, but its evidence did not establish containment.
        DispatchError::DispatchOutcomeUnknown { .. } => Some(true),
        // These refusals happen before any input can be posted.
        DispatchError::DispatchStopped | DispatchError::AdministratorWindow => Some(false),
        _ => None,
    };
    match bracket {
        Some(bracket) => {
            let failed = matches!(
                &bracket.stop,
                Some(BracketStop::PostFailed(failure))
                    if failed_call(&failure.refusal) || released(&failure.held_state)
            );
            Some(bracket.posts_returned > 0 || failed || from_refusal == Some(true))
        }
        None => from_refusal,
    }
}

/// The target's focused element as it was before anything was posted, kept
/// so typed text can be looked for in what changed.
pub struct TargetFocus {
    pub handle: ElementHandle,
    pub before: Option<String>,
    /// The element answered that it has no value, as some empty fields do.
    /// `false` when it has one, or when it couldn't be read.
    pub had_no_value: bool,
}

/// Why keystrokes were refused before anything was posted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusRefusal {
    /// The focused element is a secure text field.
    Secure,
    /// The target's focus could not be read, so a secure field could not be
    /// ruled out.
    Unreadable,
    /// A Tab in the text left the focus in the same field of one line. Either
    /// the application hasn't handled the Tab yet, so the rest could still land
    /// in a secure field, or it ignores this Tab and the rest would be added to
    /// the wrong field.
    TabStayed,
}

impl FocusRefusal {
    /// The reason code used in the reply.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::Secure => "secure_field_focused",
            Self::Unreadable => "focus_unreadable",
            Self::TabStayed => "focus_not_moved",
        }
    }

    pub(crate) fn reply(self) -> Value {
        match self {
            Self::Secure => json!({
                "outcome": "secure_field_refused",
                "reason": self.reason(),
                "remedy": "the application's focused element is a secure text field; nothing was \
                           posted. Ask the person to type it themselves",
            }),
            Self::Unreadable => json!({
                "outcome": "secure_field_refused",
                "reason": self.reason(),
                "remedy": "the application's focused element could not be read, so a secure \
                           field could not be ruled out; nothing was posted. Read the state and \
                           use write_text on a settable element instead",
            }),
            Self::TabStayed => json!({
                "outcome": "secure_field_refused",
                "reason": self.reason(),
                "remedy": format!("The typing stopped there. {TAB_STAYED_REMEDY}"),
            }),
        }
    }
}

#[cfg(any(test, desktop_fixtures))]
pub(crate) mod fixtures {
    use super::*;

    pub fn typed_part(typed: usize, total: usize) -> TypedPart {
        TypedPart { typed, total }
    }

    pub trait FocusRefusalFixture {
        fn reply(self) -> Value;
        fn reply_after(self, part: TypedPart) -> Value;
    }

    impl FocusRefusalFixture for FocusRefusal {
        fn reply(self) -> Value {
            self.reply()
        }
        fn reply_after(self, part: TypedPart) -> Value {
            self.reply_after(part)
        }
    }
}

const TAB_STAYED_REMEDY: &str = "Call read_state to see what each field holds. Then fill the next \
     field by its element, or press Tab with keys, before you type the rest.";

/// Where a text stopped, in characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypedPart {
    pub(crate) typed: usize,
    pub(crate) total: usize,
}

impl FocusRefusal {
    /// [`Self::reply`] for an action of which `part` had been posted before the
    /// focus refused the rest.
    pub(crate) fn reply_after(self, part: TypedPart) -> Value {
        let mut reply = self.reply();
        let TypedPart { typed, total } = part;
        if typed > 0 {
            reply["remedy"] = json!(match self {
                Self::Secure => format!(
                    "the focus moved to a secure text field after {typed} of {total} characters, \
                     and the rest was not typed. Ask the person to type it themselves"
                ),
                Self::Unreadable => format!(
                    "the application's focused element could not be read after {typed} of {total} \
                     characters, so a secure field could not be ruled out, and the rest was not \
                     typed. Read the state before going on"
                ),
                Self::TabStayed => format!(
                    "The typing stopped after {typed} of {total} characters. {TAB_STAYED_REMEDY}"
                ),
            });
        }
        reply
    }
}

/// Whether a keystroke action must pass the secure-field focus check before
/// it is posted. Only a single navigation key with no modifier can skip it
/// (Shift is allowed with Tab alone, for Shift+Tab): Escape, the four arrows,
/// Tab, Home, End, Page Up and Page Down produce no characters and cannot
/// paste, so they cannot put a secret into a field. Return, Delete and
/// Backspace edit what is there, any character key types, and Command,
/// Control or Option chords can paste (Command+V), so all of those keep the
/// check, as does typed text.
pub(crate) fn needs_secure_field_check(
    action: &cerebellum_computer::platform::SyntheticAction,
) -> bool {
    use cerebellum_computer::platform::{SyntheticAction, SyntheticKey};
    let SyntheticAction::KeyCombination { key, modifiers } = action else {
        return true;
    };
    let navigation = matches!(
        key,
        SyntheticKey::Escape
            | SyntheticKey::LeftArrow
            | SyntheticKey::RightArrow
            | SyntheticKey::UpArrow
            | SyntheticKey::DownArrow
            | SyntheticKey::Tab
            | SyntheticKey::Home
            | SyntheticKey::End
            | SyntheticKey::PageUp
            | SyntheticKey::PageDown
    );
    let other_modifier =
        modifiers.command || modifiers.control || modifiers.option || modifiers.windows;
    let shift_allowed = !modifiers.shift || *key == SyntheticKey::Tab;
    !(navigation && !other_modifier && shift_allowed)
}

/// Read the target application's own focused element and refuse a secure
/// one. `Ok(None)` requires a complete fallback read with no focused element:
/// an unreadable or cut tree cannot establish the absence of a secure field.
///
/// Some applications report no focused element at the application level
/// while one of their elements carries its own focused flag: a backgrounded
/// Electron app does (Discord's message box, measured on the desk). For
/// those the application is read once and the element marked focused is
/// used, because otherwise both the secure-field check and the readback that
/// confirms typing would silently have nothing to look at.
pub(crate) fn read_target_focus(
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
) -> Result<Option<TargetFocus>, FocusRefusal> {
    let Some(handle) = ordinary_focus(source, grant, ReadBounds::default())? else {
        return Ok(None);
    };
    let before = source.text_value(&handle);
    Ok(Some(TargetFocus {
        handle,
        had_no_value: matches!(before, Ok(None)),
        before: before.ok().flatten(),
    }))
}

/// [`read_target_focus`] for a target that a temporary front holds in front:
/// it only answers whether input may go to the focus now, and it is done
/// within `left`. On macOS each accessibility message waits for an answer no
/// longer than that. An application that hasn't answered by then has a focus
/// that can't be read.
pub(crate) fn check_focus_within(
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    left: std::time::Duration,
) -> Result<(), FocusRefusal> {
    #[cfg(target_os = "macos")]
    let _messages =
        cerebellum_macos::ax_budget::bound_messages_until(std::time::Instant::now() + left);
    let bounds = ReadBounds {
        timeout: left,
        ..ReadBounds::default()
    };
    ordinary_focus(source, grant, bounds).map(|_| ())
}

/// The target's focused element, when it is not a secure field. `bounds` hold
/// the read of the whole application, which only some applications need.
pub(super) fn ordinary_focus(
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    bounds: ReadBounds,
) -> Result<Option<ElementHandle>, FocusRefusal> {
    let handle = match source
        .focused_element(grant)
        .map_err(|_| FocusRefusal::Unreadable)?
    {
        Some(handle) => handle,
        None => match flagged_focus(source, grant, bounds)? {
            Some(handle) => handle,
            None => return Ok(None),
        },
    };
    let facts = source
        .element_facts(&handle)
        .map_err(|_| FocusRefusal::Unreadable)?;
    if facts.is_secure() {
        return Err(FocusRefusal::Secure);
    }
    Ok(Some(handle))
}

/// The one element below the windows that carries its own focused flag, when
/// the application reports none. A secure field among several flagged
/// elements refuses, since which one receives the keystrokes cannot be
/// told, and so does a secure field that gave no answer about its focus.
/// Several without a secure one leave nothing to confirm against.
fn flagged_focus(
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    bounds: ReadBounds,
) -> Result<Option<ElementHandle>, FocusRefusal> {
    fn collect(nodes: &[RawElement], out: &mut Vec<ElementHandle>) {
        for node in nodes {
            let container = matches!(
                node.role.as_deref(),
                Some("AXWindow" | "AXApplication" | "AXMenuBar")
            );
            if node.focused && !container {
                out.push(node.handle.clone());
            }
            collect(&node.children, out);
        }
    }
    let read = source
        .read_app_state(grant, bounds)
        .map_err(|_| FocusRefusal::Unreadable)?;
    let mut flagged = Vec::new();
    collect(&read.roots, &mut flagged);
    for handle in &flagged {
        let facts = source
            .element_facts(handle)
            .map_err(|_| FocusRefusal::Unreadable)?;
        if facts.is_secure() {
            return Err(FocusRefusal::Secure);
        }
    }
    // An element that hides behind an unanswered question can be a password
    // field that has the focus. A marked element makes that unlikely, but not
    // for a password field that is known to be there and gave no answer itself.
    // Beside a marked element, a tree that wasn't read to the end is accepted on
    // purpose. The read has limits that large applications reach, and refusing
    // here would stop typing in them. A password field in the part that wasn't
    // read can therefore be missed.
    let unknown = flagged.is_empty() && (!read.is_complete() || read.limits_hit.focus);
    if unknown || read.limits_hit.password_focus {
        return Err(FocusRefusal::Unreadable);
    }
    Ok(match flagged.len() {
        1 => flagged.pop(),
        _ => None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyDelivery {
    PerProcess,
    BringForward,
    Refuse,
}

/// Background delivery loses shortcut modifiers even when key posts return.
/// Shift alone still describes typing and needs no foreground takeover.
pub(crate) fn key_delivery(
    action: &cerebellum_computer::platform::SyntheticAction,
    frontmost: bool,
    takeover_held: bool,
) -> KeyDelivery {
    let shortcut = matches!(action,
        cerebellum_computer::platform::SyntheticAction::KeyCombination { modifiers, .. }
        if modifiers.command || modifiers.control || modifiers.option);
    if frontmost || !shortcut {
        KeyDelivery::PerProcess
    } else if takeover_held {
        KeyDelivery::BringForward
    } else {
        KeyDelivery::Refuse
    }
}

pub(crate) fn modifier_chord_refusal() -> Value {
    json!({
        "outcome": "modifier_chord_needs_foreground",
        "reason": "modifier_chord_needs_foreground",
        "remedy": "An app in the background doesn't reliably get shortcuts, so nothing was sent. Use the app's own button or menu item with press_element, or ask the person to press the shortcut.",
    })
}

/// The refusal for a chord the operating system acts on outside the
/// application, such as Spotlight or the application switcher, from a caller
/// without the takeover grant. The app grant covers only what is done inside
/// the application, so it is refused whether or not the application is in
/// front, and the remedy names the grant that would admit it.
pub(crate) fn system_chord_refusal() -> Value {
    json!({
        "outcome": "modifier_chord_needs_foreground",
        "reason": "modifier_chord_needs_foreground",
        "remedy": "this chord is a system shortcut that acts outside the application, which the \
                   app grant does not cover, so nothing was posted. It needs the takeover \
                   permission, control of your mouse and keyboard: ask for takeover and retry, \
                   or use the equivalent accessibility action",
    })
}

/// The reply for a keystroke whose route refused it, and whether the app
/// grant's admission details are added to it.
pub(crate) fn chord_refusal_reply(
    refusal: super::fronting::ChordRefusal,
    system_wide: bool,
) -> (Value, bool) {
    use super::fronting::ChordRefusal;
    match refusal {
        ChordRefusal::TakeoverNotForFlows => (
            cerebellum_permissions::computer_grants::ConsentRefusal::Unavailable {
                reason: "takeover_not_for_flows",
                remedy: "fronting keys requires an attended session",
            }
            .reply(None),
            false,
        ),
        ChordRefusal::ModifierChordNeedsForeground if system_wide => (system_chord_refusal(), true),
        ChordRefusal::ModifierChordNeedsForeground => (modifier_chord_refusal(), true),
        ChordRefusal::KeystrokesNeedForeground => (needs_foreground_reply(), true),
    }
}

/// The refusal for a background target in a build whose fronting bracket is
/// not admitted. The remedy names only what this build can do.
pub fn needs_foreground_reply() -> Value {
    json!({
        "outcome": "keystrokes_need_foreground",
        "remedy": "the application is not frontmost, and keystrokes posted to an application in \
                   the background are dropped by some applications, so nothing was posted. Read \
                   its state and use write_text on a settable element, or ask the person to \
                   bring the application to the front and retry",
    })
}

/// What a bracket that ran to the end says about fronting: whether the
/// target was brought forward and the previous application put back inside
/// the bound, and when not, which condition failed.
pub(crate) fn bracket_fronting(
    bracket: &BracketReport,
    bound_ms: u64,
) -> (bool, Option<&'static str>) {
    if bracket.held(bound_ms) {
        return (true, None);
    }
    let reason = if bracket.longest_fronted_interval_ms > bound_ms {
        "fronting_bound_exceeded"
    } else {
        "fronting_unavailable"
    };
    (false, Some(reason))
}

/// How a remedy that names the keys a refused shortcut already sent begins
/// and where that sentence ends; see [`chord_keys_sent`].
const KEYS_SENT_START: &str = "Already sent: ";
const KEYS_SENT_END: &str = " before retrying.";

/// The sentence a refused shortcut's remedy starts with when its key press
/// was already posted, naming what was sent by key name, so the refusal never
/// reads as though nothing was. `None` when nothing was posted.
///
/// A shortcut is posted as one press of its key with the modifiers held on
/// it, then that key's release; `chord` is the shortcut's canonical key
/// names, never typed or screen-derived text.
pub(crate) fn chord_keys_sent(
    chord: &str,
    refusal: &DispatchError,
    bracket: Option<&BracketReport>,
) -> Option<String> {
    let (posts, held) = match refusal {
        DispatchError::Cancelled {
            posts_returned,
            held_state,
        }
        | DispatchError::SyntheticSequenceFailed {
            posts_returned,
            held_state,
            ..
        } => (*posts_returned, Some(*held_state)),
        _ => (0, None),
    };
    let posts = posts.max(bracket.map_or(0, |bracket| bracket.posts_returned));
    if posts == 0 {
        return None;
    }
    let release = if posts >= 2
        || matches!(held, Some(HeldStateDisposition::Released { posts_returned }) if posts_returned > 0)
    {
        " and released"
    } else if matches!(held, Some(HeldStateDisposition::Unknown)) {
        ", and its release was not confirmed when it stopped"
    } else {
        ""
    };
    Some(format!(
        "{KEYS_SENT_START}the {chord} shortcut was pressed{release}. Read the application's \
         state{KEYS_SENT_END}"
    ))
}

/// Put `sent`, from [`chord_keys_sent`], in front of the reply's remedy.
pub(crate) fn prepend_keys_sent(reply: &mut Value, sent: &str) {
    let remedy = match reply["remedy"].as_str() {
        Some(prior) => format!("{sent} {prior}"),
        None => sent.to_owned(),
    };
    reply["remedy"] = json!(remedy);
}

/// The keys-sent sentence a remedy starts with, if it starts with one, so a
/// later rewrite of the remedy (a failed restore's) can keep it.
pub(crate) fn keys_sent_in(remedy: &str) -> Option<&str> {
    if !remedy.starts_with(KEYS_SENT_START) {
        return None;
    }
    remedy
        .find(KEYS_SENT_END)
        .map(|end| &remedy[..end + KEYS_SENT_END.len()])
}

/// A dispatch refusal on the wire, with a remedy for the fronting ones.
/// `bracket` is the fronting bracket's report when one ran: a bound refusal
/// caused only by recent slow posts, or only by recent slow restores of the
/// person's application, gets a remedy that says to retry later.
///
/// A bracket stopped before its first front because the window list could
/// not be read answers `targets_unreadable`, as the same unreadable list does
/// when the target is resolved: nothing was fronted or posted, and the cause
/// is the list, not the dispatch.
pub fn dispatch_refusal_reply(refusal: &DispatchError, bracket: Option<&BracketReport>) -> Value {
    if unreadable_list_before_any_front(refusal, bracket) {
        let reason = cerebellum_computer::platform::UnreadableReason::WindowListUnavailable;
        return json!({
            "outcome": "targets_unreadable",
            "unreadable": reason,
            "remedy": crate::computer_capability::apps::unreadable_remedy(&reason),
            "posts_returned": 0,
        });
    }
    let mut reply = super::synthetic_dispatch_refusal(refusal);
    let remedy = match refusal {
        DispatchError::FrontingBoundExceeded
            if bracket.is_some_and(BracketReport::only_measured) =>
        {
            Some(
                "the application was brought forward only to measure restoring the person's app, \
                 which is back in front. No keys or clicks were sent; retry the shortcut now \
                 that the restore time is known",
            )
        }
        DispatchError::FrontingBoundExceeded
            if bracket.is_some_and(|bracket| bracket.chunks == 0) =>
        {
            Some(
                "the measured restore and send costs are unknown or cannot fit the fronting \
                 allowance. No keys or clicks were sent and nothing was brought forward; \
                 retrying is safe. Use write_text on a settable element when possible",
            )
        }
        DispatchError::FrontingFailed
            if bracket.is_some_and(|bracket| bracket.restore_calibrated) =>
        {
            Some(
                "the application came to the front once, to measure restoring the person's app, \
                 but not in time the second time. No keys or clicks were sent; retry, or use \
                 write_text on a settable element",
            )
        }
        DispatchError::FrontingFailed => Some(
            "the application did not come to the front in time, so nothing more was posted; \
             use write_text on a settable element, or retry",
        ),
        DispatchError::FrontingBoundExceeded
            if bracket.is_some_and(|bracket| bracket.waiting_out_slow_post) =>
        {
            Some(
                "recent keystroke sends took too long to fit while the application is in front, \
                 so this one was not started and nothing was posted. That wait clears within a \
                 minute of the last slow send: retry shortly, or use write_text on a settable \
                 element",
            )
        }
        DispatchError::FrontingBoundExceeded
            if bracket.is_some_and(|bracket| bracket.waiting_out_slow_restore) =>
        {
            Some(
                "the application the person was using has lately been slow to come back to the \
                 front after this module fronted another one, so this one was not started and \
                 nothing was posted: retry shortly, or use write_text on a settable element",
            )
        }
        DispatchError::FrontingBoundExceeded => Some(
            "the application would have stayed in front longer than allowed, so posting stopped. \
             Read the field before retrying, and use write_text on a settable element or send \
             shorter text",
        ),
        DispatchError::FrontingRestoreFailed => {
            Some("the previous application could not be brought back, so nothing more was posted")
        }
        DispatchError::SyntheticSequenceFailed {
            refusal: ProcessEventRefusal::NotVisibleToWindowServer,
            ..
        } => Some(
            "the window server does not list this application's window, so posting stopped. Read \
             the state, then retry",
        ),
        _ => None,
    };
    if let Some(remedy) = remedy {
        reply["remedy"] = json!(remedy);
    }
    // Typing may have begun, so say so first. posts_returned counts input
    // events, which are not characters, so no amount is named.
    if post_call_made(refusal, bracket) == Some(true) {
        let remedy = match reply["remedy"].as_str() {
            Some(prior) => {
                // The prior remedy is a clause; it now follows a sentence.
                let mut letters = prior.chars();
                let prior: String = letters
                    .next()
                    .map(|first| first.to_uppercase().chain(letters).collect())
                    .unwrap_or_default();
                format!("{INPUT_MAY_HAVE_REACHED} {prior}")
            }
            None => INPUT_MAY_HAVE_REACHED.to_owned(),
        };
        reply["remedy"] = json!(remedy);
    }
    reply
}

/// The reply for a key that was not sent because a menu is open, or because of
/// what it types in one of the person's keyboard layouts. `None` for every
/// other refusal. The macOS driver names these causes in the reason of
/// `WindowServerUnreadable`, as the drivers of the other platforms do.
pub(crate) fn key_refusal(
    refusal: &DispatchError,
    bracket: Option<&BracketReport>,
    chord: Option<&str>,
) -> Option<Value> {
    use cerebellum_computer::platform::blocked_chord::{BlockedChordPlatform, BLOCKED_CHORDS};
    use cerebellum_computer::platform::key_layout::{
        APPLE_MENU_COMMAND, LAYOUT_MAY_SWITCH, LAYOUT_UNREADABLE,
    };
    use cerebellum_computer::platform::open_menu::MENU_OPEN;
    let DispatchError::SyntheticSequenceFailed {
        posts_returned,
        refusal: ProcessEventRefusal::WindowServerUnreadable { reason },
        held_state,
    } = refusal
    else {
        return None;
    };
    if reason == MENU_OPEN {
        let remedy = "A menu is open in this application, so no further key was sent. Press the \
                      item with press_element, or send escape to close the menu";
        return Some(json!({
            "outcome": match held_state {
                HeldStateDisposition::Unknown => "held_state_unknown",
                _ => "dispatch_failed",
            },
            "reason": reason,
            "posts_returned": posts_returned,
            "remedy": if post_call_made(refusal, bracket) == Some(true) {
                format!("{INPUT_MAY_HAVE_REACHED} {remedy}")
            } else {
                remedy.to_owned()
            },
        }));
    }
    let remedy = if reason == LAYOUT_UNREADABLE {
        "the keyboard layout could not be read, so it is not known which shortcut this would be, \
         and nothing was sent. Press the equivalent menu item with press_element"
    } else if reason == LAYOUT_MAY_SWITCH {
        "the computer switches keyboard layouts by itself, so this shortcut could be read as \
         another one, and nothing was sent. Press the menu command instead, with press_element"
    } else if reason == APPLE_MENU_COMMAND {
        "on this computer the shortcut belongs to a command of the Apple menu, such as Lock Screen \
         or Log Out, which no grant admits, so nothing was sent. Press the application's own menu \
         command with press_element, or ask the person to do it"
    } else if BLOCKED_CHORDS
        .iter()
        .any(|blocked| blocked.platform == BlockedChordPlatform::MacOs && blocked.reason == reason)
    {
        "in one of this computer's keyboard layouts, the key for this shortcut is also the key of \
         one that ends the session, which no grant admits, so nothing was sent. Press the \
         equivalent menu item with press_element"
    } else {
        return None;
    };
    let mut reply = super::chord_blocked_refusal(chord?, reason);
    reply["remedy"] = json!(remedy);
    Some(reply)
}

/// The fronting bracket stopped before its first front, with nothing posted,
/// because the window list could not be read.
fn unreadable_list_before_any_front(
    refusal: &DispatchError,
    bracket: Option<&BracketReport>,
) -> bool {
    matches!(
        refusal,
        DispatchError::SyntheticSequenceFailed {
            posts_returned: 0,
            refusal: ProcessEventRefusal::WindowServerUnreadable { .. },
            held_state: HeldStateDisposition::NoneHeld,
        }
    ) && bracket.is_some_and(|bracket| bracket.chunks == 0 && bracket.posts_returned == 0)
}

/// Replace the reply with `restore_failed` when a bracket could not put the
/// previous application back, naming what it left in front. The person's
/// next keystrokes go to that application, so this outranks every other
/// outcome, delivered or not.
pub(crate) fn disclose_failed_restore(
    reply: &mut Value,
    bracket: &BracketReport,
    target: &ProcessGrant,
) {
    let RestoreStatus::Failed { left_in_front } = bracket.restore else {
        return;
    };
    let left = match left_in_front {
        Some(pid) if pid == target.pid => {
            reply["bundle_identity"] = json!(target.bundle_identity);
            format!("{} (pid {pid})", target.bundle_identity)
        }
        Some(pid) => format!("the application with pid {pid}"),
        None => "an application that could not be identified".to_string(),
    };
    let previous = bracket.previous_frontmost.map_or_else(
        || "the previous application".to_string(),
        |pid| format!("pid {pid}"),
    );
    reply["outcome"] = json!("restore_failed");
    reply["posts_returned"] = json!(bracket.posts_returned);
    reply["target_fronted"] = json!(false);
    reply["containment_forfeited_because"] = json!("fronting_unavailable");
    reply["remedy"] = json!(format!(
        "{left} was left in front and {previous} could not be brought back; tell the person \
         before anything else, since their keystrokes now go to {left}"
    ));
}

/// Whether this call's typed text shows in the focused element: its value
/// changed from the one read before posting, and the text is inside the part
/// that changed. A field that already held the text, and did not change,
/// proves nothing. A field that had no value may have held something without
/// saying so, so there the text has to be all that it holds now.
pub fn typed_text_arrived(source: &dyn AppStateSource, focus: &TargetFocus, text: &str) -> bool {
    let Ok(Some(after)) = source.text_value(&focus.handle) else {
        return false;
    };
    match focus.before.as_deref() {
        Some(before) => inserted_text_arrived(before, &after, text),
        None => focus.had_no_value && !text.is_empty() && after == text,
    }
}

fn inserted_text_arrived(before: &str, after: &str, text: &str) -> bool {
    changed_part(before, after).is_some_and(|inserted| inserted.contains(text))
}

fn inserted_text_reversed(before: &str, after: &str, text: &str) -> bool {
    let reversed: String = text.chars().rev().collect();
    reversed != text && changed_part(before, after) == Some(reversed.as_str())
}

/// A diagnostic only: an exact reversed insertion is not successful delivery.
/// Missing or placeholder-only accessibility values cannot establish this diagnosis.
pub(crate) fn typed_text_reversed(
    source: &dyn AppStateSource,
    focus: &TargetFocus,
    text: &str,
) -> bool {
    let Some(before) = focus.before.as_deref() else {
        return false;
    };
    source
        .text_value(&focus.handle)
        .ok()
        .flatten()
        .is_some_and(|after| inserted_text_reversed(before, &after, text))
}

/// Poll [`typed_text_arrived`] until it holds, `deadline` passes or `stopped`
/// answers true, checking at least once unless already stopped. The posts
/// returning says nothing about when the application renders them, so a
/// single read taken at once reports text that is about to appear as
/// unconfirmed. Once the call has been answered (`stopped`), nobody reads the
/// confirmation, and polling on would keep the application marked busy for
/// every later call.
pub fn await_typed_text(
    source: &dyn AppStateSource,
    focus: &TargetFocus,
    text: &str,
    deadline: std::time::Duration,
    stopped: &dyn Fn() -> bool,
) -> bool {
    const POLL: std::time::Duration = std::time::Duration::from_millis(50);
    let until = std::time::Instant::now() + deadline;
    loop {
        if stopped() {
            return false;
        }
        if typed_text_arrived(source, focus, text) {
            return true;
        }
        let now = std::time::Instant::now();
        if now >= until {
            return false;
        }
        std::thread::sleep(POLL.min(until - now));
    }
}

/// The part of `after` that is not shared with `before` at either end, or
/// `None` when the two are equal.
pub(crate) fn changed_part<'a>(before: &str, after: &'a str) -> Option<&'a str> {
    if before == after {
        return None;
    }
    let prefix = before
        .char_indices()
        .zip(after.chars())
        .find(|((_, left), right)| left != right)
        .map_or_else(|| before.len().min(after.len()), |((index, _), _)| index);
    // Ensure the prefix ends on a boundary of `after` as well; it does,
    // because the shared prefix is the same characters in both.
    let before_rest = &before[prefix..];
    let after_rest = &after[prefix..];
    let suffix = before_rest
        .chars()
        .rev()
        .zip(after_rest.chars().rev())
        .take_while(|(left, right)| left == right)
        .map(|(_, right)| right.len_utf8())
        .sum::<usize>();
    Some(&after_rest[..after_rest.len() - suffix])
}

#[cfg(test)]
#[path = "typing_pacing_tests.rs"]
mod pacing_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unconfirmed_text_says_how_much_was_seen() {
        assert_eq!(
            text_unconfirmed(3, 5),
            "3 of 5 parts of the text were confirmed. The others were sent, but not seen in the app. Call read_state before you type again."
        );
        // What a reply already says stays, and nothing is said twice.
        let mut reply = json!({"remedy": "Mail was left in front."});
        for _ in 0..2 {
            say_text_unconfirmed(&mut reply);
            assert_eq!(
                reply["remedy"],
                "None of the text was confirmed. It was sent, but not seen in the app. Call read_state before you type again. Mail was left in front."
            );
        }
    }

    #[test]
    fn a_stop_by_the_person_says_what_happened_and_then_what_to_do() {
        assert_eq!(
            person_stop_remedy(None, PersonUsed::Screen, false),
            "The person used the screen, so typing stopped. Call read_state before you go on."
        );
        assert_eq!(
            person_stop_remedy(Some(INPUT_MAY_HAVE_REACHED), PersonUsed::Screen, true),
            format!(
                "{INPUT_MAY_HAVE_REACHED} The person used the screen, so the shortcut stopped. \
                 Call read_state before you go on."
            )
        );
        assert_eq!(
            person_stop_remedy(None, PersonUsed::KeyboardOrMouse, false),
            "The person used the keyboard or mouse, so typing stopped. What they pressed or \
             moved just then was not delivered. Call read_state before you go on."
        );
    }

    #[test]
    fn reversed_typed_text_is_diagnosed_but_never_confirmed() {
        for (before, after, text) in [
            ("", "eerht kcehc egdab", "badge check three"),
            ("prefix[]suffix", "prefix[🦀ba]suffix", "ab🦀"),
        ] {
            assert!(!inserted_text_arrived(before, after, text));
            assert!(inserted_text_reversed(before, after, text));
        }
        assert!(!inserted_text_reversed("", "abba", "abba"));
        assert!(!inserted_text_reversed(
            "Search CortexKit",
            "Search CortexKit",
            "badge"
        ));
        assert!(!inserted_text_reversed("", "unrelated", "badge"));
        assert!(inserted_text_arrived(
            "",
            "badge check three",
            "badge check three"
        ));
    }

    /// A bracket that posted every unit but held the target in front past the
    /// bound reports the keystrokes as delivered with the overrun named, never
    /// as fronted and never as a refusal. One inside the bound is fronted with
    /// no forfeiture.
    #[test]
    fn a_bracket_that_overran_the_bound_is_disclosed_on_a_delivered_reply() {
        let report = |longest_fronted_interval_ms| BracketReport {
            previous_frontmost: Some(100),
            chunks: 1,
            units_posted: 1,
            posts_returned: 2,
            generation_verifications: 4,
            longest_fronted_interval_ms,
            slowest_unit_ms: 4,
            slowest_restore_ms: 50,
            restore: RestoreStatus::Restored,
            stop: None,
            waiting_out_slow_post: false,
            waiting_out_slow_restore: false,
            restore_calibrated: false,
            restore_started_by_cutoff: false,
        };
        assert_eq!(
            bracket_fronting(&report(104), 100),
            (false, Some("fronting_bound_exceeded"))
        );
        assert_eq!(bracket_fronting(&report(90), 100), (true, None));
    }

    /// A bound refusal that only the reserve for recent slow posts caused
    /// tells the agent to retry shortly; any other bound refusal keeps the
    /// remedy about shorter text.
    #[test]
    fn a_refusal_waiting_out_slow_posts_says_to_retry_shortly() {
        let report = |waiting_out_slow_post| BracketReport {
            previous_frontmost: Some(100),
            chunks: 1,
            units_posted: 0,
            posts_returned: 0,
            generation_verifications: 0,
            longest_fronted_interval_ms: 40,
            slowest_unit_ms: 0,
            slowest_restore_ms: 20,
            restore: RestoreStatus::Restored,
            stop: Some(BracketStop::BoundExceeded),
            waiting_out_slow_post,
            waiting_out_slow_restore: false,
            restore_calibrated: false,
            restore_started_by_cutoff: false,
        };
        let remedy = |bracket: Option<&BracketReport>| {
            dispatch_refusal_reply(&DispatchError::FrontingBoundExceeded, bracket)["remedy"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let waiting = remedy(Some(&report(true)));
        assert!(waiting.contains("retry shortly"), "{waiting}");
        assert!(waiting.contains("nothing was posted"), "{waiting}");
        for other in [remedy(Some(&report(false))), remedy(None)] {
            assert!(other.contains("send shorter text"), "{other}");
        }
    }

    /// A bound refusal that only the measured slow restores of the person's
    /// application caused says so and tells the agent to retry shortly,
    /// rather than to send shorter text.
    #[test]
    fn a_refusal_waiting_out_slow_restores_says_the_persons_app_was_slow_to_come_back() {
        let report = |waiting_out_slow_restore| BracketReport {
            previous_frontmost: Some(100),
            chunks: 1,
            units_posted: 0,
            posts_returned: 0,
            generation_verifications: 0,
            longest_fronted_interval_ms: 210,
            slowest_unit_ms: 0,
            slowest_restore_ms: 180,
            restore: RestoreStatus::Restored,
            stop: Some(BracketStop::BoundExceeded),
            waiting_out_slow_post: false,
            waiting_out_slow_restore,
            restore_calibrated: false,
            restore_started_by_cutoff: false,
        };
        let remedy = |bracket: &BracketReport| {
            dispatch_refusal_reply(&DispatchError::FrontingBoundExceeded, Some(bracket))["remedy"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let waiting = remedy(&report(true));
        assert!(waiting.contains("slow to come back"), "{waiting}");
        assert!(waiting.contains("retry shortly"), "{waiting}");
        assert!(waiting.contains("nothing was posted"), "{waiting}");
        assert!(!waiting.contains("shorter text"), "{waiting}");
        assert!(remedy(&report(false)).contains("send shorter text"));
    }

    fn bracket_stopped_before_front(chunks: u32, posts_returned: u64) -> BracketReport {
        BracketReport {
            previous_frontmost: Some(100),
            chunks,
            units_posted: 0,
            posts_returned,
            generation_verifications: 0,
            longest_fronted_interval_ms: 0,
            slowest_unit_ms: 0,
            slowest_restore_ms: 0,
            restore: RestoreStatus::NotNeeded,
            stop: None,
            waiting_out_slow_post: false,
            waiting_out_slow_restore: false,
            restore_calibrated: false,
            restore_started_by_cutoff: false,
        }
    }

    #[test]
    fn a_calibrated_shortcut_refusal_says_no_keys_or_clicks_were_sent_and_to_retry() {
        let mut bracket = bracket_stopped_before_front(1, 0);
        bracket.stop = Some(BracketStop::BoundExceeded);
        bracket.restore = RestoreStatus::Restored;
        bracket.restore_calibrated = true;
        let refusal = DispatchError::FrontingBoundExceeded;
        assert_eq!(post_call_made(&refusal, Some(&bracket)), Some(false));
        let reply = refused_before_posting(dispatch_refusal_reply(&refusal, Some(&bracket)));
        assert_eq!(reply["outcome"], "fronting_bound_exceeded");
        assert_eq!(reply["effect_status"], "not_dispatched");
        assert_eq!(reply["posts_returned"], 0);
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(remedy.contains("back in front"), "{reply}");
        assert!(
            remedy.contains("No keys or clicks were sent; retry the shortcut"),
            "{reply}"
        );
    }

    /// A call that went on after measuring did more than measure, and its
    /// application did come to the front, so neither text may be used.
    #[test]
    fn a_shortcut_that_went_on_after_measuring_does_not_say_it_only_measured() {
        let mut bracket = bracket_stopped_before_front(2, 0);
        bracket.restore = RestoreStatus::Restored;
        bracket.restore_calibrated = true;
        for (stop, refusal, said) in [
            (
                BracketStop::BoundExceeded,
                DispatchError::FrontingBoundExceeded,
                "would have stayed in front longer than allowed",
            ),
            (
                BracketStop::FrontFailed,
                DispatchError::FrontingFailed,
                "came to the front once, to measure restoring the person's app, but not in time",
            ),
        ] {
            bracket.stop = Some(stop);
            let reply = dispatch_refusal_reply(&refusal, Some(&bracket));
            let remedy = reply["remedy"].as_str().unwrap();
            assert!(remedy.contains(said), "{remedy}");
            assert!(!remedy.contains("only to measure"), "{remedy}");
        }
    }

    /// A shortcut refused before anything was brought forward may still
    /// have followed the observer's liveness marker, so it says no keys or
    /// clicks were sent, not that nothing was.
    #[test]
    fn a_refusal_before_any_front_says_no_keys_or_clicks_were_sent() {
        let mut bracket = bracket_stopped_before_front(0, 0);
        bracket.stop = Some(BracketStop::BoundExceeded);
        let reply = dispatch_refusal_reply(&DispatchError::FrontingBoundExceeded, Some(&bracket));
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(
            remedy.contains("No keys or clicks were sent and nothing was brought forward"),
            "{reply}"
        );
        assert!(!remedy.contains("Nothing was sent"), "{reply}");
    }

    /// A shortcut refused after its key press was posted names the keys it
    /// sent, by key name, and whether their release was confirmed; one that
    /// posted nothing adds nothing.
    #[test]
    fn a_cut_off_shortcut_names_the_keys_already_sent() {
        let cancelled = |posts_returned, held_state| DispatchError::Cancelled {
            posts_returned,
            held_state,
        };
        let released = chord_keys_sent(
            "command+k",
            &cancelled(1, HeldStateDisposition::Released { posts_returned: 1 }),
            None,
        )
        .unwrap();
        assert!(
            released.starts_with("Already sent: the command+k shortcut was pressed and released."),
            "{released}"
        );
        let unknown = chord_keys_sent(
            "command+k",
            &DispatchError::SyntheticSequenceFailed {
                posts_returned: 1,
                refusal: ProcessEventRefusal::Cancelled,
                held_state: HeldStateDisposition::Unknown,
            },
            None,
        )
        .unwrap();
        assert!(
            unknown.contains("was pressed, and its release was not confirmed when it stopped"),
            "{unknown}"
        );
        assert_eq!(
            chord_keys_sent(
                "command+k",
                &cancelled(0, HeldStateDisposition::NoneHeld),
                None
            ),
            None
        );
        // A bracket's count stands in when the refusal carries none.
        let mut bracket = bracket_stopped_before_front(1, 1);
        bracket.stop = Some(BracketStop::BoundExceeded);
        assert!(chord_keys_sent(
            "command+k",
            &DispatchError::FrontingBoundExceeded,
            Some(&bracket)
        )
        .is_some());

        let mut reply = json!({"remedy": "the action was interrupted by the caller"});
        prepend_keys_sent(&mut reply, &released);
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(
            remedy.ends_with("the action was interrupted by the caller"),
            "{remedy}"
        );
        assert_eq!(keys_sent_in(remedy), Some(released.as_str()));
        assert_eq!(keys_sent_in("the action was interrupted"), None);
    }

    /// A window list that could not be read before the first front answers
    /// the same `targets_unreadable` reply, reason and remedy as an unreadable
    /// list does when the target is resolved, and the wire envelope keeps it
    /// marked as having posted nothing.
    #[test]
    fn an_unreadable_window_list_before_the_front_answers_targets_unreadable() {
        let refusal = |posts_returned| DispatchError::SyntheticSequenceFailed {
            posts_returned,
            refusal: ProcessEventRefusal::WindowServerUnreadable {
                reason: "the window list did not arrive within 1s".into(),
            },
            held_state: HeldStateDisposition::NoneHeld,
        };
        let before_front = bracket_stopped_before_front(0, 0);
        let reply = dispatch_refusal_reply(&refusal(0), Some(&before_front));
        assert_eq!(reply["outcome"], "targets_unreadable", "{reply}");
        assert_eq!(
            reply["unreadable"]["reason"], "window_list_unavailable",
            "{reply}"
        );
        assert_eq!(
            reply["remedy"],
            crate::computer_capability::apps::unreadable_remedy(
                &cerebellum_computer::platform::UnreadableReason::WindowListUnavailable
            ),
            "{reply}"
        );
        assert_eq!(
            post_call_made(&refusal(0), Some(&before_front)),
            Some(false)
        );
        let wire = super::super::synthetic_wire_envelope(refused_before_posting(reply));
        assert_eq!(wire["outcome"], "targets_unreadable", "{wire}");
        assert_eq!(
            wire["unreadable"]["reason"], "window_list_unavailable",
            "{wire}"
        );
        assert_eq!(wire["effect_status"], "not_dispatched", "{wire}");
        assert_eq!(wire["posts_returned"], 0, "{wire}");

        // After a chunk was fronted and posted, or without a bracket, the
        // same refusal is a failed dispatch.
        for (refusal, bracket) in [
            (refusal(0), Some(bracket_stopped_before_front(1, 2))),
            (refusal(2), Some(bracket_stopped_before_front(1, 2))),
            (refusal(0), None),
        ] {
            let reply = dispatch_refusal_reply(&refusal, bracket.as_ref());
            assert_eq!(reply["outcome"], "dispatch_failed", "{reply}");
        }
    }

    fn stopped_by(reason: &str, posts_returned: u64) -> DispatchError {
        DispatchError::SyntheticSequenceFailed {
            posts_returned,
            refusal: ProcessEventRefusal::WindowServerUnreadable {
                reason: reason.into(),
            },
            held_state: HeldStateDisposition::NoneHeld,
        }
    }

    /// The reply names the way on, says how far a text got, and is one that
    /// the frozen result schemas of both keyboard actions allow.
    #[test]
    fn a_key_stopped_by_an_open_menu_says_so_and_how_much_was_sent() {
        use cerebellum_computer::platform::vocabulary::validate_capability_result;
        for (posts, bracket) in [
            (0, None),
            (0, Some(bracket_stopped_before_front(0, 0))),
            (4, None),
            (4, Some(bracket_stopped_before_front(1, 4))),
        ] {
            let refusal = stopped_by("menu_open", posts);
            let mut reply = key_refusal(&refusal, bracket.as_ref(), None).unwrap();
            assert_eq!(reply["reason"], "menu_open", "{reply}");
            assert_eq!(reply["posts_returned"], posts, "{reply}");
            let remedy = reply["remedy"].as_str().unwrap().to_owned();
            for part in ["menu is open", "press_element", "escape"] {
                assert!(remedy.contains(part), "{remedy}");
            }
            let sent = posts > 0;
            assert_eq!(post_call_made(&refusal, bracket.as_ref()), Some(sent));
            assert_eq!(remedy.starts_with(INPUT_MAY_HAVE_REACHED), sent, "{remedy}");
            if !sent {
                reply = refused_before_posting(reply);
            }
            let wire = super::super::synthetic_wire_envelope(reply);
            for capability in ["computer.type", "computer.keys"] {
                validate_capability_result(capability, &wire).unwrap();
            }
        }
    }

    #[test]
    fn a_shortcut_refused_for_its_key_in_this_layout_says_which_rule_stopped_it() {
        use cerebellum_computer::platform::vocabulary::validate_capability_result;
        for (reason, said) in [
            ("logout", "also the key of one that ends the session"),
            ("keyboard_layout_unreadable", "layout could not be read"),
            (
                "apple_menu_command",
                "belongs to a command of the Apple menu",
            ),
            (
                "keyboard_layout_may_switch",
                "switches keyboard layouts by itself",
            ),
        ] {
            let refusal = stopped_by(reason, 0);
            let reply = key_refusal(&refusal, None, Some("command+shift+a")).unwrap();
            assert_eq!(reply["outcome"], "chord_blocked", "{reply}");
            assert_eq!(reply["reason"], reason, "{reply}");
            assert_eq!(reply["chord"], "command+shift+a", "{reply}");
            assert!(reply["remedy"].as_str().unwrap().contains(said), "{reply}");
            let wire = super::super::synthetic_wire_envelope(refused_before_posting(reply));
            validate_capability_result("computer.keys", &wire).unwrap();
        }
        let unrelated = stopped_by("the window list did not arrive within 1s", 0);
        assert_eq!(key_refusal(&unrelated, None, Some("command+a")), None);
    }

    /// A target the window server does not list gets a remedy that names that
    /// cause and says to read the state first.
    #[test]
    fn a_target_the_window_server_does_not_list_gets_a_remedy_to_read_and_retry() {
        let refusal = DispatchError::SyntheticSequenceFailed {
            posts_returned: 0,
            refusal: ProcessEventRefusal::NotVisibleToWindowServer,
            held_state: HeldStateDisposition::NoneHeld,
        };
        let reply = dispatch_refusal_reply(&refusal, Some(&bracket_stopped_before_front(0, 0)));
        assert_eq!(reply["outcome"], "dispatch_failed", "{reply}");
        let remedy = reply["remedy"].as_str().expect("a remedy");
        assert!(
            remedy.contains("does not list this application's window"),
            "{remedy}"
        );
        assert!(remedy.contains("Read the state, then retry"), "{remedy}");
    }

    #[test]
    fn key_delivery_decision_covers_foreground_takeover_and_plain_typing() {
        use cerebellum_computer::platform::{SyntheticAction, SyntheticKey, SyntheticKeyModifiers};
        for foreground in [true, false] {
            for takeover in [true, false] {
                assert_eq!(
                    key_delivery(&SyntheticAction::type_text("x"), foreground, takeover),
                    KeyDelivery::PerProcess
                );
                for modifiers in [
                    SyntheticKeyModifiers::default(),
                    SyntheticKeyModifiers {
                        shift: true,
                        ..Default::default()
                    },
                ] {
                    assert_eq!(
                        key_delivery(
                            &SyntheticAction::KeyCombination {
                                key: SyntheticKey::A,
                                modifiers
                            },
                            foreground,
                            takeover
                        ),
                        KeyDelivery::PerProcess
                    );
                }
                for modifiers in [
                    SyntheticKeyModifiers {
                        command: true,
                        ..Default::default()
                    },
                    SyntheticKeyModifiers {
                        control: true,
                        ..Default::default()
                    },
                    SyntheticKeyModifiers {
                        option: true,
                        ..Default::default()
                    },
                ] {
                    assert_eq!(
                        key_delivery(
                            &SyntheticAction::KeyCombination {
                                key: SyntheticKey::A,
                                modifiers
                            },
                            foreground,
                            takeover
                        ),
                        if foreground {
                            KeyDelivery::PerProcess
                        } else if takeover {
                            KeyDelivery::BringForward
                        } else {
                            KeyDelivery::Refuse
                        }
                    );
                }
            }
        }
    }

    #[test]
    fn the_changed_part_is_what_was_inserted() {
        assert_eq!(changed_part("abc", "abXYc"), Some("XY"));
        assert_eq!(
            changed_part("hello hello", "hello hellohello"),
            Some("hello")
        );
        assert_eq!(changed_part("", "hi"), Some("hi"));
        assert_eq!(changed_part("same", "same"), None);
        assert_eq!(changed_part("héllo", "héXllo"), Some("X"));
    }
}
