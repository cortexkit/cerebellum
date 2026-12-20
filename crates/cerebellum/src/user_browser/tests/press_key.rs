use super::*;

fn key(tab: &str, read: &Value, reference: &str, key: &str) -> Value {
    json!({"action":"press_key","browser":"user","tab":tab,"snapshot_id":read["snapshot_id"],"ref":reference,"key":key})
}

fn form(field: u64, override_action: Option<&str>) -> Value {
    let mut page = dom(false, false, false, false);
    let nodes = page["nodes"].as_array_mut().unwrap();
    nodes.push(json!({"nodeId":7,"parentId":2,"backendNodeId":7,"nodeType":1,"nodeName":"FORM","localName":"form","attributes":["method","post","action","/submit"]}));
    for node in nodes {
        if node["backendNodeId"] == field || node["backendNodeId"] == 3 {
            node["parentId"] = json!(7);
        }
        if node["backendNodeId"] == 3 {
            node["attributes"] = if let Some(action) = override_action {
                json!(["type", "submit", "formaction", action, "formmethod", "get"])
            } else {
                json!(["type", "submit"])
            };
        }
    }
    page
}

async fn native_edit_needs_site_edit(tag: &str, action: &str) {
    use super::website_reader::{recovered, store_at, ORIGIN, T};
    use crate::agent_grants::{BrowserTarget, GrantSubject};
    use crate::authorization::{COMPOSE, MUTATE_REVERSIBLE};

    for level in [COMPOSE, MUTATE_REVERSIBLE] {
        let (store, _) = store_at(T);
        let fixture = recovered(&store, &[]);
        let multiline = matches!(tag, "textarea" | "div");
        let backend = if multiline { 4 } else { 3 };
        let mut dom = form(4, None);
        let nodes = dom["nodes"].as_array_mut().unwrap();
        let target = &mut nodes[(backend - 1) as usize];
        target["localName"] = json!(tag);
        target["nodeName"] = json!(tag.to_ascii_uppercase());
        target["attributes"] = if multiline {
            json!([])
        } else {
            json!(["type", "reset"])
        };
        if tag == "div" {
            // The focused descendant gets editing behavior from its parent.
            target["attributes"] = json!(["tabindex", "0"]);
            nodes.last_mut().unwrap()["attributes"] = json!(["contenteditable", "plaintext-only"]);
        }
        {
            let mut state = fixture.state.lock().unwrap();
            state.top_level_only = true;
            state.dom_override = Some(dom);
            state.hit_backend = Some(backend);
        }
        super::agent_enforcement::seed_level(
            &store,
            BrowserTarget::UserBrowser,
            GrantSubject::Origin(ORIGIN.into()),
            level,
        );
        let tab = fixture.claim(1).await;
        let (read, _) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(read["outcome"], "ok", "{read}");
        let target = reference(&read, if multiline { "Message" } else { "Go" });
        let args = match action {
            "click" => super::click_regressions::click(&tab, &read, &target),
            "click_point" => {
                let (image, _) = fixture
                    .call(
                        1,
                        json!({"browser":"user","action":"screenshot","tab":tab}),
                        "deny",
                    )
                    .await;
                assert_eq!(image["outcome"], "ok", "{image}");
                json!({"browser":"user","action":"click_point","tab":tab,
                    "snapshot_id":image["snapshot_id"],"point":{"x":0,"y":0},
                    "image_width_px":image["image_width_px"],"image_height_px":image["image_height_px"],
                    "intent":"reset form","severity":{"tier":2,"credential":false,"financial":false}})
            }
            "press_key" => key(&tab, &read, &target, "enter"),
            _ => unreachable!(),
        };
        let (reply, cards) = fixture.call(1, args, "deny").await;
        if level == COMPOSE {
            assert!(
                fixture.state.lock().unwrap().inputs.is_empty(),
                "{tag} {action}: Browse dispatched: {reply}"
            );
            assert_eq!(
                reply["reason"], "consent_declined",
                "{tag} {action}: {reply}"
            );
        } else {
            assert_eq!(reply["outcome"], "ok", "{tag} {action}: {reply}");
            assert!(cards.is_empty(), "Edit already covers {tag} {action}");
            assert!(!fixture.state.lock().unwrap().inputs.is_empty());
        }
    }
}

#[tokio::test]
async fn user_native_reset_needs_edit_for_click_point_and_enter() {
    for tag in ["button", "input"] {
        for action in ["click", "click_point", "press_key"] {
            native_edit_needs_site_edit(tag, action).await;
        }
    }
}

#[tokio::test]
async fn user_native_multiline_enter_needs_edit() {
    for tag in ["textarea", "div"] {
        native_edit_needs_site_edit(tag, "press_key").await;
    }
}

