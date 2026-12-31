use super::*;

pub(super) fn with_site(sites: &BTreeMap<String, Value>, mut row: Value) -> Value {
    if let Some(site) = sites.get(row["tab"].as_str().unwrap()) {
        row["site"] = site.clone();
    }
    row
}

/// The handed tab's row in a status reply when the extension sends `site`.
async fn row_with(site: Option<Value>) -> Value {
    let fixture = Fixture::new();
    if let Some(site) = site {
        let mut state = fixture.state.lock().unwrap();
        state.status_sites.insert("handed".into(), site);
    }
    let (reply, cards) = fixture
        .call(1, json!({"browser":"user","action":"status"}), "deny")
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(cards.is_empty());
    assert!(crate::browser::validate_user_browser_result("status", &reply).is_ok());
    let rows = reply["tabs"].as_array().unwrap();
    rows.iter()
        .find(|row| row["tab"] == "handed")
        .unwrap()
        .clone()
}

#[tokio::test]
async fn status_names_the_site_of_a_tab_or_says_it_has_none() {
    let row = row_with(Some(json!("localhost:3000"))).await;
    assert_eq!(row["site"], "localhost:3000", "{row}");
    let row = row_with(Some(Value::Null)).await;
    assert_eq!(row.get("site"), Some(&Value::Null), "{row}");
}

#[tokio::test]
async fn status_lists_a_tab_without_a_site_it_was_not_sent_or_cannot_show() {
    let today = row_with(None).await;
    assert_eq!(
        today,
        json!({"tab":"handed","claim":"unclaimed_handed","interaction_epoch":today["interaction_epoch"]})
    );
    for site in [
        json!("github.com/private/repo"),
        json!("person@github.com"),
        json!(format!("{}.example", "a.".repeat(130))),
        json!(["github.com"]),
    ] {
        assert_eq!(row_with(Some(site.clone())).await, today, "{site}");
    }
}
