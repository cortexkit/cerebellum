use super::{assert_calls, frame, Calls, Duration, TestStore, Timeline};
use crate::ability_helper::{
    for_tests::{choice, cut},
    Request,
};
use cerebellum_ability::{
    items::GroupKind,
    page::{ScopeChoice, MAX_PAGE_BYTES},
    Token,
};
use serde_json::{json, Value};
use std::sync::Arc;

#[tokio::test]
async fn an_account_longer_than_a_label_is_cut_so_the_choice_still_fits_a_page() {
    // An account only qualifies a label on the card, so the helper cuts it to
    // the label bound; one choice can no longer outgrow a whole page this way.
    let account = "\0".repeat(MAX_PAGE_BYTES / 6 + 1);
    let cut_account = cut(account.clone());
    let (replies, calls) = choice_replies(
        &[Request::Choices {
            token: Token::Calendar,
            key: "calendar".into(),
            limit: Some(1),
            cursor: None,
            saved: Vec::new(),
        }],
        Arc::from([choice("a", "Work", Some(account))]),
    )
    .await;
    assert_eq!(
        replies,
        [json!({"type":"result", "value": {"choices": [
            {"id":"a", "label":"Work", "account": cut_account}
        ]}})]
    );
    assert_calls(&calls, &["factory", "choices"]);
}

fn contacts_choices(key: &str, limit: Option<usize>, cursor: Option<String>) -> Request {
    Request::Choices {
        token: Token::Contacts,
        key: key.into(),
        limit,
        cursor,
        saved: Vec::new(),
    }
}

async fn choice_replies(requests: &[Request], choices: Arc<[ScopeChoice]>) -> (Vec<Value>, Calls) {
    let mut reads = Vec::new();
    for request in requests {
        reads.push((Duration::ZERO, frame(request).await));
    }
    let timeline = Timeline::new(reads, vec![]);
    let calls = timeline.serve(TestStore {
        choices,
        ..Default::default()
    });
    let replies = timeline
        .replies()
        .await
        .into_iter()
        .skip(1)
        .map(|(_, reply)| reply)
        .collect();
    (replies, calls)
}

#[tokio::test]
async fn choices_default_to_one_hundred_and_continue_with_a_changed_limit() {
    let choices: Arc<[ScopeChoice]> = (0..101)
        .rev()
        .map(|n| ScopeChoice {
            kind: Some(GroupKind::Group),
            ..choice(format!("g:{n:03}"), "Group", (n == 0).then(String::new))
        })
        .collect();
    let (replies, _) =
        choice_replies(&[contacts_choices("group", None, None)], choices.clone()).await;
    let first = &replies[0]["value"];
    let page = first["choices"].as_array().unwrap();
    assert_eq!(page.len(), 100);
    assert_eq!(
        page[0],
        json!({"id":"g:000", "label":"Group", "kind":"group", "account":""})
    );
    assert_eq!(
        page[99],
        json!({"id":"g:099", "label":"Group", "kind":"group"})
    );
    let next = first["next_cursor"].as_str().unwrap().to_owned();
    let (replies, _) =
        choice_replies(&[contacts_choices("group", Some(1), Some(next))], choices).await;
    assert_eq!(
        replies,
        [json!({"type":"result", "value": {"choices": [
            {"id":"g:100", "label":"Group", "kind":"group"}
        ]}})]
    );
}

#[tokio::test]
async fn invalid_choice_request_refuses_before_reading_the_store() {
    let (replies, calls) = choice_replies(
        &[
            contacts_choices("group", Some(0), None),
            contacts_choices("group", Some(201), None),
            contacts_choices("calendar", None, None),
            contacts_choices("group", None, Some("not-a-cursor".into())),
        ],
        Arc::from([]),
    )
    .await;
    assert_eq!(
        replies,
        vec![json!({"type":"error", "code":"ability_source_failed"}); 4]
    );
    assert_calls(&calls, &["factory"]);
}