#[tokio::test]
async fn keyboard_input_rechecks_native_focus_after_a_passing_probe() {
    for action in ["type", "press_key"] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        let target = reference(&snapshot, "Message");
        // The preparation probe passes, then the fixture moves native focus.
        fixture.state.lock().unwrap().type_move_focus_after_probe = true;
        let args = if action == "type" {
            json!({"action":"type","browser":"user","tab":tab,"snapshot_id":snapshot["snapshot_id"],"ref":target,"text":"fixture"})
        } else {
            key(&tab, &snapshot, &target, "enter")
        };
        let (reply, _) = fixture.call(1, args, "allow_30m").await;
        assert_eq!(reply["reason"], "type_focus_not_ready", "{action}: {reply}");
        let state = fixture.state.lock().unwrap();
        assert!(state.commands.iter().any(|plan| {
            plan["navigation_guard"]["guard_popups"] == true
                && plan["interaction_epoch"] == snapshot["interaction_epoch"]
                && plan["commands"].as_array().is_some_and(|commands| {
                    commands.iter().any(|command| {
                        command["method"] == "Input.dispatchKeyEvent"
                            && if action == "type" {
                                command["params"]["type"] == "char"
                            } else {
                                command["params"]["type"] == "keyDown"
                            }
                            && command["frame_id"] == "main"
                            && command["params"]["focusBackendNodeId"] == 4
                    })
                })
        }));
        assert_eq!(state.inputs, ["DOM.focus"], "{action}: {reply}");
        assert!(state.typed_value.is_empty());
    }
}

#[tokio::test]
async fn number_and_email_caret_keys_refuse_before_dispatch_if_focus_is_elsewhere() {
    for kind in ["number", "email"] {
        let fixture = type_field_fixture(kind, "");
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        fixture.state.lock().unwrap().type_focused_backend = Some(u64::MAX);
        let (reply, _) = fixture.call(1, json!({"browser":"user","action":"type","tab":tab,"ref":reference(&snapshot,"Message"),"text":"30"}), "allow_30m").await;
        assert_eq!(reply["reason"], "type_focus_not_ready", "{kind}: {reply}");
        assert_eq!(fixture.state.lock().unwrap().inputs, ["DOM.focus"]);
    }
}

#[tokio::test]
async fn keyboard_input_without_focus_readback_is_sent_but_not_confirmed() {
    for action in ["type", "press_key"] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        fixture.state.lock().unwrap().type_lose_focus_after_input = true;
        let target = reference(&snapshot, "Message");
        let args = if action == "type" {
            json!({"action":"type","browser":"user","tab":tab,"snapshot_id":snapshot["snapshot_id"],"ref":target,"text":"fixture"})
        } else {
            key(&tab, &snapshot, &target, "enter")
        };
        let (reply, _) = fixture.call(1, args, "allow_30m").await;
        assert_eq!(reply["outcome"], "outcome_unknown", "{action}: {reply}");
        assert_eq!(reply["input_dispatched"], true, "{reply}");
        assert!(
            reply["remedy"]
                .as_str()
                .unwrap()
                .starts_with("Sent, but not confirmed. Keyboard input may have gone elsewhere."),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn typing_consumes_remote_objects_in_the_same_plan_that_resolves_them() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let (reply, _) = fixture.call(1, json!({"browser":"user","action":"type","tab":tab,"ref":reference(&snapshot,"Message"),"text":"hello","clear_first":true}), "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.typed_value, "hello");
    let (mut selection, mut focus) = (false, false);
    for plan in &state.commands {
        let Some(commands) = plan["commands"].as_array() else {
            continue;
        };
        for (index, command) in commands.iter().enumerate() {
            if !command["frame_id"].is_null() {
                assert!(
                    command["frame_id"].is_string(),
                    "routing uses verified CDP frame ids"
                );
                assert!(command["loader_id"].is_string());
                assert!(command["session_id"].is_string());
            }
            if command["method"] == "Runtime.callFunctionOn" {
                selection |= command["params"]["functionDeclaration"] == functions::SELECT;
                let object = &command["params"]["objectId"];
                assert!(
                    !object.is_string(),
                    "a remote object id must not outlive debugger detach"
                );
                let source = object["$result"].as_u64().unwrap() as usize;
                assert!(source < index);
                assert_eq!(commands[source]["method"], "DOM.resolveNode");
                assert_eq!(object["path"], json!(["object", "objectId"]));
            } else if super::type_replacement::is_char(command) {
                assert_eq!(command["params"]["focusBackendNodeId"], 4);
                focus = true;
            }
        }
    }
    assert!(selection && focus, "both checks must execute");
}

#[tokio::test]
async fn press_key_enter_submits_the_search_form_after_click_equivalent_approval() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.dom_override = Some(form(4, None));
        state.press_key_submits = true;
    }
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let (refused_click, click_cards) = fixture
        .call(
            1,
            click(&tab, &snapshot, &reference(&snapshot, "Go")),
            "deny",
        )
        .await;
    assert_eq!(
        refused_click["reason"], "consent_declined",
        "{refused_click}"
    );
    let (reply, key_cards) = fixture
        .call(
            1,
            key(&tab, &snapshot, &reference(&snapshot, "Message"), "enter"),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(reply["page_changed"], true);
    assert_eq!(key_cards.len(), 1);
    assert!(key_cards[0]["facts"].is_array(), "{key_cards:?}");
    assert_eq!(key_cards[0]["facts"], click_cards[0]["facts"]);
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.tabs[&tab].url, "https://example.com/submitted");
    let commands = state
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten());
    let key_events = commands
        .filter(|command| command["method"] == "Input.dispatchKeyEvent")
        .map(|command| command["params"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        key_events,
        [
            json!({"type":"keyDown","key":"Enter","code":"Enter","windowsVirtualKeyCode":13,"text":"\r","focusBackendNodeId":4}),
            json!({"type":"keyUp","key":"Enter","code":"Enter","windowsVirtualKeyCode":13}),
        ]
    );
}

