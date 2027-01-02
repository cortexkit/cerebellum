use super::refusal_text::*;
use serde_json::{json, Value};

fn told(reply: Value) -> String {
    let bytes = crate::tool_result::encode(reply).expect("the reply renders");
    let result: Value = serde_json::from_slice(&bytes).expect("the rendered reply is JSON");
    result["content"]
        .as_array()
        .expect("content")
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn refused(reason: &str, detail: Value) -> Value {
    json!({"browser":"user", "outcome":"refused", "reason":reason, "detail":detail, "input_dispatched":false})
}

#[test]
fn a_reason_without_a_remedy_reads_as_cause_then_next_step() {
    assert_eq!(
        told(
            json!({"browser":"user", "outcome":"refused", "reason":"tab_not_claimed_by_route", "input_dispatched":false})
        ),
        format!("Refused.\n{NOT_CLAIMED}\nReason: tab not claimed by route.")
    );
}

#[test]
fn a_remedy_of_its_own_wins_over_the_table() {
    let text =
        told(json!({"outcome":"refused", "reason":"tab_not_claimed", "remedy":"Do exactly this."}));
    assert!(text.contains("Do exactly this."), "{text}");
    assert!(!text.contains(NOT_CLAIMED), "{text}");
}

#[test]
fn a_stopped_call_says_what_stopped_it() {
    for (word, what, next) in CANCEL_CAUSES {
        let text = told(refused("cancelled", json!({"cancel_cause":word})));
        assert!(text.contains(&format!("{what} {next}")), "{word}: {text}");
    }
    let text = told(
        json!({"browser":"user", "outcome":"refused", "reason":"cancelled", "input_dispatched":false}),
    );
    assert!(text.contains("stopped before it finished"), "{text}");
}

#[test]
fn an_action_that_may_have_run_is_never_followed_by_an_invitation_to_repeat_it() {
    for (code, _) in TEXTS {
        for sent in [json!(true), Value::Null] {
            let text = told(
                json!({"browser":"user", "outcome":"outcome_unknown", "reason":code, "input_dispatched":sent}),
            );
            assert!(text.contains(UNKNOWN_EFFECT), "{code}: {text}");
            assert!(
                !text.to_lowercase().contains("call again"),
                "{code}: {text}"
            );
        }
    }
    // The cause is still worth saying, before a remedy and without one.
    let detail = json!({"cancel_cause":"tab_closed"});
    let mut reply = json!({"browser":"user", "outcome":"outcome_unknown", "reason":"cancelled", "detail":detail, "input_dispatched":true});
    let text = told(reply.clone());
    assert!(
        text.contains(&format!(
            "The tab was closed during the call. {UNKNOWN_EFFECT}"
        )),
        "{text}"
    );
    reply["remedy"] = json!("Don't repeat it.");
    let text = told(reply);
    assert!(
        text.contains("Don't repeat it.\nThe tab was closed during the call.\n"),
        "{text}"
    );
    assert!(!text.contains("open_tab"), "{text}");
}

#[test]
fn a_call_that_ran_out_of_time_says_whether_anything_was_sent() {
    let reply = |dispatched: bool| json!({"outcome":"action_deadline_exceeded", "detail":{"dispatched":dispatched, "step":"dispatch"}});
    assert!(told(reply(false)).contains(NOT_SENT_IN_TIME));
    assert!(told(reply(true)).contains(UNKNOWN_EFFECT));
}

#[test]
fn an_unknown_outcome_is_never_the_whole_reply() {
    let text = told(json!({"outcome":"outcome_unknown"}));
    assert!(text.contains("ended before its result arrived"), "{text}");
    assert!(text.contains("don't repeat it yet"), "{text}");
    let fallback: Value =
        serde_json::from_slice(crate::tool_result::OUTCOME_UNKNOWN_TOOL_RESULT).unwrap();
    let text = fallback["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("couldn't be passed on"), "{text}");
    assert!(text.contains("don't repeat it yet"), "{text}");
}

#[test]
fn an_ability_refusal_keeps_its_own_words() {
    assert_eq!(
        text(
            json!({"outcome":"ability_off", "reason":"cancelled"})
                .as_object()
                .unwrap()
        ),
        None
    );
}

/// The rules every text follows. They are read by an agent that knows only
/// its tools, so our own words for parts of this program mean nothing there.
#[test]
fn a_mail_ability_stopped_by_the_limit_says_who_can_lift_it() {
    assert_eq!(
        told(json!({"outcome": "ability_mail_limited"})),
        "The user limited you to the mail assigned to you, so this mail ability isn't available to you. Only the user can lift the limit, in Alfonso."
    );
    assert_eq!(
        told(json!({"outcome": "ability_mail_limit_unknown", "retryable": true})),
        "Browser and Computer Use couldn't check whether your mail access is limited, so it did nothing. Try again in a few minutes. If it still can't then, ask the user to update CortexKit."
    );
}

#[test]
fn a_no_from_the_person_says_that_nothing_happened() {
    assert_eq!(
        told(json!({"outcome": "declined"})),
        "The user declined, so nothing was done."
    );
    assert_eq!(
        told(json!({"outcome": "ability_setup_declined"})),
        "The system asked the user for permission to this app's data, and the user declined or didn't answer, so nothing was read or changed. Don't try again unless the user asks for it."
    );
}

#[test]
fn every_text_is_plain_and_ends_as_a_sentence() {
    let causes = CANCEL_CAUSES
        .iter()
        .flat_map(|(word, what, next)| [(*word, *what), (*word, *next)]);
    for (code, text) in TEXTS.iter().copied().chain(causes) {
        assert!(text.ends_with('.'), "{code}: {text}");
        assert!(!text.contains(['{', '}', ';', '—', '\n']), "{code}: {text}");
        // The person types this command as it stands, so its words may appear
        // there and nowhere else.
        let words = text
            .replace("`ck module restart cerebellum`", "")
            .to_lowercase();
        for ours in [
            "cdp",
            "epoch",
            "route",
            "observer",
            "debugger",
            "daemon",
            "module",
            "journal",
            "dispatch",
            "extension_",
            "detail.",
            "cerebellum",
            "retry",
            "read again",
        ] {
            assert!(!words.contains(ours), "{code} says {ours:?}: {text}");
        }
    }
}

/// The turn-stop contract fixes the remedy of a call stopped after its action
/// was sent. "Read the state before retrying" invites a repeat, and a page has
/// no `read_state`, so the text is worded here.
#[test]
fn a_call_stopped_after_its_action_was_sent_doesnt_invite_a_repeat() {
    let reply = json!({
        "outcome":"dispatch_outcome_unknown", "effect_status":"effect_indeterminate",
        "detail":{"dispatched":true,"held_state":"none_held","reason":"cancelled","step":"dispatch"},
        "remedy":crate::computer_capability::stop_reply::STOPPED_DISPATCH_REMEDY,
    });
    let result: Value =
        serde_json::from_slice(&crate::tool_result::encode(reply.clone()).unwrap()).unwrap();
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains(UNKNOWN_EFFECT), "{text}");
    assert!(!text.contains("retrying"), "{text}");
    assert_eq!(result["structuredContent"]["remedy"], reply["remedy"]);
}

#[test]
fn a_mail_that_has_to_be_restarted_keeps_the_sentence_of_its_reply() {
    use cerebellum_ability::package::mail_address_texts::{NO_MORE_ANSWERS, NO_MORE_EMAILS};
    for message in [NO_MORE_EMAILS, NO_MORE_ANSWERS] {
        let text = told(json!({"outcome": "mail_restart_needed", "message": message}));
        assert!(text.contains(message), "{text}");
    }
}

#[test]
fn the_own_sentence_of_a_reply_reaches_the_caller_once() {
    let message = "You may not write from orders@example.com.";
    for reply in [
        json!({"outcome": "sender_not_allowed", "from": "orders@example.com", "message": message}),
        json!({"outcome": "mail_restart_needed", "message": message}),
        json!({"result": {"status": "created"}, "effect_status": "effect_indeterminate", "message": message}),
        json!({"result": {"status": "sent", "copy_to_sender": true}, "message": message}),
    ] {
        let text = told(reply.clone());
        assert_eq!(text.matches(message).count(), 1, "{reply}: {text}");
    }
}
