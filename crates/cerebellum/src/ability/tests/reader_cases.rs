use super::*;

fn choice(id: &str, label: &str, account: Option<&str>) -> ScopeChoice {
    ScopeChoice {
        id: id.into(),
        label: label.into(),
        account: account.map(str::to_owned),
        kind: None,
        detail: None,
    }
}

#[tokio::test]
async fn calendar_choice_pages_keep_their_order_cursor_and_labels() {
    let (planes, _) = setup(
        Data {
            choices: vec![
                choice("outside", "Other calendar", None),
                choice("bound", "Family calendar", None),
                choice("also-bound", "Work calendar", None),
            ],
            ..Default::default()
        },
        Platform::MacOs,
    );
    let page = |limit, cursor: Option<&str>| {
        let mut params = json!({"token":Token::Calendar.as_str(), "key":"calendar", "limit":limit});
        if let Some(cursor) = cursor {
            params["cursor"] = json!(cursor);
        }
        json!({"method":SCOPE_CHOICES, "params":params})
    };
    assert_eq!(
        body(&reserved(&planes, page(1, None)).await),
        json!({
            "choices":[{"id":"also-bound", "label":"Work calendar"}],
            "next_cursor":"eyJ2ZXJzaW9uIjoxLCJkaWdlc3QiOiJMeHF3dnlxN3BZTUJtWWtjSFJOWkZ3dlJOU2tmUHFEMVk5Z3k0Vzdqa1ZjIiwibGFzdCI6eyJ0aW1lX21zIjpudWxsLCJpZCI6ImFsc28tYm91bmQifX0"
        })
    );
    let first = body(&reserved(&planes, page(2, None)).await);
    let next = "eyJ2ZXJzaW9uIjoxLCJkaWdlc3QiOiJMeHF3dnlxN3BZTUJtWWtjSFJOWkZ3dlJOU2tmUHFEMVk5Z3k0Vzdqa1ZjIiwibGFzdCI6eyJ0aW1lX21zIjpudWxsLCJpZCI6ImJvdW5kIn19";
    assert_eq!(
        first,
        json!({
            "choices":[{"id":"also-bound", "label":"Work calendar"},{"id":"bound", "label":"Family calendar"}],
            "next_cursor":next
        })
    );
    assert_eq!(
        body(&reserved(&planes, page(2, first["next_cursor"].as_str())).await),
        json!({
            "choices":[{"id":"outside", "label":"Other calendar"}]
        })
    );

    let (planes, _) = setup(
        Data {
            choices: vec![
                choice("work-outlook", "Work", Some("Outlook")),
                choice("work-icloud", "Work", Some("iCloud")),
                choice("family", "Family", None),
            ],
            ..Default::default()
        },
        Platform::MacOs,
    );
    assert_eq!(
        body(&reserved(&planes, page(100, None)).await),
        json!({"choices":[
            {"id":"family", "label":"Family"},
            {"id":"work-icloud", "label":"Work (iCloud)"},
            {"id":"work-outlook", "label":"Work (Outlook)"}
        ]})
    );
}

#[tokio::test]
async fn calendar_get_preserves_the_pinned_item_shape() {
    let event = |id: &str, calendar: &str, start| {
        Item::Event(Event {
            id: id.into(),
            calendar: calendar.into(),
            title: Some(format!("Fixture {id}")),
            start_ms: Some(start),
            end_ms: Some(start + 5),
            ..Default::default()
        })
    };
    let (planes, _) = setup(
        Data {
            zone: Some("America/New_York".into()),
            items: vec![
                event("outside-event", "outside", 1),
                event("event-b", "bound", 20),
                event("event-a", "bound", 10),
            ],
            ..Default::default()
        },
        Platform::MacOs,
    );
    let reply = reserved(
        &planes,
        call(Token::Calendar, "events.get", json!({"id":"event-a"})),
    )
    .await;
    assert_eq!(
        body(&reply),
        json!({"item":{
            "all_day":null, "calendar":"bound", "end_date":null, "end_ms":15, "id":"event-a",
            "location":null, "notes":null, "recurring":null, "start_date":null, "start_ms":10,
            "title":"Fixture event-a", "truncated":[]
        }})
    );
}