#[tokio::test]
async fn press_key_enter_discloses_sign_in_and_honors_the_submitters_destination() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    fixture.state.lock().unwrap().dom_override =
        Some(form(5, Some("https://identity.example/session")));
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let (reply, cards) = fixture
        .call(
            1,
            key(&tab, &snapshot, &reference(&snapshot, "Password"), "enter"),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(cards.len(), 2, "{cards:?}");
    for card in &cards {
        assert_eq!(card["scope"]["hazards"], json!(HazardClass::ALL));
        assert!(
            card["options"][0]["detail"].as_str().unwrap().contains(
                "submitting sign-in forms, payment forms and forms the browser can't fully check"
            ),
            "{card}"
        );
    }
    assert!(
        cards[1].to_string().contains("https://identity.example"),
        "{cards:?}"
    );
}

#[tokio::test]
async fn press_key_refuses_payment_month_edits_without_focusing() {
    let fixture = type_field_fixture("number", "cc-exp-month");
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let month = reference(&snapshot, "Message");
    for name in [
        "up",
        "down",
        "left",
        "right",
        "page_up",
        "page_down",
        "home",
        "end",
        "backspace",
        "delete",
    ] {
        let (reply, _) = fixture
            .call(1, key(&tab, &snapshot, &month, name), "allow_30m")
            .await;
        assert_eq!(
            reply["detail"]["reason_code"], "payment_field",
            "{name}: {reply}"
        );
        assert_eq!(reply["input_dispatched"], false, "{name}: {reply}");
    }
    {
        let state = fixture.state.lock().unwrap();
        assert!(state.inputs.is_empty());
        assert!(!state
            .commands
            .iter()
            .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
            .any(|step| step["method"] == "DOM.focus"));
    }
    for name in ["tab", "escape"] {
        let (reply, _) = fixture
            .call(1, key(&tab, &snapshot, &month, name), "allow_30m")
            .await;
        assert_eq!(reply["outcome"], "ok", "{name}: {reply}");
        assert_eq!(reply["input_dispatched"], true, "{name}: {reply}");
    }
}

#[tokio::test]
async fn press_key_preserves_field_and_fresh_read_guards() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let password = reference(&snapshot, "Password");
    for name in ["backspace", "delete", "up", "down"] {
        let (reply, _) = fixture
            .call(1, key(&tab, &snapshot, &password, name), "deny")
            .await;
        assert_eq!(
            reply["detail"]["reason_code"], "credential_field",
            "{reply}"
        );
    }
    let (unknown, _) = fixture
        .call(1, key(&tab, &snapshot, &password, "control_w"), "deny")
        .await;
    assert_eq!(unknown["outcome"], "invalid_request", "{unknown}");
    assert_eq!(unknown["detail"]["field"], "key");
    let (stale, _) = fixture
        .call(1, key(&tab, &snapshot, "e999", "tab"), "deny")
        .await;
    assert_eq!(stale["reason"], "ref_scope_mismatch", "{stale}");
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
    let (allowed, _) = fixture
        .call(1, key(&tab, &snapshot, &password, "tab"), "allow_30m")
        .await;
    assert_eq!(allowed["outcome"], "ok", "{allowed}");
    assert_eq!(allowed["page_changed"], false);
    {
        let mut state = fixture.state.lock().unwrap();
        state.inputs.clear();
        state.human_before_input = true;
    }
    let (refused, _) = fixture
        .call(1, key(&tab, &snapshot, &password, "tab"), "deny")
        .await;
    assert_eq!(refused["reason"], "state_changed_by_person", "{refused}");
    assert_eq!(refused["input_dispatched"], false);
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
    let journal = fixture.planes.browser.journal_export_for_test().await;
    assert!(journal.contains("\"action\":\"press_key\""));
    assert!(journal.contains("\"key\":\"tab\""));
    assert!(!journal.contains("secret-value"));
    let outcome = journal
        .lines()
        .map(crate::journal::assert_legacy_key_entry)
        .filter_map(|entry| entry.detail)
        .find(|detail| {
            detail["action"] == "press_key" && detail["key"] == "tab" && detail["outcome"] == "ok"
        });
    assert!(
        outcome.is_some(),
        "the running journal reader preserves the user's key event"
    );
}
