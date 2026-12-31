//! Text entered with one checked edit, from extension revision 46. The double
//! stands in for the extension and proves nothing about Chrome; the extension's
//! own tests and the ones in a real browser do that.

use super::*;

/// How the double answers `Extension.editText`.
#[derive(Default)]
pub(super) struct Script {
    /// The `value` of the answer, instead of entering the text.
    answer: Option<Value>,
}

/// The field an edit meets in the double.
pub(super) struct Field<'a> {
    pub(super) value: &'a mut String,
    pub(super) resolved: &'a mut u64,
    pub(super) focused: Option<u64>,
    pub(super) needs_keys: bool,
}

/// The answer to one edit, and whether the text went in.
pub(super) fn answer(script: &Script, field: Field<'_>, params: &Value) -> (Value, bool) {
    let mut names: Vec<_> = params.as_object().unwrap().keys().collect();
    names.sort();
    assert_eq!(names, ["backendNodeId", "replace", "text"]);
    if let Some(value) = &script.answer {
        let untouched = ["unsupported", "too_long", "not_writable", "stopped"]
            .iter()
            .any(|word| value == word);
        return (json!({"result":{"value":value}}), !untouched);
    }
    let word = if field.needs_keys {
        "unsupported"
    } else if field
        .focused
        .is_some_and(|focused| params["backendNodeId"] != focused)
    {
        "stopped"
    } else {
        *field.resolved = params["backendNodeId"].as_u64().unwrap();
        if params["replace"] == true {
            field.value.clear();
        }
        *field.value += params["text"].as_str().unwrap();
        "verified"
    };
    (json!({"result":{"value":word}}), word == "verified")
}

/// The plans that carry text, as `(edits, keys)`.
fn sent(fixture: &Fixture) -> (Vec<Value>, usize) {
    let state = fixture.state.lock().unwrap();
    let steps = state
        .commands
        .iter()
        .filter_map(|plan| plan["commands"].as_array())
        .flatten();
    let edits = steps
        .clone()
        .filter(|step| step["method"] == edit_text::METHOD)
        .map(|step| step["params"].clone())
        .collect();
    let keys = steps
        .filter(|step| step["method"] == "Input.dispatchKeyEvent")
        .count();
    (edits, keys)
}

async fn type_into(fixture: &Fixture, name: &str, text: &str, clear_first: bool) -> Value {
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let args = json!({"browser":"user","action":"type","tab":tab,"ref":reference(&snapshot, name),"text":text,"clear_first":clear_first});
    fixture.call(1, args, "allow_30m").await.0
}

fn field(tag: &str) -> Fixture {
    let fixture = Fixture::new();
    let mut dom = dom(false, false, false, false);
    let target = &mut dom["nodes"][3];
    target["localName"] = json!(tag);
    target["nodeName"] = json!(tag.to_ascii_uppercase());
    if tag == "div" {
        target["attributes"] = json!(["contenteditable", "true"]);
    } else if tag == "textarea" {
        target["attributes"] = json!([]);
    }
    fixture.state.lock().unwrap().dom_override = Some(dom);
    fixture
}

#[tokio::test]
async fn a_long_text_is_one_checked_edit_and_no_keys() {
    let text = format!("{}{}", "abcdefghij\n".repeat(20), "x".repeat(1528));
    assert_eq!((text.len(), text.matches('\n').count()), (1748, 20));
    for tag in ["textarea", "div"] {
        for replace in [false, true] {
            let fixture = field(tag);
            fixture.state.lock().unwrap().typed_value = "old ".into();
            let reply = type_into(&fixture, "Message", &text, replace).await;
            assert_eq!(reply["outcome"], "ok", "{tag}: {reply}");
            assert_eq!(reply["input_dispatched"], true, "{reply}");
            assert!(!reply.to_string().contains("abcdefghij"), "{reply}");
            assert_eq!(
                sent(&fixture),
                (
                    vec![json!({"backendNodeId":4,"text":text,"replace":replace})],
                    0
                )
            );
            let state = fixture.state.lock().unwrap();
            let expected = format!("{}{text}", if replace { "" } else { "old " });
            assert_eq!(state.typed_value, expected);
            assert_eq!(state.inputs, ["DOM.focus", edit_text::METHOD]);
            let plan = state.commands.iter().position(edit_text::needed).unwrap();
            let edit = &state.commands[plan];
            let steps = edit["commands"].as_array().unwrap();
            assert_eq!(steps.len(), 2);
            assert_eq!(steps[0]["method"], "Emulation.setFocusEmulationEnabled");
            for step in steps {
                assert_eq!(step["frame_id"], "main");
                assert_eq!(step["loader_id"], "l1");
                assert_eq!(step["session_id"], "root");
            }
            assert_eq!(edit["focus_hold"], "keep");
            assert!(edit["navigation_guard"].is_object());
            assert_eq!(edit["interaction_epoch"], 1);
            assert_eq!(edit["observer_continuity"], 0);
            assert_eq!(
                state.commands[plan + 1]["action"],
                "release_focus",
                "the page doesn't keep the focus while the result is read"
            );
        }
    }
}

