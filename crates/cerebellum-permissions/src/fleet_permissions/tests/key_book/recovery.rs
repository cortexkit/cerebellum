//! A recovery notice arriving on the ordinary key watch, with real saved rows.

use super::*;

const HOLD: &str = "hold-one";

fn say(desk: &Desk, member: &str, hold: Option<&str>) {
    desk.devices.say(|book| {
        book["membership"] = json!(member);
        if let Some(hold) = hold {
            book["hold"] = json!(hold);
        }
    });
}

async fn granted() -> Desk {
    let desk = Desk::new();
    say(&desk, "member", None);
    desk.caught_up().await;
    desk.deliver(&website(1)).await.unwrap();
    desk.deliver(&email(2)).await.unwrap();
    desk.outbox(false).await;
    assert_eq!(counts(&desk).await, (true, 1));
    desk
}

async fn counts(desk: &Desk) -> (bool, usize) {
    (desk.allows(SITE, COMPOSE), emails(desk).await)
}

fn acks(desk: &Desk) -> Vec<Value> {
    desk.devices
        .calls_of(carrier::RESYNC)
        .into_iter()
        .filter(|params| params.get("hold").is_some())
        .collect()
}

async fn caught_up(desk: &Desk, name: &str) {
    desk.grants
        .shared_caught_up(1, Some(FLEET), Some(name))
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn only_a_question_after_the_hold_can_restore_the_two_permissions() {
    for member in ["member", "another-membership"] {
        let mut desk = granted().await;
        let old = desk.devices.last_question().unwrap();
        let before = std::fs::read(desk.mark()).unwrap();
        say(&desk, member, Some(HOLD));
        desk.hear().await;
        assert_eq!(counts(&desk).await, (false, 0));
        assert_ne!(before, std::fs::read(desk.mark()).unwrap());
        desk.outbox(false).await;
        let sent = acks(&desk);
        assert_eq!(sent.len(), 1);
        let name = sent[0]["request"].as_str().unwrap();
        assert_ne!(name, old);
        assert_eq!(sent[0], json!({"hold": HOLD, "request": name}));
        for stale in [old.as_str(), name] {
            caught_up(&desk, stale).await;
            assert_eq!(counts(&desk).await, (false, 0));
        }
        desk.restart();
        assert_eq!(counts(&desk).await, (false, 0));
        desk.outbox(false).await;
        assert_eq!(acks(&desk).len(), 2);
        assert_eq!(counts(&desk).await, (false, 0));
        say(&desk, member, None);
        desk.outbox(false).await;
        let fresh = desk.devices.last_question().unwrap();
        assert_ne!(fresh, name);
        caught_up(&desk, name).await;
        assert_eq!(counts(&desk).await, (false, 0));
        caught_up(&desk, &fresh).await;
        assert_eq!(counts(&desk).await, (true, 1));
    }
}

#[tokio::test(start_paused = true)]
async fn returning_to_an_older_book_does_not_by_itself_end_a_saved_pause() {
    let mut desk = Desk::new();
    let original = recorded()
        .into_iter()
        .find(|case| case["name"] == "before_the_removal")
        .unwrap()["reply"]
        .clone();
    assert!(original.get("hold").is_none());
    assert!(original["membership"].is_string());
    desk.devices.book.send_replace(Some(original.clone()));
    let phone = SigningKey::from_slice(&[42; 32]).unwrap();
    for (number, row) in [
        (1, site(CEDAR, EXAMPLE, "browse")),
        (2, signed_mail::sending(CEDAR, "ada@work.example", "anyone")),
    ] {
        let mut permission = Permission::new(number, vec![row]);
        permission.fleet_id = GROUP.into();
        desk.deliver(&permission.sign_with(&phone)).await.unwrap();
    }
    desk.outbox(false).await;
    desk.answered(GROUP).await;
    assert_eq!(counts(&desk).await, (true, 1));
    let before = desk.devices.last_question().unwrap();

    let mut held = original.clone();
    held["hold"] = json!(HOLD);
    desk.devices.book.send_replace(Some(held));
    desk.outbox(false).await;
    let notices = acks(&desk);
    assert_eq!(notices.len(), 1);
    let during = notices[0]["request"].as_str().unwrap();
    assert_eq!(counts(&desk).await, (false, 0));

    // Go back to the exact earlier book, including its unchanged membership.
    // Neither that book nor a delayed answer proves all removals have arrived.
    desk.devices.go_silent();
    desk.restart();
    desk.devices.book.send_replace(Some(original));
    desk.outbox(false).await;
    assert_eq!(counts(&desk).await, (false, 0));
    assert_eq!(acks(&desk), notices);
    let after = desk.devices.last_question().unwrap();
    for stale in [before.as_str(), during] {
        assert_ne!(after, stale);
        desk.grants
            .shared_caught_up(1, Some(GROUP), Some(stale))
            .await
            .unwrap();
        assert_eq!(counts(&desk).await, (false, 0));
    }
    desk.answered(GROUP).await;
    assert_eq!(counts(&desk).await, (true, 1));
    assert_eq!(acks(&desk), notices);
}

#[tokio::test(start_paused = true)]
async fn old_permissions_do_not_count_before_the_first_authoritative_book() {
    let mut desk = granted().await;
    desk.restart();
    assert_eq!(counts(&desk).await, (false, 0));
    desk.devices.say(|book| {
        book.as_object_mut().unwrap().remove("fleet_id");
    });
    desk.hear().await;
    assert_eq!(counts(&desk).await, (false, 0));
    say(&desk, "member", None);
    desk.hear().await;
    assert_eq!(counts(&desk).await, (true, 1));
}

#[tokio::test(start_paused = true)]
async fn an_empty_store_acknowledges_after_saving_and_again_on_each_watch() {
    let desk = Desk::new();
    desk.devices.say(|book| {
        book.as_object_mut().unwrap().remove("fleet_id");
        book["hold"] = json!(HOLD);
    });
    desk.outbox(false).await;
    assert!(acks(&desk).is_empty());
    say(&desk, "member", Some(HOLD));
    desk.devices.takes.store(false, Ordering::SeqCst);
    desk.outbox(false).await;
    assert!(desk.file().is_file() && desk.mark().is_file());
    assert_eq!(acks(&desk).len(), 1);
    desk.devices.takes.store(true, Ordering::SeqCst);
    desk.outbox(false).await;
    desk.outbox(false).await;
    let sent = acks(&desk);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
    desk.devices.go_silent();
    desk.outbox(false).await;
    assert_eq!(acks(&desk).len(), 2);
    say(&desk, "member", Some(HOLD));
    desk.outbox(false).await;
    let reopened = acks(&desk);
    assert_eq!(reopened.len(), 3);
    assert_ne!(reopened[2]["request"], sent[0]["request"]);
    say(&desk, "member", Some("second"));
    desk.outbox(false).await;
    let changed = acks(&desk);
    assert_eq!(changed.len(), 4);
    assert_eq!(changed[3]["hold"], "second");
    assert_ne!(changed[3]["request"], reopened[2]["request"]);
}

#[tokio::test(start_paused = true)]
async fn only_an_empty_reply_confirms_the_hold_and_never_resumes_access() {
    let desk = granted().await;
    say(&desk, "member", Some(HOLD));
    for (i, reply) in [
        json!({"code": "fed_not_ready"}),
        json!({"code": "fed_not_authorized"}),
        json!({"queued": true}),
        json!({"result": {}}),
        Value::Null,
        json!({}),
    ]
    .into_iter()
    .enumerate()
    {
        *desk.devices.resync.lock().unwrap() = reply;
        desk.outbox(false).await;
        let sent = acks(&desk);
        assert_eq!(sent.len(), i + 1);
        assert_eq!(sent[i], sent[0]);
        assert_eq!(counts(&desk).await, (false, 0));
    }
    desk.outbox(false).await;
    assert_eq!(acks(&desk).len(), 6);
    assert_eq!(counts(&desk).await, (false, 0));
}

#[tokio::test(start_paused = true)]
async fn a_failed_save_or_mark_cannot_acknowledge_the_hold_or_keep_access() {
    for mark in [false, true] {
        let desk = granted().await;
        let path = if mark { desk.mark() } else { desk.file() };
        let unblock = durable::block(&path);
        say(&desk, "member", Some(HOLD));
        desk.outbox(false).await;
        assert_eq!(counts(&desk).await, (false, 0));
        assert!(acks(&desk).is_empty());
        unblock();
        desk.outbox(true).await;
        assert_eq!(acks(&desk).len(), 1);
        assert_eq!(counts(&desk).await, (false, 0));
    }
}

#[tokio::test(start_paused = true)]
async fn taken_over_local_removals_are_repeated_until_the_signed_record_arrives() {
    let desk = granted().await;
    let (removed, signed) = desk.remove_everywhere(1, &row_key(CEDAR, EXAMPLE)).await;
    assert!(removed);
    let sent = || desk.devices.calls_of(carrier::SIGN_REMOVAL);
    let original = sent();
    assert_eq!(original.len(), 1);
    desk.outbox(false).await;
    assert_eq!(sent(), original);
    say(&desk, "member", Some(HOLD));
    desk.outbox(false).await;
    desk.outbox(true).await;
    assert_eq!(sent(), vec![original[0].clone(); 3]);
    desk.deliver(&signed).await.unwrap();
    desk.outbox(true).await;
    assert_eq!(sent().len(), 3);
    assert_eq!(counts(&desk).await, (false, 0));
}
