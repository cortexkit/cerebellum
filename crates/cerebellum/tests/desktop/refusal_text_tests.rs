//! The words a model reads for desktop refusals, taken from the reply builders
//! and passed through the same text renderer that serves tool results. Each
//! test pins what was observed (a focus change, an unreadable focus check, a
//! partly sent key sequence, a visibility check that failed) and checks that
//! the outcome and reason codes programs read are unchanged.

use cerebellum::for_tests::encode_tool_result;
use cerebellum_computer::app_state::image::ImageUnavailable;
use cerebellum_computer::app_state::person::PersonChange;
use cerebellum_computer::dispatch::{BracketReport, BracketStop, DispatchError, RestoreStatus};
use cerebellum_computer::platform::{HeldStateDisposition, ProcessEventRefusal};
use cerebellum_desktop::computer_capability::image_withholding;
use cerebellum_desktop::for_tests::keystrokes::FocusRefusalFixture;
#[cfg(target_os = "linux")]
use cerebellum_desktop::for_tests::linux;
use cerebellum_desktop::for_tests::{element_actions, keystrokes, root::*};
use serde_json::{json, Value};

/// The reply as the model receives it: its text parts joined by newlines,
/// and the structured copy programs read.
fn rendered(reply: Value) -> (String, Value) {
    let bytes = encode_tool_result(reply).expect("the reply renders");
    let result: Value = serde_json::from_slice(&bytes).expect("the rendered reply is JSON");
    let text = result["content"]
        .as_array()
        .expect("the rendered reply has content")
        .iter()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (text, result["structuredContent"].clone())
}

/// Phrases that blame the person, which none of the replies below has
/// evidence for.
const UNPROVEN: &[&str] = &["person used", "State changed by person"];

fn assert_unblamed(text: &str) {
    for phrase in UNPROVEN {
        assert!(!text.contains(phrase), "{phrase:?} in {text:?}");
    }
}

#[test]
fn a_focus_change_names_the_app_and_does_not_blame_the_person() {
    let reply = keystrokes::refused_before_posting(element_actions::state_changed_by_person_reply(
        "Mail",
        PersonChange::FocusChanged,
    ));
    let (text, structured) = rendered(reply);
    assert!(
        text.starts_with("Focus changed in Mail. Read the app again.\n"),
        "{text}"
    );
    assert_unblamed(&text);
    assert!(text.contains("Nothing reached the app"), "{text}");
    assert_eq!(structured["outcome"], "state_changed_by_person");
    assert_eq!(structured["reason"], "focus_changed");

    // A name that is not available is left out, not replaced by a guess.
    let (text, _) = rendered(element_actions::state_changed_by_person_reply(
        " ",
        PersonChange::FocusChanged,
    ));
    assert!(
        text.starts_with("Focus changed. Read the app again.\n"),
        "{text}"
    );
}

#[test]
fn window_changes_and_input_name_what_was_seen_without_blame() {
    for (change, observed) in [
        (
            PersonChange::WindowChanged,
            "The window changed in Mail. Read the app again.",
        ),
        (
            PersonChange::InputSeen,
            "Key, click or scroll input arrived since your last read, and Mail is in front. Read \
             the app again.",
        ),
    ] {
        let (text, structured) = rendered(element_actions::state_changed_by_person_reply(
            "Mail", change,
        ));
        assert!(text.starts_with(observed), "{text}");
        assert_unblamed(&text);
        assert_eq!(structured["outcome"], "state_changed_by_person");
        assert_eq!(structured["reason"], change.as_str());
    }
}

#[test]
fn an_unreadable_focus_check_is_reported_as_unchecked_not_as_a_secure_field() {
    let (text, structured) = rendered(keystrokes::FocusRefusal::Unreadable.reply());
    assert!(
        text.starts_with("Could not check the focused field.\n"),
        "{text}"
    );
    assert!(!text.contains("Secure field refused"), "{text}");
    assert_eq!(structured["outcome"], "secure_field_refused");
    assert_eq!(structured["reason"], "focus_unreadable");

    // A secure field that was seen keeps its own words.
    let (text, structured) = rendered(keystrokes::FocusRefusal::Secure.reply());
    assert!(text.starts_with("Secure field refused.\n"), "{text}");
    assert!(!text.contains("Could not check"), "{text}");
    assert_eq!(structured["reason"], "secure_field_focused");

    let part = keystrokes::typed_part(3, 9);
    let (text, structured) = rendered(keystrokes::FocusRefusal::TabStayed.reply_after(part));
    assert!(
        text.starts_with(
            "The Tab in the text didn't move to another field.\nThe typing stopped after 3 of 9"
        ),
        "{text}"
    );
    assert_eq!(structured["reason"], "focus_not_moved");
}