#[tokio::test]
async fn every_kind_of_line_break_is_sent_as_the_field_holds_it() {
    let fixture = field("textarea");
    let reply = type_into(&fixture, "Message", "a\r\nb\rc\n\r\nd", false).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(sent(&fixture).0[0]["text"], "a\nb\nc\n\nd");
}

#[tokio::test]
async fn text_that_needs_keys_is_typed_with_keys_from_the_start() {
    for (kind, text, clear_first) in [
        (None, "a\tb", false),
        (None, "", true),
        (Some("text"), "a\nb", false),
        (Some("number"), "30", false),
        (Some("number"), "30", true),
        (Some("email"), "a@example.com", false),
        (Some("url"), "https://example.com", false),
        (Some("tel"), "123", true),
    ] {
        let fixture = match kind {
            Some(kind) => type_field_fixture(kind, ""),
            None => field("textarea"),
        };
        let reply = type_into(&fixture, "Message", text, clear_first).await;
        assert_eq!(reply["outcome"], "ok", "{kind:?} {text:?}: {reply}");
        let (edits, keys) = sent(&fixture);
        assert!(edits.is_empty(), "{kind:?} {text:?}");
        assert!(keys > 0, "{kind:?} {text:?}");
    }
}

#[tokio::test]
async fn an_older_extension_gets_keys_and_never_an_edit() {
    for clear_first in [false, true] {
        let fixture = field("textarea");
        fixture.state.lock().unwrap().extension_revision = Some(Some(45));
        let reply = type_into(&fixture, "Message", "ab", clear_first).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        let (edits, keys) = sent(&fixture);
        assert!(edits.is_empty());
        assert_eq!(keys, if clear_first { 6 } else { 2 });
        assert_eq!(fixture.state.lock().unwrap().typed_value, "ab");
    }
}

#[tokio::test]
async fn a_field_the_edit_leaves_alone_gets_keys_after_another_check() {
    for clear_first in [false, true] {
        let fixture = field("div");
        {
            let mut state = fixture.state.lock().unwrap();
            state.typed_value = "old".into();
            state.edit.answer = Some(json!("unsupported"));
        }
        let reply = type_into(&fixture, "Message", "ab", clear_first).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        let (edits, keys) = sent(&fixture);
        assert_eq!((edits.len(), keys), (1, if clear_first { 6 } else { 2 }));
        let state = fixture.state.lock().unwrap();
        assert_eq!(state.typed_value, if clear_first { "ab" } else { "oldab" });
        assert_eq!(
            state
                .inputs
                .iter()
                .filter(|input| *input == "DOM.focus")
                .count(),
            1
        );
        let edit = state.commands.iter().position(edit_text::needed).unwrap();
        let next = |methods: &[&str]| {
            state.commands[edit + 1..]
                .iter()
                .position(|plan| {
                    plan["commands"].as_array().is_some_and(|steps| {
                        steps
                            .iter()
                            .any(|step| methods.iter().any(|method| step["method"] == *method))
                    })
                })
                .unwrap()
        };
        assert!(
            next(&["DOM.getFlattenedDocument"])
                < next(&["Runtime.callFunctionOn", typing::PREPARE_TYPE_CLEAR_METHOD])
        );
        let last_keys = state
            .commands
            .iter()
            .rposition(|plan| {
                plan["commands"]
                    .as_array()
                    .is_some_and(|steps| steps.iter().any(type_replacement::is_char))
            })
            .unwrap();
        let mut holds: Vec<_> = state.commands[edit..=last_keys]
            .iter()
            .filter(|plan| plan["action"] == "cdp")
            .map(|plan| plan["focus_hold"].as_str())
            .collect();
        assert_eq!(holds.pop(), Some(Some("end")));
        assert!(
            holds.iter().all(|hold| *hold == Some("keep")),
            "the keys go out on the attachment of the edit: {holds:?}"
        );
    }
}

