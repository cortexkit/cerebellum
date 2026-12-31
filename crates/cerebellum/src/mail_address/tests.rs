use std::time::{Duration, Instant};

use super::{
    fake::{FakeMail, Message, Question},
    page::{Direction, Entry, Progress},
    *,
};
use crate::test_support::HANG_GUARD;

const ADDRESS: &str = "chosen@example.com";

fn query(limit: usize) -> PageQuery {
    PageQuery {
        direction: Direction::OldestFirst,
        oldest_second: None,
        newest_second: None,
        after: None,
        limit,
    }
}

fn deadline() -> Instant {
    Instant::now() + HANG_GUARD
}

#[tokio::test]
async fn page_orders_across_accounts_and_continues_past_a_deleted_position() {
    let older = Message::new("account-a", 4, 9, ADDRESS);
    let a = Message::new("account-a", 1, 10, ADDRESS);
    let b = Message::new("account-b", 1, 10, "other@example.com");
    let newer = Message::new("account-a", 2, 11, ADDRESS);
    let mut same_time = [a, b];
    same_time.sort_by_key(Message::position);
    let [first, second] = same_time;
    assert_ne!(first.position(), second.position());
    let fake = FakeMail::new(vec![
        second.clone(),
        newer.clone(),
        older.clone(),
        first.clone(),
    ]);
    let worker = MailWorker::start(fake.clone()).unwrap();
    let bounded = PageQuery {
        oldest_second: Some(10),
        newest_second: Some(10),
        ..query(1)
    };
    let page = worker.page(bounded, deadline()).await.unwrap();
    assert_eq!(page.looked_at(), 1);
    assert_eq!(page.entries()[0].position(), Some(first.position()));
    assert_eq!(
        page.progress(1).unwrap(),
        Progress {
            end: false,
            position: Some(first.position())
        }
    );

    let reverse = worker
        .page(
            PageQuery {
                direction: Direction::NewestFirst,
                ..bounded
            },
            deadline(),
        )
        .await
        .unwrap();
    assert_eq!(reverse.entries()[0].position(), Some(second.position()));

    fake.replace(vec![second.clone(), newer, older]);
    let page = worker
        .page(
            PageQuery {
                after: Some(first.position()),
                ..bounded
            },
            deadline(),
        )
        .await
        .unwrap();
    assert_eq!(page.entries()[0].position(), Some(second.position()));
    // Both pages were full; only the second was exhausted.
    assert_eq!(
        page.progress(1).unwrap(),
        Progress {
            end: true,
            position: Some(second.position())
        }
    );
}

#[tokio::test]
async fn unreadable_page_counts_toward_the_scan_and_still_advances() {
    let begin = Message::new("account-a", 1, 10, ADDRESS).position();
    let mut first = Message::new("account-a", 2, 11, ADDRESS);
    let mut second = Message::new("account-b", 3, 12, ADDRESS);
    let third = Message::new("account-b", 4, 13, ADDRESS);
    first.readable = false;
    first.position_readable = false;
    second.readable = false;
    second.position_readable = false;
    let worker =
        MailWorker::start(FakeMail::new(vec![first, second.clone(), third.clone()])).unwrap();
    let query = PageQuery {
        after: Some(begin),
        ..query(2)
    };
    let page = worker.page(query, deadline()).await.unwrap();
    assert!(matches!(
        page.entries(),
        [Entry::Unreadable(None), Entry::Unreadable(None)]
    ));
    assert_eq!(page.looked_at(), 2);
    assert_eq!(
        page.progress(1).unwrap(),
        Progress {
            end: false,
            position: Some(begin)
        }
    );
    let progress = page.progress(2).unwrap();
    assert_eq!(
        progress,
        Progress {
            end: false,
            position: Some(second.position())
        }
    );
    let page = worker
        .page(
            PageQuery {
                after: progress.position,
                ..query
            },
            deadline(),
        )
        .await
        .unwrap();
    assert_eq!(page.entries()[0].position(), Some(third.position()));
    assert!(page.progress(1).unwrap().end);
}

