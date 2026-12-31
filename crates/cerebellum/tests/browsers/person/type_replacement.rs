use super::*;

/// Give `fixture` the last extension that types ordinary text with keys.
pub(super) fn with_keys(fixture: Fixture) -> Fixture {
    fixture.state.lock().unwrap().extension_revision = Some(Some(45));
    fixture
}

pub(super) fn is_char(command: &Value) -> bool {
    command["method"] == "Input.dispatchKeyEvent" && command["params"]["type"] == "char"
}

#[tokio::test]
async fn type_clear_first_does_not_insert_into_a_blank_editor_mirror() {
    let fixture = with_keys(type_field_fixture("text", ""));
    {
        let mut state = fixture.state.lock().unwrap();
        state.typed_value.clear();
        state.type_editor_document = Some("old offscreen text".into());
    }
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let (reply, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"type","tab":tab,
        "ref":reference(&snapshot,"Message"),"text":"new","clear_first":true}),
            "allow_30m",
        )
        .await;
    let state = fixture.state.lock().unwrap();
    assert_eq!(
        state.type_editor_document.as_deref(),
        Some("old offscreen text")
    );
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["reason"], "type_clear_not_ready", "{reply}");
    assert_eq!(reply["input_dispatched"], true, "{reply}");
    assert_eq!(reply["effect_status"], "effect_indeterminate", "{reply}");
    assert!(
        reply["remedy"]
            .as_str()
            .unwrap()
            .contains("The clear keys may already have removed"),
        "{reply}"
    );
    assert!(!state
        .inputs
        .iter()
        .any(|method| method == "Input.dispatchKeyEvent(char)"));
}

#[tokio::test]
async fn type_clear_first_replaces_plain_fields_that_refill() {
    for (tag, refill, text) in [
        ("textarea", None, "new"),
        ("div", None, "new"),
        ("input", Some("0"), "25"),
        ("textarea", Some("__/__/____"), "11/03/2026"),
    ] {
        let fixture = with_keys(type_field_fixture("text", ""));
        {
            let mut state = fixture.state.lock().unwrap();
            let target = &mut state.dom_override.as_mut().unwrap()["nodes"][3];
            target["localName"] = json!(tag);
            target["nodeName"] = json!(tag.to_ascii_uppercase());
            if tag == "div" {
                target["attributes"] = json!(["contenteditable", "true"]);
            }
            state.ax_override.as_mut().unwrap()["nodes"][2]["role"]["value"] = json!("textbox");
            state.type_refill_after_delete = refill.map(str::to_owned);
        }
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        let (reply, _) = fixture
            .call(
                1,
                json!({"browser":"user","action":"type","tab":tab,
            "ref":reference(&snapshot,"Message"),"text":text,"clear_first":true}),
                "allow_30m",
            )
            .await;
        assert_eq!(reply["outcome"], "ok", "{tag} {refill:?}: {reply}");
        let state = fixture.state.lock().unwrap();
        assert_eq!(state.typed_value, text);
    }
}

#[tokio::test]
async fn type_clear_first_refuses_an_unknown_mirror_before_any_key() {
    let fixture = with_keys(type_field_fixture("text", ""));
    fixture.state.lock().unwrap().type_unknown_mirror = true;
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let (reply, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"type","tab":tab,
        "ref":reference(&snapshot,"Message"),"text":"25","clear_first":true}),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "refused", "{reply}");
    assert_eq!(reply["reason"], "type_clear_not_ready", "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert!(
        reply["remedy"]
            .as_str()
            .unwrap()
            .contains("if a fresh read shows the field is empty"),
        "{reply}"
    );
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.typed_value, "7");
    assert!(!state
        .inputs
        .iter()
        .any(|method| method.starts_with("Input.")));
}

/// A field that a focus handler replaces with an equivalent one, whose node is 40.
pub(super) fn replaced_on_focus(fixture: &Fixture) {
    let safe = safe_replacement();
    let mut from = safe.state.lock().unwrap();
    let mut to = fixture.state.lock().unwrap();
    to.ax_override = from.ax_override.take();
    to.type_capture_after_focus = from.type_capture_after_focus.take();
    to.type_focused_backend = from.type_focused_backend;
}

fn replacement_fixture(name: &str, role: &str, attrs: Value, frame: &str) -> Fixture {
    let fixture = with_keys(Fixture::new());
    let mut tree = ax();
    tree["nodes"][2]["role"]["value"] = json!("combobox");
    tree["nodes"][2]["name"]["value"] = json!("Search query");
    let mut replacement_tree = tree.clone();
    replacement_tree["nodes"][2]["backendDOMNodeId"] = json!(40);
    replacement_tree["nodes"][2]["role"]["value"] = json!(role);
    replacement_tree["nodes"][2]["name"]["value"] = json!(name);
    replacement_tree["nodes"][2]["frameId"] = json!(frame);
    replacement_tree["nodes"][2]["properties"] =
        json!([{"name":"focused","value":{"type":"boolean","value":true}}]);
    let mut replacement_dom = dom(false, false, false, false);
    replacement_dom["nodes"][3]["nodeId"] = json!(40);
    replacement_dom["nodes"][3]["backendNodeId"] = json!(40);
    replacement_dom["nodes"][3]["attributes"] = attrs;
    {
        let mut state = fixture.state.lock().unwrap();
        state.ax_override = Some(tree);
        state.type_capture_after_focus = Some((replacement_dom, replacement_tree));
        state.type_focused_backend = Some(40);
    }
    fixture
}