#[tokio::test]
async fn a_stopped_edit_says_that_the_text_was_not_sent() {
    let fixture = field("textarea");
    fixture.state.lock().unwrap().edit.answer = Some(json!("stopped"));
    let reply = type_into(&fixture, "Message", "private words", true).await;
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(
        remedy.contains("The requested text was not sent."),
        "{reply}"
    );
    assert!(!remedy.contains("Don't repeat"), "{reply}");
    assert!(!reply.to_string().contains("private words"), "{reply}");
    let (edits, keys) = sent(&fixture);
    assert_eq!((edits.len(), keys), (1, 0));
}

/// The reply is the same whether or not the page could be read afterwards: it says
/// that nothing was sent, so it carries no page and asks for no other try.
#[tokio::test]
async fn a_field_that_cannot_take_the_text_says_why_and_nothing_more() {
    for (word, reason, remedy) in [
        (
            "too_long",
            "type_field_limit",
            "The requested text was not sent. The result would exceed the field's length limit. Use shorter text.",
        ),
        (
            "not_writable",
            "type_field_not_writable",
            "The requested text was not sent. The field is disabled or read-only.",
        ),
    ] {
        for clear_first in [false, true] {
            for page_readable in [true, false] {
                let fixture = field("textarea");
                {
                    let mut state = fixture.state.lock().unwrap();
                    state.edit.answer = Some(json!(word));
                    state.typed_value = "old".into();
                    state.after_click = unconfirmed_read::AfterClick::change_after(
                        edit_text::METHOD,
                        move |state| state.observer_unavailable = !page_readable,
                    );
                }
                let reply = type_into(&fixture, "Message", "private words", clear_first).await;
                assert_eq!(
                    reply,
                    json!({"browser":"user","outcome":"refused","reason":reason,"input_dispatched":false,"remedy":remedy}),
                    "page readable: {page_readable}"
                );
                assert!(crate::browser::validate_user_browser_result("type", &reply).is_ok());
                let text = refusal_texts::told(&reply);
                assert!(text.contains(remedy), "{text}");
                for wrong in ["focus", "caret", "keys", "Keyboard", "snapshot", "fresh read", "repeat", "retry"] {
                    assert!(!text.contains(wrong), "{wrong}: {text}");
                }
                assert_eq!((sent(&fixture).0.len(), sent(&fixture).1), (1, 0));
                let state = fixture.state.lock().unwrap();
                assert_eq!(state.typed_value, "old");
                let edit = state.commands.iter().position(edit_text::needed).unwrap();
                let after: Vec<_> = state.commands[edit + 1..]
                    .iter()
                    .map(|plan| plan["action"].as_str().unwrap())
                    .collect();
                assert_eq!(after, ["release_focus"], "nothing is read or sent after it");
            }
        }
    }
}