#[test]
fn inside_an_exhausted_page_progress_is_only_through_the_processed_prefix() {
    let first = Message::new("account-a", 1, 10, ADDRESS);
    let last = Message::new("account-a", 3, 12, ADDRESS);
    let page = Page::new(
        query(3),
        vec![
            Entry::Readable(first.full.details.mail.clone()),
            Entry::Unreadable(None),
            Entry::Readable(last.full.details.mail.clone()),
        ],
        true,
        Some(last.position()),
    )
    .unwrap();
    assert_eq!(
        page.progress(0).unwrap(),
        Progress {
            end: false,
            position: None
        }
    );
    assert_eq!(
        page.progress(2).unwrap(),
        Progress {
            end: false,
            position: Some(first.position())
        }
    );
    assert_eq!(
        page.progress(3).unwrap(),
        Progress {
            end: true,
            position: Some(last.position())
        }
    );
    assert_eq!(page.progress(4), Err(SourceError::Internal));
}

#[test]
fn a_nonexhausted_page_requires_a_valid_continuation() {
    let start = Message::new("account-a", 1, 10, ADDRESS).position();
    let query = PageQuery {
        after: Some(start),
        ..query(1)
    };
    assert_eq!(
        Page::new(query, vec![Entry::Unreadable(None)], false, None).err(),
        Some(SourceError::Internal)
    );
    assert_eq!(
        Page::new(query, vec![Entry::Unreadable(None)], false, Some(start)).err(),
        Some(SourceError::Internal)
    );
    assert!(
        Page::new(query, vec![], true, None)
            .unwrap()
            .progress(0)
            .unwrap()
            .end
    );
}

#[tokio::test]
async fn whole_question_error_discards_earlier_accounts_and_uses_fixed_replies() {
    let fake = FakeMail::new(vec![
        Message::new("account-a", 1, 10, ADDRESS),
        Message::new("account-b", 1, 10, ADDRESS),
    ]);
    fake.fail_page_at("account-b", SourceError::OsStatus(-1712));
    let worker = MailWorker::start(fake.clone()).unwrap();
    let error = worker.page(query(10), deadline()).await.err().unwrap();
    assert_eq!(fake.page_accounts(), ["account-a", "account-b"]);
    assert_eq!(error, SourceError::OsStatus(-1712));
    for (error, reason) in [
        (SourceError::NotRunning, "not_running"),
        (SourceError::OsStatus(-1743), "not_permitted"),
        (SourceError::OsStatus(-1744), "not_permitted"),
        (SourceError::OsStatus(-1712), "timeout"),
        (SourceError::Deadline, "timeout"),
        (SourceError::Restarted, "timeout"),
    ] {
        let reply = error.reply();
        assert_eq!(reply["outcome"], "mail_unavailable");
        assert_eq!(reply["reason"], reason);
        assert_eq!(reply.as_object().unwrap().len(), 3, "{reply}");
        let message = reply["message"].as_str().unwrap();
        assert!(message.ends_with('.') && !message.contains('@'));
    }
    let restart = "Apple Mail doesn't answer programs any more until it's restarted. Ask the person to quit Apple Mail and open it again.";
    assert_eq!(
        SourceError::RestartNeeded.reply(),
        json!({"outcome": "mail_restart_needed", "message": restart})
    );
    for error in [SourceError::Internal, SourceError::OsStatus(-1)] {
        assert_eq!(error.reply(), json!({"outcome":"internal_error"}));
    }
}

