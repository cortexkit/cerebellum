//! The two reads against a fake Mail, without a permission or a route.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{
    cursor::GrantDigest,
    fake::{FakeMail, FakePermission, Message, Question},
    reads::{Limits, Reader, Request},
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

fn reader(worker: &MailWorker) -> Reader<'_> {
    Reader {
        worker,
        guard: None,
        address: ADDRESS,
        grant: GrantDigest::new("lin", ADDRESS, 1),
        call_end: None,
        limits: Limits::default(),
    }
}

async fn run(worker: &MailWorker, request: Request) -> Result<Value, ReadError> {
    request.run(&reader(worker)).await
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
async fn a_list_has_the_newest_readable_mail_for_the_address_and_counts_only_the_unreadable() {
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
    // The mail for another address isn't mentioned.
    assert_eq!(reply["skipped"], 1);
    assert_eq!(reply.as_object().unwrap().len(), 2, "{reply}");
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
async fn a_call_leaves_time_to_reply_before_it_ends() {
    let fake = FakeMail::new(vec![mail(1, 10)]);
    let worker = MailWorker::start(fake.clone()).unwrap();
    let call_end = Instant::now() + Duration::from_millis(400);
    let reader = Reader {
        call_end: Some(call_end),
        ..reader(&worker)
    };
    let error = list(50).run(&reader).await.unwrap_err();
    assert_eq!(error, ReadError::Source(SourceError::Deadline));
    assert!(
        fake.questions().is_empty(),
        "no time is left for a question"
    );
}

/// A Mail that macOS never asked about, and the answer to its question.
fn never_asked() -> (
    FakeMail,
    MailWorker,
    std::sync::Arc<FakePermission>,
    std::sync::mpsc::Sender<State>,
) {
    let fake = FakeMail::new(vec![mail(1, 10)]);
    fake.set_state(State::NotAskedYet);
    let (permission, answer) = FakePermission::new(&fake);
    let worker = MailWorker::start(fake.clone())
        .unwrap()
        .asking_with(permission.clone());
    (fake, worker, permission, answer)
}

#[tokio::test]
async fn a_read_makes_macos_ask_once_and_goes_on_after_yes() {
    let (_, worker, permission, answer) = never_asked();
    let answers = async {
        permission.wait_for_question(1).await;
        answer.send(State::Ready).unwrap();
    };
    let (list_reply, other, ()) = tokio::join!(
        run(&worker, list(50)),
        run(&worker, get(&json!("made-up"))),
        answers,
    );
    assert_eq!(dates(&list_reply.unwrap()), [10_000]);
    assert_eq!(other, Err(ReadError::NotFound));
    assert_eq!(permission.counts().1, 1, "both reads share one question");
    run(&worker, list(50)).await.unwrap();
    assert_eq!(permission.counts().1, 1);
}

#[tokio::test]
async fn after_no_a_read_is_not_permitted_and_nothing_asks_again() {
    let (fake, worker, permission, answer) = never_asked();
    answer.send(State::Refused).unwrap();
    for _ in 0..2 {
        let reply = run(&worker, list(50)).await.unwrap_err().reply();
        assert_eq!(reply["outcome"], "mail_unavailable");
        assert_eq!(reply["reason"], "not_permitted");
    }
    assert_eq!(permission.counts(), (1, 1));
    assert!(!fake.questions().contains(&Question::Page));

    // The person allowed it later in System Settings.
    fake.set_state(State::Ready);
    assert!(run(&worker, list(50)).await.is_ok());
}

#[tokio::test]
async fn a_read_waits_for_the_answer_only_as_long_as_its_call() {
    let (fake, worker, permission, answer) = never_asked();
    for _ in 0..2 {
        let reader = Reader {
            call_end: Some(Instant::now() + Duration::from_millis(900)),
            ..reader(&worker)
        };
        let error = list(50).run(&reader).await.unwrap_err();
        assert_eq!(error, ReadError::Source(SourceError::OsStatus(-1744)));
        assert_eq!(error.reply()["reason"], "not_permitted");
    }
    assert_eq!(
        permission.counts(),
        (1, 1),
        "the first question is still open"
    );
    // Neither a settings page nor an automation's check reads the permission
    // while macOS waits for the answer.
    let asked = fake.questions();
    let soon = Instant::now() + crate::test_support::HANG_GUARD;
    assert_eq!(worker.try_state(soon).await, Some(State::NotAskedYet));
    let check = reader(&worker)
        .check_state()
        .await
        .map_err(ReadError::unguarded_source_error);
    assert_eq!(check, Err(SourceError::OsStatus(-1744)));
    assert_eq!(fake.questions(), asked);

    answer.send(State::Ready).unwrap();
    assert!(run(&worker, list(50)).await.is_ok());
    assert_eq!(permission.counts().1, 1);
}

#[tokio::test]
async fn a_closed_mail_and_an_automations_check_never_make_macos_ask() {
    let (fake, worker, permission, _answer) = never_asked();
    let check = reader(&worker)
        .check_state()
        .await
        .map_err(ReadError::unguarded_source_error);
    assert_eq!(check, Err(SourceError::OsStatus(-1744)));
    fake.set_state(State::NotRunning);
    let reply = run(&worker, list(50)).await.unwrap_err().reply();
    assert_eq!(reply["reason"], "not_running");
    assert_eq!(permission.counts(), (0, 0));

    // Mail was closed between the read's own look and the question's.
    worker.ask_permission();
    assert!(worker.ask_permission_and_wait(None).await);
    assert_eq!(permission.counts().1, 0);
}
