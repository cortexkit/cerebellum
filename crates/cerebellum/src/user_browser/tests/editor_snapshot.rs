use super::*;

#[tokio::test]
async fn shared_browser_types_to_the_ref_printed_for_an_empty_generic_editor() {
    let fixture = Fixture::new();
    let mut tree = ax();
    tree["nodes"][2] = json!({
        "nodeId":"text","ignored":false,"role":{"type":"role","value":"generic"},
        "name":{"type":"computedString","value":""},"backendDOMNodeId":4,"childIds":[],
        "properties":[{"name":"editable","value":{"type":"token","value":"richtext"}}]
    });
    let mut markup = dom(false, false, false, false);
    markup["nodes"][3] = json!({
        "nodeId":4,"parentId":2,"backendNodeId":4,"nodeType":1,"nodeName":"DIV",
        "localName":"div","attributes":["id","notes","contenteditable","true"]
    });
    {
        let mut state = fixture.state.lock().unwrap();
        // The newer renderer must still produce a usable ref for an older
        // extension that sends individual key events.
        state.extension_revision = Some(Some(41));
        state.dom_override = Some(markup);
        state.ax_override = Some(tree);
        state.type_focused_backend = Some(4);
    }
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_origin_always").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    let reference = snapshot["state_text"]
        .as_str()
        .unwrap()
        .lines()
        .find_map(|line| {
            let (reference, rest) = line.trim().split_once(' ')?;
            (rest == "textbox").then_some(reference)
        })
        .expect("snapshot should print an unlabelled textbox ref");
    for filters in [json!({"role_filter":["textbox"]}), json!({"mode":"ax"})] {
        let mut args = json!({"browser":"user","action":"snapshot","tab":tab});
        args.as_object_mut()
            .unwrap()
            .extend(filters.as_object().unwrap().clone());
        let (reply, _) = fixture.call(1, args, "allow_origin_always").await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert!(
            reply["state_text"]
                .as_str()
                .unwrap()
                .lines()
                .any(|line| line.trim() == format!("{reference} textbox")),
            "{reply}"
        );
    }
    let (reply, _) = fixture.call(1, json!({"browser":"user","action":"type","tab":tab,"ref":reference,"text":"draft notes"}), "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.type_resolved_backend, 4);
    assert_eq!(state.inputs, ["DOM.focus", "Input.dispatchKeyEvent(char)"]);
    assert_eq!(state.typed_value, "draft notes");
}

#[tokio::test]
async fn shared_browser_expands_a_textarea_value_only_on_direct_unfiltered_zoom() {
    let fixture = Fixture::new();
    let value = format!("{}tail", "a".repeat(296));
    let mut tree = ax();
    tree["nodes"][0]["childIds"] = json!(["button", "text", "secret"]);
    tree["nodes"].as_array_mut().unwrap().pop();
    tree["nodes"][2]["value"] = json!({"type":"string","value":value});
    let mut markup = dom(false, false, false, false);
    markup["nodes"][3] = json!({
        "nodeId":4,"parentId":2,"backendNodeId":4,"nodeType":1,"nodeName":"TEXTAREA",
        "localName":"textarea","attributes":[]
    });
    {
        let mut state = fixture.state.lock().unwrap();
        state.top_level_only = true;
        state.dom_override = Some(markup);
        state.ax_override = Some(tree);
    }
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_origin_always").await;
    let key = reference(&snapshot, "textbox Message");
    assert!(
        !snapshot["state_text"].as_str().unwrap().contains("tail"),
        "{snapshot}"
    );
    for (roles, max_bytes, full, cut) in [
        (None, 5000, true, false),
        (Some(json!(["textbox"])), 5000, false, false),
        (None, 160, false, true),
    ] {
        let mut args = json!({"browser":"user","action":"snapshot","tab":tab,"zoom":key,"max_bytes":max_bytes});
        if let Some(roles) = roles {
            args["role_filter"] = roles;
        }
        let (reply, _) = fixture.call(1, args, "allow_origin_always").await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        let text = reply["state_text"].as_str().unwrap();
        assert!(text.len() <= max_bytes);
        assert_eq!(text.contains(&format!("Value: {value}\n")), full, "{reply}");
        assert_eq!(text.contains("[value cut]"), cut, "{reply}");
        assert_eq!(reply["truncated"], cut, "{reply}");
    }
}