fn safe_replacement() -> Fixture {
    replacement_fixture("Search query", "combobox", json!(["type", "text"]), "main")
}

async fn type_search(fixture: &Fixture) -> Value {
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_origin_always").await;
    fixture.call(1, json!({"browser":"user","action":"type","tab":tab,"ref":reference(&snapshot,"Search query"),"text":"rust language"}), "allow_30m").await.0
}

#[tokio::test]
async fn type_batches_unicode_scalars_and_rechecks_person_input() {
    let prefix = format!("{}👨‍👩‍👧‍👦🇺🇦👍🏽e\u{301}中", "x".repeat(241));
    assert_eq!(prefix.chars().count(), 255);
    let complete = format!("{prefix}next");
    for interrupted in [false, true] {
        let fixture = with_keys(Fixture::new());
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_origin_always").await;
        fixture.state.lock().unwrap().human_after_char_plan = interrupted;
        let (reply, _) = fixture
            .call(
                1,
                json!({"browser":"user","action":"type","tab":tab,
            "ref":reference(&snapshot,"Message"),"text":complete}),
                "allow_30m",
            )
            .await;
        let state = fixture.state.lock().unwrap();
        assert_eq!(
            state.typed_value,
            if interrupted { &prefix } else { &complete }.as_str()
        );
        assert_eq!(reply["input_dispatched"], true, "{reply}");
        if interrupted {
            assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
            assert_eq!(reply["reason"], "state_changed_by_person", "{reply}");
            assert!(
                reply["remedy"]
                    .as_str()
                    .unwrap()
                    .contains("Take a snapshot"),
                "{reply}"
            );
        } else {
            assert_eq!(reply["outcome"], "ok", "{reply}");
        }
        let counts: Vec<_> = state
            .commands
            .iter()
            .filter_map(|plan| plan["commands"].as_array())
            .filter_map(|commands| {
                assert!(commands
                    .iter()
                    .all(|command| command["method"] != "Input.insertText"));
                let chars: Vec<_> = commands.iter().filter(|command| is_char(command)).collect();
                if chars.is_empty() {
                    return None;
                }
                assert_eq!(commands[0]["method"], "Emulation.setFocusEmulationEnabled");
                assert!(chars.iter().all(|command| command["params"]["text"]
                    .as_str()
                    .is_some_and(|text| text.chars().count() == 1)
                    && command["params"]["focusBackendNodeId"].as_u64().is_some()));
                Some(chars.len())
            })
            .collect();
        assert_eq!(counts, if interrupted { vec![255] } else { vec![255, 4] });
    }
}

#[tokio::test]
async fn type_keeps_neutral_editor_keys_together_at_a_batch_boundary() {
    let fixture = with_keys(Fixture::new());
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_origin_always").await;
    let (reply, _) = fixture.call(1, json!({"browser":"user","action":"type","tab":tab,
        "ref":reference(&snapshot,"Message"),"text":format!("{}\t\r\n\r\ndone\r", "x".repeat(254))}), "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let state = fixture.state.lock().unwrap();
    let pairs: Vec<_> = state
        .commands
        .iter()
        .filter_map(|plan| plan["commands"].as_array())
        .flat_map(|commands| {
            assert!(commands.len() <= 256);
            commands.windows(2)
        })
        .filter(|pair| pair[0]["params"].get("commands").is_some())
        .map(|pair| {
            assert_eq!(pair[0]["method"], "Input.dispatchKeyEvent");
            assert_eq!(pair[0]["params"]["type"], "rawKeyDown");
            assert_eq!(pair[0]["params"]["key"], "Unidentified");
            assert!(pair[0]["params"].get("text").is_none());
            assert!(pair[0]["params"].get("code").is_none());
            assert!(pair[0]["params"]["focusBackendNodeId"].as_u64().is_some());
            assert_eq!(
                pair[1]["params"],
                json!({"type":"keyUp","key":"Unidentified"})
            );
            pair[0]["params"]["commands"][0].as_str().unwrap()
        })
        .collect();
    assert_eq!(
        pairs,
        [
            "insertTab",
            "insertLineBreak",
            "insertLineBreak",
            "insertLineBreak"
        ]
    );
}

#[tokio::test]
async fn type_refuses_unsupported_c0_without_dispatching_input() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_origin_always").await;
    for scalar in '\0'..='\u{1f}' {
        if matches!(scalar, '\t' | '\r' | '\n') {
            continue;
        }
        let (reply, _) = fixture
            .call(
                1,
                json!({"browser":"user","action":"type","tab":tab,
            "ref":reference(&snapshot,"Message"),"text":format!("first{scalar}second")}),
                "allow_30m",
            )
            .await;
        assert_eq!(reply["outcome"], "invalid_request", "{reply}");
        assert_eq!(reply["detail"]["field"], "text", "{reply}");
        assert_eq!(
            reply["detail"]["reason_code"], "unsupported_value",
            "{reply}"
        );
        assert_eq!(reply["input_dispatched"], false, "{reply}");
    }
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
}