/// A sensitive control elsewhere in the form doesn't make an ordinary field
/// sensitive. The edit leaves that field alone, and the usual checks let keys in. A
/// sensitive field itself is refused before anything is sent.
#[tokio::test]
async fn a_field_beside_a_password_gets_keys_and_the_password_gets_nothing() {
    for (target, neighbour, types) in [
        (
            json!(["type", "text", "name", "username"]),
            json!(["type", "password"]),
            true,
        ),
        (
            json!(["type", "text"]),
            json!(["autocomplete", "cc-number"]),
            true,
        ),
        (json!(["type", "password"]), json!(["type", "text"]), false),
        (
            json!(["type", "text", "autocomplete", "cc-number"]),
            json!(["type", "password"]),
            false,
        ),
    ] {
        let fixture = Fixture::new();
        {
            let mut dom = dom(false, false, false, false);
            dom["nodes"][3]["parentId"] = json!(7);
            dom["nodes"][3]["attributes"] = target.clone();
            dom["nodes"].as_array_mut().unwrap().extend([
                json!({"nodeId":7,"parentId":2,"backendNodeId":7,"nodeType":1,"nodeName":"FORM","localName":"form","attributes":[]}),
                json!({"nodeId":8,"parentId":7,"backendNodeId":8,"nodeType":1,"nodeName":"INPUT","localName":"input","attributes":neighbour}),
            ]);
            let mut state = fixture.state.lock().unwrap();
            state.dom_override = Some(dom);
            state.edit.answer = Some(json!("unsupported"));
        }
        let reply = type_into(&fixture, "Message", "ab", false).await;
        let (edits, keys) = sent(&fixture);
        if types {
            assert_eq!(reply["outcome"], "ok", "{target}: {reply}");
            assert_eq!((edits.len(), keys), (1, 2), "{target}");
            assert_eq!(fixture.state.lock().unwrap().typed_value, "ab");
        } else {
            assert_eq!(reply["outcome"], "refused", "{target}: {reply}");
            assert_eq!((edits.len(), keys), (0, 0), "{target}");
            assert!(fixture.state.lock().unwrap().inputs.is_empty(), "{target}");
        }
    }
}

#[tokio::test]
async fn an_edit_without_a_clear_answer_is_never_repeated() {
    for answer in [
        json!("unconfirmed"),
        json!("ok"),
        json!(true),
        json!({"status":"verified"}),
        Value::Null,
    ] {
        let fixture = field("textarea");
        fixture.state.lock().unwrap().edit.answer = Some(answer.clone());
        let reply = type_into(&fixture, "Message", "private words", true).await;
        assert_eq!(reply["outcome"], "outcome_unknown", "{answer}: {reply}");
        assert_eq!(reply["input_dispatched"], true, "{answer}: {reply}");
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(remedy.contains("don't repeat"), "{answer}: {reply}");
        assert!(!remedy.contains("not sent"), "{answer}: {reply}");
        assert!(!reply.to_string().contains("private words"), "{reply}");
        let (edits, keys) = sent(&fixture);
        assert_eq!((edits.len(), keys), (1, 0), "{answer}");
    }
}

#[tokio::test]
async fn a_reply_that_loses_the_edit_is_never_repeated() {
    for results in [
        json!([{"result":{}}]),
        json!([{"result":{}},{"error":{"code":-32000,"message":"Cannot find context with specified id"}}]),
        json!([{"result":{}},{"result":{}}]),
        json!("none"),
    ] {
        let fixture = field("textarea");
        fixture.state.lock().unwrap().edit.answer = Some(json!("unconfirmed"));
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        let args = json!({"browser":"user","action":"type","tab":tab,"ref":reference(&snapshot, "Message"),"text":"words"});
        fixture.state.lock().unwrap().edit_results = Some(results.clone());
        let (reply, _) = fixture.call(1, args, "allow_30m").await;
        assert_eq!(reply["outcome"], "outcome_unknown", "{results}: {reply}");
        assert_eq!(reply["input_dispatched"], true, "{results}: {reply}");
        let (edits, keys) = sent(&fixture);
        assert_eq!((edits.len(), keys), (1, 0), "{results}");
    }
}

#[tokio::test]
async fn a_plan_refused_before_the_edit_says_that_the_text_was_not_sent() {
    let fixture = field("textarea");
    fixture.state.lock().unwrap().refusals.insert(
        edit_text::METHOD,
        json!({"reason":"observer_unavailable","observer_problem":"no_receiver"}),
    );
    let reply = type_into(&fixture, "Message", "words", false).await;
    assert_eq!(reply["reason"], "observer_unavailable", "{reply}");
    assert!(
        reply["remedy"]
            .as_str()
            .unwrap()
            .contains("The requested text was not sent."),
        "{reply}"
    );
    let (edits, keys) = sent(&fixture);
    assert_eq!((edits.len(), keys), (1, 0));
}

#[tokio::test]
async fn a_plan_refused_after_the_edit_is_an_unknown_outcome() {
    for reason in ["frame_stale", "observer_unavailable", "reply_deadline"] {
        let fixture = field("textarea");
        {
            let mut state = fixture.state.lock().unwrap();
            state.after_click =
                unconfirmed_read::AfterClick::refuse_after(edit_text::METHOD, reason);
        }
        let reply = type_into(&fixture, "Message", "words", false).await;
        assert_eq!(reply["reason"], reason, "{reply}");
        assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
        assert_eq!(reply["input_dispatched"], true, "{reply}");
        assert!(!reply.to_string().contains("text was not sent"), "{reply}");
        let (edits, keys) = sent(&fixture);
        assert_eq!((edits.len(), keys), (1, 0));
    }
}

