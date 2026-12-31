use super::*;

pub(super) fn extension_revision(state: &DoubleState) -> Option<u64> {
    state.extension_revision.unwrap_or(Some(EXTENSION_REVISION))
}

/// `value` (a reply or refusal object) with the double's revision stamp.
pub(super) fn stamp_revision(state: &DoubleState, mut value: Value) -> Value {
    if let Some(revision) = extension_revision(state) {
        value["extension_revision"] = json!(revision);
    }
    value
}

pub(super) enum BlockedNavigation {
    ReportOrigin(String),
    WithholdOrigin(String),
    /// The click starts this document request, allowed or stopped by the policy.
    Request {
        method: &'static str,
        url: String,
    },
}

pub(super) fn blocked_by_policy(state: &DoubleState, plan: &Value) -> bool {
    let guard = &plan["navigation_guard"];
    match &state.attempted_navigation_after_click {
        Some(BlockedNavigation::Request { method, url }) => {
            navigation_guard::releases_mouse(plan) && !navigation_guard::allows(guard, method, url)
        }
        Some(
            BlockedNavigation::ReportOrigin(origin) | BlockedNavigation::WithholdOrigin(origin),
        ) => {
            navigation_guard::allows(guard, "GET", "https://example.com")
                && !navigation_guard::allows(guard, "GET", origin)
        }
        None => false,
    }
}

pub(super) fn blocked_reply(state: &DoubleState) -> MessageBody {
    let mut reason = json!({"reason":"navigation_blocked", "navigation_dispatched":false});
    match &state.attempted_navigation_after_click {
        Some(BlockedNavigation::ReportOrigin(origin)) => {
            reason["origin"] = json!(origin);
            reason["approval"] = json!("load");
        }
        Some(BlockedNavigation::Request { method, url }) => {
            reason["origin"] = json!(origin(url).unwrap());
            reason["approval"] = json!(navigation_guard::level(method));
        }
        _ => {}
    }
    MessageBody::Refused {
        reason: stamp_revision(state, reason).to_string(),
        input_dispatched: true,
        detached: true,
    }
}

fn assert_unconfirmed_without_page(reply: &Value) {
    assert_eq!(
        reply["state_text"],
        "Sent, but not confirmed. Don't repeat the action; read the page again.\n",
        "{reply}"
    );
    assert!(reply.get("state_report").is_none(), "{reply}");
    assert!(reply.get("snapshot_id").is_none(), "{reply}");
}

#[tokio::test]
async fn user_click_reports_a_private_navigation_block_without_origin_or_retry_grant() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (page, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let site = "https://private.example";
    fixture
        .state
        .lock()
        .unwrap()
        .attempted_navigation_after_click = Some(BlockedNavigation::WithholdOrigin(site.into()));
    let (reply, _) = fixture.call(1, json!({
        "browser":"user", "action":"click", "tab":tab, "snapshot_id":page["snapshot_id"],
        "ref":reference(&page,"Go"), "intent":"follow the link", "severity":{"tier":2,"credential":false,"financial":false}
    }), "allow_30m").await;
    assert_eq!(reply["reason"], "navigation_blocked", "{reply}");
    assert_eq!(
        reply["remedy"],
        "Chrome stopped a navigation. Take a snapshot to see what the tab shows. Don't repeat an action that was already sent."
    );
    assert_eq!(reply["input_dispatched"], true, "{reply}");
    assert_eq!(reply["effect_status"], "effect_indeterminate", "{reply}");
    assert!(reply.get("detail").is_none(), "{reply}");
    assert!(!reply.to_string().contains(site), "{reply}");
    assert_unconfirmed_without_page(&reply);
    crate::browser::validate_user_browser_result("click", &reply).unwrap();
}

#[tokio::test]
async fn user_click_reports_a_blocked_navigation_without_claiming_no_effect() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (page, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let site = "https://unapproved.example";
    fixture
        .state
        .lock()
        .unwrap()
        .attempted_navigation_after_click = Some(BlockedNavigation::ReportOrigin(site.into()));
    let (reply, _) = fixture.call(1, json!({
        "browser":"user", "action":"click", "tab":tab, "snapshot_id":page["snapshot_id"],
        "ref":reference(&page,"Go"), "intent":"follow the link", "severity":{"tier":2,"credential":false,"financial":false}
    }), "allow_30m").await;
    assert_eq!(reply["reason"], "navigation_blocked", "{reply}");
    assert_eq!(reply["detail"]["attempted_origin"], site, "{reply}");
    assert_eq!(reply["input_dispatched"], true, "{reply}");
    assert_eq!(reply["effect_status"], "effect_indeterminate", "{reply}");
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["remedy"], "Chrome blocked navigation to https://unapproved.example before sending the request, because the person hasn't approved opening that site. Call open_grant with the arguments in detail.grant_request. Once allowed, read the tab, and navigate it to the site if it shows an error page.");
    assert_unconfirmed_without_page(&reply);
    crate::browser::validate_user_browser_result("click", &reply).unwrap();
}