#[cfg(target_os = "linux")]
#[test]
fn a_linux_element_action_with_an_unreadable_focus_check_says_it_could_not_check() {
    let (text, structured) = rendered(linux::semantic_element_refusal("focus_unreadable"));
    assert!(
        text.starts_with("Could not check the focused field.\n"),
        "{text}"
    );
    assert!(!text.contains("Secure field refused"), "{text}");
    assert_eq!(structured["outcome"], "secure_field_refused");
    assert_eq!(structured["reason"], "focus_unreadable");

    let (text, _) = rendered(linux::semantic_element_refusal("secure_field_focused"));
    assert!(text.starts_with("Secure field refused.\n"), "{text}");
}

/// A keystroke refusal from a sequence that stopped part-way, as served.
fn keystroke_refusal(posts_returned: u64, held_state: HeldStateDisposition) -> Value {
    synthetic_wire_envelope(keystrokes::dispatch_refusal_reply(
        &DispatchError::SyntheticSequenceFailed {
            posts_returned,
            refusal: ProcessEventRefusal::WindowServerUnreadable {
                reason: "focus_changed".into(),
            },
            held_state,
        },
        None,
    ))
}

#[test]
fn an_interrupted_key_sequence_says_input_may_have_reached_the_app() {
    let partial = [
        (
            "posted",
            keystroke_refusal(3, HeldStateDisposition::NoneHeld),
        ),
        (
            "held keys unknown",
            keystroke_refusal(1, HeldStateDisposition::Unknown),
        ),
        (
            "cancelled after posting",
            synthetic_wire_envelope(keystrokes::dispatch_refusal_reply(
                &DispatchError::Cancelled {
                    posts_returned: 2,
                    held_state: HeldStateDisposition::Released { posts_returned: 1 },
                },
                None,
            )),
        ),
    ];
    for (case, reply) in partial {
        let outcome = reply["outcome"].clone();
        let (text, structured) = rendered(reply);
        assert!(
            text.contains(
                "Some input may have reached the app. Check the field before typing again."
            ),
            "{case}: {text}"
        );
        assert!(!text.contains("characters"), "{case}: {text}");
        assert_eq!(structured["outcome"], outcome, "{case}");
        assert_eq!(
            structured["effect_status"], "effect_indeterminate",
            "{case}"
        );
    }
}

#[test]
fn a_bound_stop_after_posting_does_not_count_events_as_keystrokes() {
    let bracket = BracketReport {
        previous_frontmost: Some(100),
        chunks: 2,
        units_posted: 1,
        posts_returned: 4,
        generation_verifications: 0,
        longest_fronted_interval_ms: 210,
        slowest_unit_ms: 0,
        slowest_restore_ms: 0,
        restore: RestoreStatus::Restored,
        stop: Some(BracketStop::BoundExceeded),
        waiting_out_slow_post: false,
        waiting_out_slow_restore: false,
        restore_calibrated: false,
        restore_started_by_cutoff: false,
    };
    let reply = synthetic_wire_envelope(keystrokes::dispatch_refusal_reply(
        &DispatchError::FrontingBoundExceeded,
        Some(&bracket),
    ));
    let (text, structured) = rendered(reply);
    assert!(
        text.contains("Some input may have reached the app. Check the field before typing again."),
        "{text}"
    );
    assert!(!text.contains("keystrokes were already sent"), "{text}");
    assert_eq!(structured["outcome"], "fronting_bound_exceeded");
}