#[tokio::test]
async fn a_field_replaced_on_focus_gets_the_edit_in_the_new_node() {
    for turns_sensitive in [false, true] {
        let fixture = Fixture::new();
        type_replacement::replaced_on_focus(&fixture);
        if turns_sensitive {
            // After the checks of the replacement, before the last one.
            let mut state = fixture.state.lock().unwrap();
            let mut changed = state.type_capture_after_focus.as_ref().unwrap().0.clone();
            changed["nodes"][3]["attributes"] = json!(["type", "password"]);
            state.type_dom_after_focus_check = Some(changed);
            state.type_focus_checks_before_mutation = 1;
        }
        let reply = type_into(&fixture, "Search query", "rust language", false).await;
        let (edits, keys) = sent(&fixture);
        assert_eq!(keys, 0);
        if turns_sensitive {
            assert_eq!(reply["reason"], "classification_changed", "{reply}");
            assert!(edits.is_empty());
        } else {
            assert_eq!(reply["outcome"], "ok", "{reply}");
            assert_eq!(edits.len(), 1);
            assert_eq!(edits[0]["backendNodeId"], 40);
        }
    }
}

#[tokio::test]
async fn a_person_who_acts_after_the_focus_gets_no_text() {
    for reaction in [
        PageReaction::PersonKey,
        PageReaction::PersonClick,
        PageReaction::Reload,
        PageReaction::ChildNavigation,
    ] {
        let fixture = field("textarea");
        fixture.state.lock().unwrap().page_reaction = Some(reaction);
        let reply = type_into(&fixture, "Message", "words", false).await;
        assert_eq!(reply["outcome"], "outcome_unknown", "{reaction:?}: {reply}");
        assert_eq!(sent(&fixture), (vec![], 0), "{reaction:?}");
    }
}

#[tokio::test]
async fn focus_lost_after_the_edit_is_an_unknown_outcome() {
    let fixture = field("textarea");
    fixture.state.lock().unwrap().type_lose_focus_after_input = true;
    let reply = type_into(&fixture, "Message", "words", false).await;
    assert_eq!(reply["reason"], "type_focus_not_ready", "{reply}");
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert!(
        !reply["remedy"]
            .as_str()
            .unwrap()
            .contains("text was not sent"),
        "{reply}"
    );
    let (edits, keys) = sent(&fixture);
    assert_eq!((edits.len(), keys), (1, 0));
}

#[tokio::test]
async fn an_edit_needs_its_revision_whatever_else_the_plan_has() {
    let edit =
        json!({"method":edit_text::METHOD,"params":{"backendNodeId":4,"text":"a","replace":false}});
    let press = json!({"method":"Input.dispatchMouseEvent","params":{"clickTarget":{"approvedBackendNodeId":4}}});
    for plan in [
        json!({"commands":[edit]}),
        json!({"commands":[edit],"focus_hold":"keep"}),
        json!({"commands":[press, edit],"navigation_guard":{}}),
        json!({"commands":[edit],"navigation_guard":{},"focus_hold":"keep","leave_extension_frame":true}),
    ] {
        assert_eq!(revision::needed(&plan), (46, 46), "{plan}");
    }
    let fixture = field("textarea");
    let tab = fixture.claim(1).await;
    fixture.state.lock().unwrap().extension_revision = Some(Some(45));
    let outcome = fixture
        .planes
        .user_browser
        .invoke_on_connection_for_test(
            Route {
                channel: 1,
                epoch: 1,
            },
            json!({"version":2,"action":"cdp","tab":tab,"commands":[edit],"navigation_guard":{},"focus_hold":"keep"}),
            CancelHandle::pending(),
            Some(fixture.epoch),
        )
        .await;
    assert_eq!(
        outcome.attachment_revision_mismatch_for_test(),
        Some(Some(45))
    );
    assert!(sent(&fixture).0.is_empty(), "it was never dispatched");
}