#[tokio::test]
async fn user_click_masks_numeric_payment_field_changes() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let mut before = ax();
    before["nodes"][2]["role"]["value"] = json!("spinbutton");
    before["nodes"][2]["value"] = json!({"value":"111111"});
    {
        let mut state = fixture.state.lock().unwrap();
        state.payment = true;
        state.ax_override = Some(before.clone());
    }
    let (page, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    before["nodes"][2]["value"]["value"] = json!("222222");
    fixture.state.lock().unwrap().ax_override = Some(before);
    let click = json!({"browser":"user","action":"click","tab":tab,"snapshot_id":page["snapshot_id"],"ref":reference(&page,"Go"),"intent":"update payment form display","severity":{"tier":2,"credential":false,"financial":false}});
    let (reply, _) = fixture.call(1, click, "allow_30m").await;
    assert_eq!(reply["input_dispatched"], true, "{reply}");
    let report = reply["state_text"].as_str().unwrap();
    assert!(!report.contains("222222"), "{report}");
    assert!(!report.contains("111111"), "{report}");
}

#[tokio::test]
async fn user_click_reports_checkbox_changes_and_masks_field_values() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let mut before = ax();
    before["nodes"][1]["role"]["value"] = json!("checkbox");
    before["nodes"][1]["name"]["value"] = json!("Newsletter");
    fixture.state.lock().unwrap().ax_override = Some(before.clone());
    let (page, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let target = reference(&page, "Newsletter");
    before["nodes"][1]["properties"] = json!([{"name":"checked","value":{"value":"true"}}]);
    before["nodes"][3]["value"]["value"] = json!("changed-password-value");
    fixture.state.lock().unwrap().ax_override = Some(before);
    let mut click = json!({"browser":"user","action":"click","tab":tab,"snapshot_id":page["snapshot_id"],"ref":target,"intent":"tick box","severity":{"tier":2,"credential":false,"financial":false}});
    let (read, _) = fixture.call(1, click.clone(), "allow_30m").await;
    assert_eq!(read["input_dispatched"], true, "{read}");
    assert_eq!(read["state_report"], "diff", "{read}");
    let text = read["state_text"].as_str().unwrap();
    assert_eq!(
        text.lines().next(),
        Some("Sent; the page changed (see below)."),
        "{read}"
    );
    assert!(
        text.lines().any(|line| line.starts_with('~')
            && line.contains(&format!("{target} checkbox (checked) Newsletter"))),
        "{text}"
    );
    assert!(!text.contains("changed-password-value"));
    assert!(!text.contains("secret-value"));
    assert!(read["settlement_reason"]
        .as_str()
        .unwrap()
        .contains("still be changing"));
    click["snapshot_id"] = read["snapshot_id"].clone();
    let (again, _) = fixture.call(1, click, "allow_30m").await;
    assert_eq!(again["input_dispatched"], true, "{again}");
    assert_eq!(
        again["state_text"]
            .as_str()
            .and_then(|text| text.lines().next()),
        Some("Sent; no change on the page yet. Don't repeat the action; read the page again."),
        "{again}"
    );
    println!("{read}\n{again}");
}

