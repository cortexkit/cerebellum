use super::*;
use serde_json::json;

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
fn a_chrome_failure_names_its_cause_and_never_chromes_own_text() {
    let detail = |cause: &str| json!({"method":"DOM.getContentQuads", "code":-32000, "message":"private text", "cdp_cause":cause});
    let text = told(refused("cdp_error", detail("element_gone")));
    assert_eq!(
        text,
        "Refused.\nThe page changed, and this element isn't on it any more. Take a new snapshot and use a ref from it. The old ref won't work again.\nReason: cdp error."
    );
    // An older extension copy sends no cause, and a newer one can send a word
    // this build doesn't know.
    for detail in [
        json!({"method":"DOM.focus", "code":-32000, "message":"private text"}),
        detail("some_new_word"),
    ] {
        let text = told(refused("cdp_error", detail));
        assert!(text.contains("names no cause we know"), "{text}");
        assert!(text.contains("don't keep repeating it"), "{text}");
        assert!(!text.contains("private text"), "{text}");
        assert!(!text.contains("some_new_word"), "{text}");
    }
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
fn every_text_is_plain_and_ends_as_a_sentence() {
    let causes = CDP_CAUSES
        .iter()
        .chain(CANCEL_CAUSES)
        .flat_map(|(word, what, next)| [(*word, *what), (*word, *next)]);
    for (code, text) in TEXTS.iter().copied().chain(causes) {
        assert!(text.ends_with('.'), "{code}: {text}");
        assert!(!text.contains(['{', '}', ';', '—', '\n']), "{code}: {text}");
        let words = text.to_lowercase();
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