#[tokio::test]
async fn focus_replacement_receives_text_in_the_new_node() {
    let fixture = safe_replacement();
    let reply = type_search(&fixture).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.typed_value, "rust language");
    assert_eq!(state.type_resolved_backend, 40);
    assert_eq!(state.inputs, ["DOM.focus", "Input.dispatchKeyEvent(char)"]);
}

#[tokio::test]
async fn unsafe_focus_replacements_never_receive_text() {
    for (name, role, attrs, frame) in [
        ("Other search", "combobox", json!(["type", "text"]), "main"),
        ("Search query", "textbox", json!(["type", "text"]), "main"),
        (
            "Search query",
            "combobox",
            json!(["type", "password"]),
            "main",
        ),
        (
            "Search query",
            "combobox",
            json!(["type", "text", "autocomplete", "cc-number"]),
            "main",
        ),
        (
            "Search query",
            "combobox",
            json!(["type", "text", "readonly", ""]),
            "main",
        ),
        (
            "Search query",
            "combobox",
            json!(["type", "text"]),
            "foreign",
        ),
    ] {
        let fixture = replacement_fixture(name, role, attrs.clone(), frame);
        let reply = type_search(&fixture).await;
        assert_eq!(
            reply["outcome"], "outcome_unknown",
            "{name}/{role}/{attrs}/{frame}: {reply}"
        );
        let state = fixture.state.lock().unwrap();
        assert_eq!(state.inputs, ["DOM.focus"], "{reply}");
        assert!(state.typed_value.is_empty(), "{reply}");
        assert!(
            reply["remedy"]
                .as_str()
                .unwrap()
                .contains("requested text was not sent"),
            "{reply}"
        );
        assert!(
            !reply["remedy"].as_str().unwrap().contains("Do not repeat"),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn person_or_navigation_after_focus_prevents_adoption() {
    for reaction in [
        PageReaction::PersonKey,
        PageReaction::PersonClick,
        PageReaction::Reload,
        PageReaction::ChildNavigation,
    ] {
        let fixture = safe_replacement();
        fixture.state.lock().unwrap().page_reaction = Some(reaction);
        let reply = type_search(&fixture).await;
        assert_eq!(reply["outcome"], "outcome_unknown", "{reaction:?}: {reply}");
        assert!(
            matches!(
                reply["reason"].as_str(),
                Some("state_changed_by_person" | "observer_unavailable")
            ),
            "{reply}"
        );
        assert_eq!(fixture.state.lock().unwrap().inputs, ["DOM.focus"]);
    }
}

#[tokio::test]
async fn an_attached_original_cannot_handoff_to_a_focused_lookalike() {
    let fixture = safe_replacement();
    {
        let mut state = fixture.state.lock().unwrap();
        state.type_capture_after_focus.as_mut().unwrap().0["nodes"]
            .as_array_mut()
            .unwrap()
            .push(dom(false, false, false, false)["nodes"][3].clone());
    }
    let reply = type_search(&fixture).await;
    assert_eq!(reply["reason"], "type_focus_not_ready", "{reply}");
    assert_eq!(fixture.state.lock().unwrap().inputs, ["DOM.focus"]);
}

#[tokio::test]
async fn adopted_node_is_reverified_before_inserting_text() {
    let fixture = safe_replacement();
    {
        let mut state = fixture.state.lock().unwrap();
        let mut changed = state.type_capture_after_focus.as_ref().unwrap().0.clone();
        changed["nodes"][3]["attributes"] = json!(["type", "password"]);
        state.type_dom_after_focus_check = Some(changed);
        state.type_focus_checks_before_mutation = 1;
    }
    let reply = type_search(&fixture).await;
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["reason"], "classification_changed", "{reply}");
    assert_eq!(fixture.state.lock().unwrap().inputs, ["DOM.focus"]);
}

#[tokio::test]
async fn an_ax_focus_hint_must_be_confirmed_by_the_active_element() {
    let fixture = safe_replacement();
    fixture.state.lock().unwrap().type_focused_backend = Some(4);
    let reply = type_search(&fixture).await;
    assert_eq!(reply["reason"], "type_focus_not_ready", "{reply}");
    assert_eq!(fixture.state.lock().unwrap().inputs, ["DOM.focus"]);
}