/// The snapshot folds the field, so its ref first appears in the click report.
#[tokio::test]
async fn a_click_report_gives_a_folded_element_a_usable_ref() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let page = |focused: &str| {
        let mut page = ax();
        let nodes = page["nodes"].as_array_mut().unwrap();
        nodes[0]["childIds"] = json!(["button", "main"]);
        nodes.retain(|node| node["nodeId"] != "secret" && node["nodeId"] != "foreign");
        nodes[2]["properties"] = json!([{"name":"focused","value":{"value":focused}}]);
        let mut children = Vec::new();
        for line in 0..20_u8 {
            let id = format!("line-{line}");
            nodes.push(json!({"nodeId":id,"ignored":false,"role":{"value":"StaticText"},
                "name":{"value":format!("Paragraph {} about the options further down the page", char::from(b'a' + line))},
                "backendDOMNodeId":100 + u64::from(line)}));
            children.push(json!(id));
        }
        children.push(json!("text"));
        nodes.push(
            json!({"nodeId":"main","ignored":false,"role":{"value":"main"},
            "name":{"value":"Contact"},"backendDOMNodeId":90,"childIds":children}),
        );
        page
    };
    fixture.state.lock().unwrap().ax_override = Some(page("false"));
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let outline = snapshot["state_text"].as_str().unwrap();
    assert!(outline.contains("more lines"), "{outline}");
    assert!(!outline.contains("Message"), "{outline}");

    fixture.state.lock().unwrap().ax_override = Some(page("true"));
    let click = json!({"browser":"user","action":"click","tab":tab,"snapshot_id":snapshot["snapshot_id"],"ref":reference(&snapshot,"Go"),"intent":"open the form","severity":{"tier":2,"credential":false,"financial":false}});
    let (clicked, _) = fixture.call(1, click, "allow_30m").await;
    let text = clicked["state_text"].as_str().unwrap();
    println!("{text}");
    let changed: Vec<_> = text.lines().skip(1).collect();
    assert_eq!(changed.len(), 2, "{text}");
    assert_eq!(
        changed[0],
        format!("  {} main Contact", reference(&snapshot, "Contact")),
        "{text}"
    );
    let field = changed[1]
        .strip_prefix("~   ")
        .and_then(|line| line.strip_suffix(" textbox (focused) Message"))
        .expect("the field is a change, not a new element");

    let retained = |reference: &str| {
        let state = fixture.planes.user_browser.target().state_for_test();
        state
            .snapshots_for_test()
            .values()
            .any(|snapshot| snapshot.refs_for_test().contains_key(reference))
    };
    assert!(retained(field), "{text}");
    let hidden = fixture
        .planes
        .user_browser
        .target()
        .state_for_test()
        .snapshots_for_test()
        .values()
        .flat_map(|snapshot| snapshot.outline_refs_for_test().iter())
        .flat_map(|(_, elements)| elements)
        .find(|(backend, _)| *backend == 119)
        .map(|(_, number)| format!("e{number}"))
        .expect("the last paragraph was captured");
    assert!(!retained(&hidden), "{text}");
    let act = |target: &str| json!({"browser":"user","action":"click","tab":tab,"snapshot_id":clicked["snapshot_id"],"ref":target,"intent":"use the form","severity":{"tier":2,"credential":false,"financial":false}});
    let (refused, _) = fixture.call(1, act(&hidden), "").await;
    assert_ne!(refused["input_dispatched"], true, "{refused}");
    assert_eq!(refused["outcome"], "refused", "{refused}");
    fixture.state.lock().unwrap().hit_backend = Some(4);
    let (used, _) = fixture.call(1, act(field), "allow_30m").await;
    assert_eq!(used["input_dispatched"], true, "{used}");
}

#[tokio::test]
async fn user_click_reports_a_new_dialog_then_replaces_the_outline_on_navigation() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (page, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let mut after = ax();
    after["nodes"][0]["childIds"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!("dialog"));
    after["nodes"].as_array_mut().unwrap().extend([
        json!({"nodeId":"dialog","ignored":false,"role":{"value":"dialog"},"name":{"value":"Confirm changes"},"backendDOMNodeId":9,"properties":[{"name":"modal","value":{"value":true}}],"childIds":["help"]}),
        json!({"nodeId":"help","ignored":false,"role":{"value":"StaticText"},"name":{"value":"Click Go to continue"},"backendDOMNodeId":10}),
    ]);
    fixture.state.lock().unwrap().ax_override = Some(after);
    let click = json!({"browser":"user","action":"click","tab":tab,"snapshot_id":page["snapshot_id"],"ref":reference(&page,"Go"),"intent":"open dialog","severity":{"tier":2,"credential":false,"financial":false}});
    let (opened, _) = fixture.call(1, click.clone(), "allow_30m").await;
    let text = opened["state_text"].as_str().unwrap();
    assert!(
        text.lines()
            .nth(1)
            .unwrap()
            .contains("dialog (modal) Confirm changes"),
        "{opened}"
    );
    assert!(text.contains("Click Go to continue"));
    {
        let mut state = fixture.state.lock().unwrap();
        state.click_landing = Some("https://example.com/next".into());
        state.ax_override = None;
        state.settled = true;
    }
    let (landed, _) = fixture.call(1, click, "allow_30m").await;
    assert_eq!(landed["input_dispatched"], true, "{landed}");
    assert_eq!(landed["state_report"], "replacement", "{landed}");
    assert_eq!(landed["settled"], true);
    assert!(landed["state_text"]
        .as_str()
        .unwrap()
        .starts_with("Sent; the page changed (see below).\nState replaced:\n"));
    assert!(landed["state_text"]
        .as_str()
        .unwrap()
        .contains("example.com/next"));
    assert!(!landed["state_text"]
        .as_str()
        .unwrap()
        .contains("Confirm changes"));
}
