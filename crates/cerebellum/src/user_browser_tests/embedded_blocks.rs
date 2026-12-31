//! Embedded pages the extension stopped are named beside the call's own outcome.

use super::*;

/// Add the next scripted members to a guarded plan's reply.
pub(super) fn extend(state: &mut DoubleState, result: &mut Value) {
    let members = match state.guarded_reply.len() {
        0 => return,
        1 => state.guarded_reply[0].clone(),
        _ => state.guarded_reply.remove(0),
    };
    let fields = result.as_object_mut().unwrap();
    fields.extend(members.as_object().unwrap().clone());
}

const DENIED: &str = "https://accounts.google.com";

fn navigate_args(tab: &str) -> Value {
    json!({
        "browser":"user","action":"navigate","tab":tab,"url":"https://example.com/console",
        "intent":"open the page","severity":{"tier":1,"credential":false,"financial":false}
    })
}

fn sentence(sites: &str) -> String {
    format!("Parts of this page from {sites} weren't loaded, because those sites aren't approved. That's fine unless you need them.")
}

#[tokio::test]
async fn navigate_open_tab_and_click_finish_and_name_the_embedded_sites() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().top_level_only = true;
    read_tool_result_v1(&fixture);
    fixture.state.lock().unwrap().guarded_reply = vec![json!({"embedded_blocked":[DENIED]})];
    let (opened, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"open_tab","url":"https://example.com/start"}),
            "allow_30m",
        )
        .await;
    let tab = opened["structuredContent"]["tab"]
        .as_str()
        .unwrap_or_else(|| panic!("{opened}"))
        .to_owned();
    let (navigated, _) = fixture.call(1, navigate_args(&tab), "allow_30m").await;
    let (page, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let (clicked, _) = fixture
        .call(
            1,
            json!({
                "browser":"user","action":"click","tab":tab,
                "snapshot_id":page["structuredContent"]["snapshot_id"],
                "ref":reference(&page["structuredContent"],"Go"),"intent":"open the list",
                "severity":{"tier":2,"credential":false,"financial":false}
            }),
            "allow_30m",
        )
        .await;
    for (action, reply) in [
        ("open_tab", &opened),
        ("navigate", &navigated),
        ("click", &clicked),
    ] {
        let fields = &reply["structuredContent"];
        assert_eq!(fields["outcome"], "ok", "{action}: {reply}");
        assert_eq!(fields["embedded_blocked"], json!([DENIED]), "{action}");
        assert!(fields.get("embedded_blocked_more").is_none(), "{action}");
        assert!(
            content_text(reply).contains(&sentence(DENIED)),
            "{action}: {reply}"
        );
    }
    // A read has no guard and says nothing about it.
    assert!(page["structuredContent"].get("embedded_blocked").is_none());
}

#[tokio::test]
async fn the_sites_of_several_plans_are_named_once_and_the_rest_counted() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().top_level_only = true;
    let tab = fixture.claim(1).await;
    read_tool_result_v1(&fixture);
    let (page, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let sites: Vec<_> = (0..8)
        .map(|site| format!("https://ads{site}.example"))
        .collect();
    fixture.state.lock().unwrap().guarded_reply = vec![
        json!({"embedded_blocked":sites,"embedded_blocked_more":2}),
        json!({"embedded_blocked":[sites[0], DENIED]}),
        json!({}),
    ];
    let (clicked, _) = fixture
        .call(
            1,
            json!({
                "browser":"user","action":"click","tab":tab,
                "snapshot_id":page["structuredContent"]["snapshot_id"],
                "ref":reference(&page["structuredContent"],"Go"),"intent":"open the list",
                "severity":{"tier":2,"credential":false,"financial":false}
            }),
            "allow_30m",
        )
        .await;
    let fields = &clicked["structuredContent"];
    assert_eq!(fields["outcome"], "ok", "{clicked}");
    assert_eq!(fields["embedded_blocked"], json!(sites), "{clicked}");
    assert_eq!(fields["embedded_blocked_more"], 3, "{clicked}");
    let text = content_text(&clicked);
    assert!(
        text.contains(&sentence(&format!("{} and 3 more sites", sites.join(", ")))),
        "{text}"
    );
}

#[tokio::test]
async fn a_refused_call_names_no_embedded_site_and_no_address_passes_for_a_site() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.guarded_reply = vec![json!({"embedded_blocked":[DENIED]})];
        state.redirect = Some("https://ungranted.example/private".into());
    }
    let (refused, _) = fixture.call(1, navigate_args(&tab), "allow_30m").await;
    assert_eq!(
        refused["reason"], "landing_site_not_authorized",
        "{refused}"
    );
    assert!(!refused.to_string().contains(DENIED), "{refused}");
    {
        let mut state = fixture.state.lock().unwrap();
        state.redirect = None;
        state.guarded_reply = vec![json!({"embedded_blocked":["https://a.example/secret"]})];
    }
    let (malformed, _) = fixture.call(1, navigate_args(&tab), "allow_30m").await;
    assert_eq!(malformed["reason"], "protocol_error", "{malformed}");
    assert!(!malformed.to_string().contains("secret"), "{malformed}");
}
