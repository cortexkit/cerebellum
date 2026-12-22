//! The two reads against a fake Mail, without a permission or a route.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{
    fake::{FakeMail, Message, Question},
    reads::Request,
    visible::ReadError,
    *,
};

const ADDRESS: &str = "billing@example.com";

fn mail(number: u64, received_second: i64) -> Message {
    Message::new("account-a", number, received_second, ADDRESS)
}

fn list(limit: usize) -> Request {
    Request::List {
        cursor: None,
        limit,
    }
}

fn get(id: &Value) -> Request {
    Request::Get {
        id: id.as_str().unwrap().into(),
    }
}

async fn run(worker: &MailWorker, request: Request) -> Result<Value, ReadError> {
    request.run(worker, ADDRESS, None).await
}

fn dates(reply: &Value) -> Vec<i64> {
    reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["date_ms"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn a_list_has_the_newest_readable_mail_for_the_address_and_counts_no_other() {
    let mut unreadable = mail(3, 30);
    unreadable.readable = false;
    let other = Message::new("account-a", 4, 40, "other@example.com");
    let worker = MailWorker::start(FakeMail::new(vec![
        mail(1, 10),
        mail(2, 20),
        unreadable,
        other,
        mail(5, 50),
    ]))
    .unwrap();

    let reply = run(&worker, list(50)).await.unwrap();
    assert_eq!(dates(&reply), [50_000, 20_000, 10_000]);
    assert_eq!(reply.as_object().unwrap().len(), 1, "{reply}");
    let mut first = reply["items"][0].clone();
    assert!(first["id"].take().is_string());
    assert_eq!(
        first,
        json!({
            "id": null, "date_ms": 50_000,
            "from": {"name": null, "address": "sender@example.com"},
            "to": [{"name": null, "address": ADDRESS}], "cc": [],
            "subject": "Fictional subject 5", "read": false, "attachments": 0, "truncated": [],
        })
    );
    assert_eq!(
        dates(&run(&worker, list(2)).await.unwrap()),
        [50_000, 20_000]
    );
}

#[tokio::test]
async fn attachments_reach_both_replies_and_only_get_names_them() {
    let mut message = mail(1, 10);
    message.full.details.attachments = 257;
    message.full.attachment_names = (0..257).map(|n| format!("file-{n}.pdf")).collect();
    let worker = MailWorker::start(FakeMail::new(vec![message])).unwrap();

    let listed = run(&worker, list(50)).await.unwrap()["items"][0].take();
    assert_eq!(listed["attachments"], 257);
    assert_eq!(listed["truncated"], json!([]));
    assert!(listed.get("attachment_names").is_none());

    let item = run(&worker, get(&listed["id"])).await.unwrap()["item"].take();
    assert_eq!(item["attachments"], 257);
    assert_eq!(item["attachment_names"].as_array().unwrap().len(), 256);
    assert_eq!(item["truncated"], json!(["attachment_names"]));
    assert_eq!(item["body"], "Fictional text.");
    assert_eq!(item["body_state"], "ok");
}

#[tokio::test]
async fn a_gone_unreadable_or_made_up_mail_is_not_found() {
    let fake = FakeMail::new(vec![mail(1, 10)]);
    let worker = MailWorker::start(fake.clone()).unwrap();
    let id = run(&worker, list(50)).await.unwrap()["items"][0]["id"].take();
    assert!(run(&worker, get(&id)).await.is_ok());

    let mut unreadable = mail(1, 10);
    unreadable.readable = false;
    fake.replace(vec![unreadable]);
    assert_eq!(run(&worker, get(&id)).await, Err(ReadError::NotFound));
    fake.replace(vec![]);
    assert_eq!(run(&worker, get(&id)).await, Err(ReadError::NotFound));
    let made_up = json!("made-up");
    assert_eq!(run(&worker, get(&made_up)).await, Err(ReadError::NotFound));
}

#[tokio::test]
async fn a_closed_or_refused_mail_is_asked_for_nothing_but_its_state() {
    for (state, reason) in [
        (State::NotRunning, "not_running"),
        (State::Refused, "not_permitted"),
        (State::NotAskedYet, "not_permitted"),
    ] {
        for request in [list(50), get(&json!("made-up"))] {
            let fake = FakeMail::new(vec![mail(1, 10)]);
            fake.set_state(state);
            let worker = MailWorker::start(fake.clone()).unwrap();
            let reply = run(&worker, request).await.unwrap_err().reply();
            assert_eq!(reply["outcome"], "mail_unavailable");
            assert_eq!(reply["reason"], reason);
            assert_eq!(fake.questions(), [Question::State]);
        }
    }
}

#[tokio::test]
async fn one_failing_account_fails_the_list() {
    let fake = FakeMail::new(vec![mail(1, 10), Message::new("account-b", 2, 20, ADDRESS)]);
    fake.fail_page_at("account-b", SourceError::OsStatus(-1712));
    let worker = MailWorker::start(fake.clone()).unwrap();
    let error = run(&worker, list(50)).await.unwrap_err();
    assert_eq!(fake.page_accounts(), ["account-a", "account-b"]);
    let reply = error.reply();
    assert_eq!(reply["reason"], "timeout");
    assert!(reply.get("items").is_none());
}

#[tokio::test]
async fn a_cursor_is_refused_before_mail_is_asked() {
    let fake = FakeMail::new(vec![mail(1, 10)]);
    let worker = MailWorker::start(fake.clone()).unwrap();
    let request = Request::List {
        cursor: Some("cursor".into()),
        limit: 50,
    };
    let error = run(&worker, request).await.unwrap_err();
    assert_eq!(
        error.reply(),
        json!({"outcome": "ability_args_invalid", "message": "the ability arguments are invalid"})
    );
    assert!(fake.questions().is_empty());
}

#[tokio::test]
async fn a_call_leaves_time_to_reply_before_it_ends() {
    let fake = FakeMail::new(vec![mail(1, 10)]);
    let worker = MailWorker::start(fake.clone()).unwrap();
    let call_end = Instant::now() + Duration::from_millis(400);
    let error = list(50)
        .run(&worker, ADDRESS, Some(call_end))
        .await
        .unwrap_err();
    assert_eq!(error, ReadError::Source(SourceError::Deadline));
    assert!(
        fake.questions().is_empty(),
        "no time is left for a question"
    );
}
