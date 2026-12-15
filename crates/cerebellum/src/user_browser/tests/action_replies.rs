use super::*;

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
        Some("Sent; no change on the page yet. Read the page before you try again."),
        "{again}"
    );
    println!("{read}\n{again}");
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