#[tokio::test]
async fn details_and_one_return_the_fresh_facts_with_their_own_content() {
    let original = Message::new("account-a", 1, 10, ADDRESS);
    let mut missing_id = Message::new("account-b", 1, 10, ADDRESS);
    missing_id.full.details.mail.key.message_id = None;
    let fake = FakeMail::new(vec![original.clone(), missing_id.clone()]);
    let worker = MailWorker::start(fake.clone()).unwrap();

    let page = worker.page(query(10), deadline()).await.unwrap();
    assert!(page
        .entries()
        .iter()
        .any(|entry| matches!(entry, Entry::Readable(mail) if mail.key.message_id.is_none())));
    let other_spelling = "Chosen@Example.com";
    let mut replacement = Message::new("account-a", 1, 11, other_spelling);
    replacement.full.details.subject = Some("Replacement".into());
    let mut moved = original.clone();
    moved.inbox = false;
    fake.replace(vec![replacement.clone(), moved, missing_id.clone()]);

    let keys = vec![missing_id.key().clone(), original.key().clone()];
    let details = worker
        .questions(None)
        .details(keys, ADDRESS.into(), deadline())
        .await
        .unwrap();
    let details: Vec<_> = details.into_iter().map(|it| it.mail().unwrap()).collect();
    assert!(details[0].mail.key == *missing_id.key());
    let current = &details[1];
    assert!(current.mail.key == *replacement.key());
    assert_eq!(current.mail.to[0].address, other_spelling);
    assert_eq!(current.subject.as_deref(), Some("Replacement"));

    let key = original.key();
    let one = || {
        let lookup = Lookup::MessageId {
            account: key.account.clone(),
            message_id: key.message_id.clone().unwrap(),
            received_second: key.received_second,
        };
        worker
            .questions(None)
            .one(lookup, ADDRESS.into(), deadline())
    };
    assert!(one().await.unwrap().is_none());
    let mut renumbered = original.clone();
    renumbered.full.details.mail.key.number = 2;
    fake.replace(vec![replacement.clone(), renumbered.clone()]);
    let current = one().await.unwrap().unwrap();
    assert!(current.details.mail.key == *renumbered.key());
    assert_eq!(current.body.as_deref(), Some("Fictional text."));
    replacement.full.details.mail.key.received_second = 10;
    fake.replace(vec![replacement, renumbered]);
    assert!(one().await.unwrap().is_none());
}

#[tokio::test]
async fn a_running_timeout_does_not_release_the_worker_or_deliver_its_late_answer() {
    let fake = FakeMail::new(vec![]);
    let held = fake.hold_next(Question::Page);
    let worker = std::sync::Arc::new(MailWorker::start(fake.clone()).unwrap());
    let request_end = Instant::now() + Duration::from_secs(2);
    let pending = tokio::spawn({
        let worker = worker.clone();
        async move { worker.page(query(1), request_end).await }
    });
    let (thread, observed) = tokio::time::timeout(HANG_GUARD, held.started)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(thread, std::thread::current().id());
    assert_eq!(request_end, observed);
    assert_eq!(pending.await.unwrap().err(), Some(SourceError::Deadline));
    assert!(worker.try_state(deadline()).await.is_none());
    assert_eq!(
        worker
            .page(query(1), Instant::now() + Duration::from_millis(30))
            .await
            .err(),
        Some(SourceError::Deadline),
    );
    assert_eq!(fake.questions(), [Question::Page]);
    held.release.send(()).unwrap();
    assert_eq!(worker.state(deadline()).await.unwrap(), State::Ready);
    assert_eq!(fake.questions(), [Question::Page, Question::State]);
}

#[tokio::test]
async fn a_question_that_panics_ends_only_its_own_call() {
    let fake = FakeMail::new(vec![Message::new("account-a", 1, 10, ADDRESS)]);
    let worker = MailWorker::start(fake.clone()).unwrap();
    for round in 1..=2 {
        fake.panic_at_next(Question::Page);
        let error = worker.page(query(1), deadline()).await.err().unwrap();
        // Nothing of what the code worked on.
        assert_eq!(error.reply(), json!({"outcome": "internal_error"}));
        let page = worker.page(query(1), deadline()).await.unwrap();
        assert_eq!(page.looked_at(), 1);
        assert_eq!(fake.started_anew(), round);
    }
}
