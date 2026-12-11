use super::*;

pub(super) fn click(tab: &str, snapshot: &Value, reference: &str) -> Value {
    json!({"browser":"user","action":"click","tab":tab,"snapshot_id":snapshot["snapshot_id"],"ref":reference,"intent":"press Go","severity":{"tier":2,"credential":false,"financial":false}})
}

pub(super) fn attach_download_reply(
    reply: &mut Value,
    commands: &[Value],
    download: Option<&Value>,
) {
    if let Some(download) = download.filter(|_| {
        commands.iter().any(|command| {
            command["method"] == "Input.dispatchMouseEvent"
                && command["params"]["type"] == "mouseReleased"
        })
    }) {
        reply["download"] = download.clone();
    }
}

#[tokio::test]
async fn click_reports_the_confirmed_download_with_only_a_basename() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let request = click(&tab, &snapshot, &reference(&snapshot, "Go"));
    for (name, message) in [
        (
            "fixture.mobileprovision",
            "Chrome started downloading \"fixture.mobileprovision\".",
        ),
        ("/other/private-name", "Chrome started a download."),
    ] {
        fixture.state.lock().unwrap().download_reply = Some(json!({"suggested_filename":name}));
        let (clicked, _) = fixture.call(1, request.clone(), "allow_30m").await;
        assert_eq!(clicked["outcome"], "ok", "{clicked}");
        assert_eq!(clicked["remedy"], message, "{clicked}");
        assert_eq!(clicked["interaction_epoch"], snapshot["interaction_epoch"]);
    }
}

#[tokio::test]
async fn passive_row_descendant_does_not_intercept_but_other_controls_do() {
    let fixture = Fixture::new();
    {
        let mut state = fixture.state.lock().unwrap();
        state.top_level_only = true;
        let mut capture = dom(false, false, false, false);
        let nodes = capture["nodes"].as_array_mut().unwrap();
        nodes[2] = json!({"nodeId":3,"parentId":2,"backendNodeId":3,"nodeType":1,"nodeName":"DIV","localName":"div","attributes":["role","row"]});
        for (id, parent, tag, attrs) in [
            (7, 3, "span", json!(["role", "cell"])),
            (8, 7, "div", json!([])),
            (
                9,
                7,
                "button",
                json!(["type", "button", "aria-label", "Remove"]),
            ),
            (
                10,
                2,
                "div",
                json!(["role", "dialog", "aria-label", "Review"]),
            ),
        ] {
            nodes.push(json!({"nodeId":id,"parentId":parent,"backendNodeId":id,"nodeType":1,"nodeName":tag.to_uppercase(),"localName":tag,"attributes":attrs}));
        }
        state.dom_override = Some(capture);
        state.hit_backend = Some(8);
    }
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let request = click(&tab, &snapshot, &reference(&snapshot, "Go"));
    let (clicked, _) = fixture.call(1, request.clone(), "allow_30m").await;
    assert_eq!(clicked["outcome"], "ok", "{clicked}");
    for (backend, role, name) in [(9, "button", "Remove"), (10, "dialog", "Review")] {
        {
            let mut state = fixture.state.lock().unwrap();
            state.inputs.clear();
            state.hit_backend = Some(backend);
        }
        let (blocked, _) = fixture.call(1, request.clone(), "").await;
        assert_eq!(blocked["reason"], "element_intercepted", "{blocked}");
        let remedy = blocked["remedy"].as_str().unwrap_or_default();
        assert!(remedy.contains(role) && remedy.contains(name), "{blocked}");
        assert!(fixture.state.lock().unwrap().inputs.is_empty());
    }
}

#[tokio::test]
async fn point_in_child_checks_top_screenshot_viewport_and_reports_actual_resize() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (image, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "allow_30m",
        )
        .await;
    let point = |image: &Value| json!({"browser":"user","action":"click_point","tab":tab,"snapshot_id":image["snapshot_id"],"point":{"x":0,"y":0},"image_width_px":1,"image_height_px":1,"intent":"click","severity":{"tier":2,"credential":false,"financial":false}});
    {
        let mut state = fixture.state.lock().unwrap();
        state.foreign_hit = true;
        state.child_viewport_width = Some(80);
    }
    let (parked, _) = fixture.call(1, point(&image), "allow_30m").await;
    assert_eq!(parked["outcome"], "not_started", "{parked}");
    let (image, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "allow_30m",
        )
        .await;
    let (clicked, _) = fixture.call(1, point(&image), "allow_30m").await;
    assert_eq!(clicked["outcome"], "ok", "{clicked}");
    fixture.state.lock().unwrap().inputs.clear();
    fixture.state.lock().unwrap().viewport_changed = true;
    let (changed, _) = fixture.call(1, point(&image), "").await;
    assert_eq!(changed["reason"], "viewport_changed", "{changed}");
    assert!(
        changed["remedy"]
            .as_str()
            .unwrap_or_default()
            .contains("width"),
        "{changed}"
    );
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
}

#[tokio::test]
async fn a_ref_omitted_from_a_new_filter_can_still_be_clicked() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().top_level_only = true;
    let tab = fixture.claim(1).await;
    let (first, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let reference = reference(&first, "Go");
    let (filtered, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"snapshot","tab":tab,"text_filter":"no such label"}),
            "",
        )
        .await;
    assert_eq!(filtered["outcome"], "ok", "{filtered}");
    assert!(!filtered["state_text"]
        .as_str()
        .unwrap()
        .contains(&reference));
    let request = click(&tab, &filtered, &reference);
    let (clicked, _) = fixture.call(1, request, "allow_30m").await;
    assert_eq!(clicked["outcome"], "ok", "{clicked}");
}

#[tokio::test]
async fn user_click_floor_names_the_required_tier() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let mut request = click(&tab, &snapshot, &reference(&snapshot, "Go"));
    request["severity"]["tier"] = json!(1);
    let (refused, _) = fixture.call(1, request, "").await;
    assert_eq!(refused["reason"], "severity_below_floor", "{refused}");
    assert!(
        refused["remedy"]
            .as_str()
            .unwrap_or_default()
            .contains("tier 2"),
        "{refused}"
    );
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
}

#[test]
fn dom_full_filter_refusal_names_the_mode_constraint() {
    let reply = validate(
        "snapshot",
        &json!({"tab":"t","mode":"dom_full","text_filter":"alfonso"}),
    )
    .unwrap_err();
    assert_eq!(reply["detail"]["field"], "text_filter");
    assert!(
        reply["remedy"]
            .as_str()
            .unwrap_or_default()
            .contains("not accepted in dom_full"),
        "{reply}"
    );
}