#[test]
fn a_key_sequence_refused_before_any_post_does_not_say_input_may_have_reached() {
    let reply =
        keystrokes::refused_before_posting(keystroke_refusal(0, HeldStateDisposition::NoneHeld));
    let (text, _) = rendered(reply);
    assert!(!text.contains("may have reached"), "{text}");
    assert!(text.contains("Nothing reached the app"), "{text}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_linux_key_sequence_that_stopped_part_way_says_input_may_have_reached_the_app() {
    let stopped = |posts_returned, held_state| {
        linux::keyboard_dispatch_refusal(
            &DispatchError::SyntheticSequenceFailed {
                posts_returned,
                refusal: ProcessEventRefusal::WindowServerUnreadable {
                    reason: "focus_unreadable".into(),
                },
                held_state,
            },
            None,
        )
        .expect("a Linux keyboard refusal")
    };
    for (case, reply) in [
        ("posted", stopped(2, HeldStateDisposition::NoneHeld)),
        (
            "held keys unknown",
            stopped(1, HeldStateDisposition::Unknown),
        ),
    ] {
        let reason = reply["reason"].clone();
        let (text, structured) = rendered(reply);
        assert!(
            text.contains(
                "Some input may have reached the app. Check the field before typing again."
            ),
            "{case}: {text}"
        );
        assert!(!text.contains("Secure field refused"), "{case}: {text}");
        assert_eq!(structured["reason"], reason, "{case}");
    }
    let (text, structured) = rendered(stopped(0, HeldStateDisposition::NoneHeld));
    assert!(!text.contains("may have reached"), "{text}");
    assert!(
        text.starts_with("Could not check the focused field.\n"),
        "{text}"
    );
    assert_eq!(structured["outcome"], "secure_field_refused");
}

/// Keys that already went out are still reported before the person is asked
/// to open the app again.
#[cfg(target_os = "linux")]
#[test]
fn typing_into_an_updated_app_asks_the_person_to_open_it_again() {
    const REMEDY: &str = "The app was updated while it was open, so it can't be used until it starts again. Ask the person to close and open it.";
    for (posts_returned, expected) in [
        (0, REMEDY.to_owned()),
        (
            2,
            format!("Some input may have reached the app. Check the field before typing again. {REMEDY}"),
        ),
    ] {
        let reply = linux::keyboard_dispatch_refusal(
            &DispatchError::SyntheticSequenceFailed {
                posts_returned,
                refusal: ProcessEventRefusal::WindowServerUnreadable {
                    reason: "image_replaced_since_launch".into(),
                },
                held_state: HeldStateDisposition::NoneHeld,
            },
            None,
        )
        .expect("a Linux keyboard refusal");
        assert_eq!(reply["remedy"], expected);
        let (text, _) = rendered(reply);
        assert!(text.contains(REMEDY), "{text}");
    }
}

/// A read whose picture was withheld at one stage of the visibility check.
fn withheld_picture(stage: image_withholding::ImageWithholding) -> Value {
    json!({
        "outcome": "completed",
        "state_text": "Mail\ne1 button Send",
        "image_unavailable": {
            "reason": ImageUnavailable::WindowCoveredMayBeStale.as_str(),
            "detail": withholding_detail(stage),
        },
    })
}

#[test]
fn a_withheld_picture_names_the_check_that_failed_and_when_not_a_cover() {
    use image_withholding::ImageWithholding;
    for (stage, line) in [
        (
            ImageWithholding::BeforeCapture,
            "No image: the check before capture could not confirm that the whole window was \
             visible, so no picture was taken.",
        ),
        (
            ImageWithholding::AfterCapture,
            "No image: the check after capture could not confirm that the whole window was \
             visible, so the picture was withheld.",
        ),
    ] {
        let (text, structured) = rendered(withheld_picture(stage));
        assert!(text.contains(line), "{text}");
        assert!(!text.to_lowercase().contains("covered"), "{text}");
        assert_eq!(
            structured["image_unavailable"]["reason"],
            "window_covered_may_be_stale"
        );
        assert_eq!(
            structured["image_unavailable"]["detail"],
            withholding_detail(stage)
        );
    }

    // A platform that reports no stage still names no cover.
    let (text, _) = rendered(json!({
        "outcome": "completed",
        "state_text": "Mail\ne1 button Send",
        "image_unavailable": {"reason": "window_covered_may_be_stale"},
    }));
    assert!(
        text.contains(
            "No image: the picture could not be confirmed to show the window as it is now, so it \
             was withheld."
        ),
        "{text}"
    );
    assert!(!text.to_lowercase().contains("covered"), "{text}");
}
