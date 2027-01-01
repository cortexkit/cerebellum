use cerebellum_ability::changes::{
    reply::{reply_schema, REFUSALS},
    Operation,
};
use cerebellum_ability_service::for_tests::organizer_reply::{
    deletes, refusal, refusal_after_unsaved_approval, saved, standing_approval_replies, uncertain,
    OPERATIONS, TEXTS,
};
use serde_json::{json, Value};

/// The reply as the model reads it, with its error code.
fn read(reply: &Value) -> (String, Value) {
    let encoded = cerebellum::for_tests::encode_tool_result(reply.clone()).unwrap();
    let encoded: Value = serde_json::from_slice(&encoded).unwrap();
    let parts = encoded["content"].as_array().unwrap();
    assert_eq!(parts.len(), 1, "{encoded}");
    let text = parts[0]["text"].as_str().unwrap().to_owned();
    (text, encoded["errorCode"].clone())
}

#[test]
fn every_refusal_says_that_nothing_was_changed_and_what_to_do() {
    for (code, said, unsaid) in TEXTS {
        let reply = refusal(code);
        assert_eq!(reply["outcome"], code);
        let text = reply["message"].as_str().unwrap();
        assert!(text.starts_with("Nothing was changed. "), "{code}: {text}");
        assert!(text.ends_with('.'), "{code}: {text}");
        for phrase in said {
            assert!(text.contains(phrase), "{code}: {text}");
        }
        for phrase in unsaid {
            assert!(!text.contains(phrase), "{code}: {text}");
        }
        assert_eq!(read(&reply), (text.to_owned(), json!(code)));
    }
}

#[test]
fn a_saved_change_names_the_item_and_does_not_promise_that_it_synced() {
    let edited = saved(Operation::EventsEdit, false);
    assert_eq!(
        edited["result"],
        json!({"status": "done", "id": "opaque", "revision": "next"})
    );
    let deleted = saved(Operation::EventsDelete, false);
    assert_eq!(deleted["result"], json!({"status": "done", "id": "opaque"}));
    let created = saved(Operation::EventsCreate, true);
    for reply in [&edited, &deleted, &created] {
        let (text, error) = read(reply);
        assert_eq!(reply["message"], text);
        assert!(text.contains("saved on this computer"), "{text}");
        assert!(text.contains("isn't confirmed"), "{text}");
        assert_eq!(text.contains("added an alert"), reply == &created);
        assert!(error.is_null());
        assert!(reply.get("effect_status").is_none());
    }
}

#[test]
fn an_uncertain_change_says_how_to_find_out_before_another_try() {
    for operation in OPERATIONS {
        let reply = uncertain(operation);
        assert_eq!(reply["result"], json!({"status": "uncertain"}));
        assert_eq!(reply["effect_status"], "effect_indeterminate");
        let (text, error) = read(&reply);
        assert_eq!(reply["message"], text);
        assert!(error.is_null());
        assert!(text.ends_with("before you try again."), "{text}");
        let check = if operation.is_create() {
            "Look for it in the list"
        } else if deletes(operation) {
            "Check whether it's still there"
        } else {
            "Read the item again"
        };
        assert!(text.contains(check), "{operation:?}: {text}");
    }
}

#[test]
fn every_reply_says_what_became_of_a_standing_approval() {
    let schema = reply_schema(Operation::EventsCreate);
    let replies = standing_approval_replies();
    for (without, with, says) in replies {
        let (text, code) = read(&with);
        // The same text, with the standing approval after it.
        let (before, code_before) = read(&without);
        let added = text.strip_prefix(&before).unwrap();
        assert!(added.contains("standing approval"), "{text}");
        assert!(added.contains(says), "{text}");
        assert_eq!(code, code_before);
        assert_eq!(schema.validate(&with, None), Ok(()), "{with}");
    }
    // An answer that included one can be followed by any refusal.
    for code in REFUSALS.into_iter().chain(["internal_error"]) {
        let refused = refusal_after_unsaved_approval(code);
        assert_eq!(refused["outcome"], code);
        let (text, error) = read(&refused);
        assert!(text.starts_with("Nothing was changed. "), "{code}: {text}");
        assert!(text.ends_with("It wasn't saved."), "{code}: {text}");
        assert_eq!(error, code);
        assert_eq!(refused["retryable"], refusal(code)["retryable"], "{code}");
    }
}
