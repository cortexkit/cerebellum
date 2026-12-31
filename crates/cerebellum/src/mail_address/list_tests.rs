//! Following `messages.list` through a fake Mail.

use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use cerebellum_ability::page::MAX_PAGE_BYTES;
use serde_json::{json, Value};

use super::{
    cursor::GrantDigest,
    fake::{FakeMail, Message, Question},
    reads::{Limits, Reader, Request},
    visible::ReadError,
    *,
};

const ADDRESS: &str = "billing@example.com";
const OTHER: &str = "other@example.com";

struct Inbox {
    mail: FakeMail,
    worker: MailWorker,
    limits: Limits,
    grant: GrantDigest,
    call_end: Option<Instant>,
}

fn grant() -> GrantDigest {
    GrantDigest::new("lin", ADDRESS, 1)
}

fn message(number: u64, received_second: i64, address: &str) -> Message {
    Message::new("account-a", number, received_second, address)
}

/// One mail for each second, the first at second 1.
fn inbox_of(addresses: impl IntoIterator<Item = &'static str>) -> Vec<Message> {
    (1..)
        .zip(addresses)
        .map(|(second, address)| message(second as u64, second, address))
        .collect()
}

fn dates(reply: &Value) -> Vec<i64> {
    reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["date_ms"].as_i64().unwrap() / 1000)
        .collect()
}

fn subjects(replies: &[Value]) -> Vec<String> {
    replies
        .iter()
        .flat_map(|reply| reply["items"].as_array().unwrap())
        .map(|item| item["subject"].as_str().unwrap().to_owned())
        .collect()
}

async fn started<T>(question: tokio::sync::oneshot::Receiver<T>) {
    let started = tokio::time::timeout(crate::test_support::HANG_GUARD, question).await;
    assert!(matches!(started, Ok(Ok(_))), "the question must be asked");
}

impl Inbox {
    fn new(messages: Vec<Message>, page: usize, scan: usize) -> Self {
        let mail = FakeMail::new(messages);
        Self {
            worker: MailWorker::start(mail.clone()).unwrap(),
            mail,
            limits: Limits {
                page,
                scan,
                ..Limits::default()
            },
            grant: grant(),
            call_end: None,
        }
    }

    async fn try_list(&self, limit: usize, cursor: &Value) -> Result<Value, ReadError> {
        let request = Request::List {
            cursor: cursor.as_str().map(str::to_owned),
            limit,
        };
        request
            .run(&Reader {
                worker: &self.worker,
                guard: None,
                address: ADDRESS,
                grant: self.grant.clone(),
                call_end: self.call_end,
                limits: self.limits,
            })
            .await
    }

    /// The list from its start, or behind an earlier reply.
    async fn list(&self, limit: usize, earlier: Option<&Value>) -> Value {
        let cursor = earlier.map_or(Value::Null, |reply| {
            assert!(reply["next_cursor"].is_string(), "{reply}");
            reply["next_cursor"].clone()
        });
        self.try_list(limit, &cursor).await.unwrap()
    }

    /// Follows `next_cursor` until a reply has none.
    async fn walk(&self, limit: usize) -> Vec<Value> {
        let mut replies = vec![self.list(limit, None).await];
        while replies.last().unwrap().get("next_cursor").is_some() {
            assert!(replies.len() < 100, "the list doesn't end");
            replies.push(self.list(limit, replies.last()).await);
        }
        replies
    }
}

#[tokio::test]
async fn one_source_page_with_sixty_matches_fills_three_replies() {
    let inbox = Inbox::new(inbox_of([ADDRESS; 60]), 100, 1_000);
    let replies = inbox.walk(20).await;
    let replies: Vec<_> = replies.iter().map(dates).collect();
    let newest_first: Vec<_> = (1..=60).rev().collect();
    assert_eq!(replies, newest_first.chunks(20).collect::<Vec<_>>());
}

#[tokio::test]
async fn a_full_reply_has_a_cursor_only_if_another_match_or_unseen_mail_follows() {
    let exact = Inbox::new(inbox_of([ADDRESS; 20]), 100, 1_000);
    let reply = exact.list(20, None).await;
    assert_eq!(dates(&reply).len(), 20);
    assert!(reply.get("next_cursor").is_none());

    // Older mail for others follows, also on further pages of the source.
    let others = || [OTHER; 30].into_iter().chain([ADDRESS; 20]);
    let followed = Inbox::new(inbox_of(others()), 7, 1_000);
    let reply = followed.list(20, None).await;
    assert_eq!(dates(&reply), (31..=50).rev().collect::<Vec<_>>());
    assert!(reply.get("next_cursor").is_none());

    // The match that didn't fit is the first mail of a new source page.
    let boundary = Inbox::new(inbox_of([ADDRESS; 21]), 20, 1_000);
    let replies = boundary.walk(20).await;
    assert_eq!(replies.len(), 2);
    assert_eq!(dates(&replies[1]), [1]);
}

#[tokio::test]
async fn matches_behind_and_between_more_other_mail_than_the_scan_limit_come_once() {
    let mut addresses = vec![OTHER; 60];
    for place in [0, 20, 21, 45] {
        addresses[place] = ADDRESS;
    }
    for page in [1, 4, 10, 100] {
        let inbox = Inbox::new(inbox_of(addresses.clone()), page, 10);
        let replies = inbox.walk(20).await;
        assert_eq!(
            replies.iter().flat_map(dates).collect::<Vec<_>>(),
            [46, 22, 21, 1],
            "source pages of {page}"
        );
        assert!(dates(&replies[0]).is_empty(), "short pages lead on");
        assert_eq!(replies.len(), 6, "each call looks at ten mails");
    }
}

#[tokio::test]
async fn an_inbox_that_ends_at_the_scan_limit_is_finished() {
    let exact = Inbox::new(inbox_of([OTHER; 10]), 4, 10);
    assert_eq!(exact.list(20, None).await, json!({"items": []}));
    let more = Inbox::new(inbox_of([OTHER; 11]), 4, 10);
    let reply = more.list(20, None).await;
    assert_eq!(reply["items"], json!([]));
    assert_eq!(
        more.list(20, Some(&reply)).await,
        json!({"items": []}),
        "the one mail left"
    );
}

#[tokio::test]
async fn pages_of_unreadable_mail_without_positions_lead_on_to_a_match() {
    let mut messages = inbox_of([ADDRESS; 9]);
    for message in &mut messages[1..] {
        message.readable = false;
        message.position_readable = false;
    }
    // Eight unreadable mails in front of the match, four on a page.
    for (scan, replies) in [(9, 1), (8, 2), (4, 3)] {
        let inbox = Inbox::new(messages.clone(), 4, scan);
        let walked = inbox.walk(20).await;
        assert_eq!(walked.iter().flat_map(dates).collect::<Vec<_>>(), [1]);
        assert_eq!(walked.len(), replies, "scan limit {scan}");
    }
}

#[tokio::test]
async fn a_stop_behind_unreadable_mail_in_a_page_repeats_and_skips_nothing() {
    // Newest first: a match, an unreadable mail, a match, and the same again.
    let mut messages = inbox_of([ADDRESS; 6]);
    for place in [1, 4] {
        messages[place].readable = false;
        messages[place].position_readable = false;
    }
    for page in 1..=7 {
        let inbox = Inbox::new(messages.clone(), page, 100);
        let replies = inbox.walk(1).await;
        assert_eq!(
            replies.iter().map(dates).collect::<Vec<_>>(),
            [[6], [4], [3], [1]],
            "source pages of {page}"
        );
    }
}

#[tokio::test]
async fn mail_of_the_largest_size_shortens_replies_but_loses_none() {
    let long = |text: &str| text.repeat(20_000);
    let entry = Address {
        name: Some(long("n")),
        address: long("a"),
    };
    // Each question copies the whole inbox. Texts as long as the sender's in all
    // of these lists would come to a gigabyte, too much for a small computer.
    let listed = Address {
        name: Some("n".repeat(2_000)),
        address: "a".repeat(2_000),
    };
    let mut messages = inbox_of([ADDRESS; 50]);
    for message in &mut messages {
        let mail = &mut message.full.details;
        mail.mail.key.message_id = Some("m".repeat(600));
        mail.from = Some(entry.clone());
        // The reply cuts the list in front of the chosen address.
        let chosen = std::mem::replace(&mut mail.mail.to, vec![listed.clone(); 256]);
        mail.mail.to.extend(chosen);
        mail.mail.cc = vec![listed.clone(); 257];
        mail.subject = Some(long("\n"));
    }
    let mut inbox = Inbox::new(messages, 100, 1_000);
    // Copying so much text can take a busy computer longer than a question may.
    inbox.limits.question = crate::test_support::HANG_GUARD;
    let replies = inbox.walk(50).await;
    assert_eq!(
        replies.iter().flat_map(dates).collect::<Vec<_>>(),
        (1..=50).rev().collect::<Vec<_>>()
    );
    let size = |value: &Value| serde_json::to_vec(value).unwrap().len();
    for (place, reply) in replies.iter().enumerate() {
        let items = &reply["items"];
        assert!(size(items) <= MAX_PAGE_BYTES);
        let next = replies.get(place + 1).map(|reply| &reply["items"][0]);
        assert!(
            next.is_none_or(|next| size(items) + 1 + size(next) > MAX_PAGE_BYTES),
            "the next item would have fit"
        );
    }
}

#[tokio::test]
async fn mail_that_arrives_between_two_replies_repeats_and_skips_nothing() {
    // Four mails of one second, in list order. The first reply ends at `last`.
    let mut same_second: Vec<_> = (100..104).map(|n| message(n, 10, ADDRESS)).collect();
    same_second.sort_by_key(|message| std::cmp::Reverse(message.position()));
    let [in_front, first, last, behind] = <[Message; 4]>::try_from(same_second).ok().unwrap();
    let newest = message(1, 20, ADDRESS);
    let older = message(2, 5, ADDRESS);
    let before = vec![newest.clone(), first.clone(), last.clone(), older.clone()];
    let inbox = Inbox::new(before.clone(), 100, 1_000);
    let reply = inbox.list(3, None).await;
    assert_eq!(dates(&reply), [20, 10, 10]);

    let one_second_behind = message(3, 9, ADDRESS);
    let mut now = before;
    now.extend([
        message(4, 30, ADDRESS),
        in_front,
        behind.clone(),
        one_second_behind.clone(),
    ]);
    // The mail the cursor stands at can go away.
    now.retain(|message| message.key() != last.key());
    inbox.mail.replace(now);
    let mut replies = vec![reply];
    while replies.last().unwrap().get("next_cursor").is_some() {
        replies.push(inbox.list(1, replies.last()).await);
    }
    let expected: Vec<_> = [newest, first, last, behind, one_second_behind, older]
        .into_iter()
        .map(|message| message.full.details.subject.unwrap())
        .collect();
    assert_eq!(subjects(&replies), expected);
}

#[tokio::test]
async fn mail_that_goes_away_during_a_call_leaves_room_for_the_next_match() {
    let messages = inbox_of([ADDRESS; 5]);
    let inbox = Inbox::new(messages.clone(), 100, 1_000);
    let held = inbox.mail.hold_next(Question::Details);
    let (reply, ()) = tokio::join!(inbox.list(2, None), async {
        started(held.started).await;
        inbox.mail.replace(messages[..4].to_vec());
        held.release.send(()).unwrap();
    });
    assert_eq!(dates(&reply), [4, 3]);
    let rest = inbox.list(5, Some(&reply)).await;
    assert_eq!(dates(&rest), [2, 1]);
    assert!(rest.get("next_cursor").is_none());
}

#[tokio::test]
async fn a_call_short_of_time_answers_with_the_page_it_has() {
    let mut inbox = Inbox::new(inbox_of([ADDRESS; 5]), 2, 1_000);
    // Enough for one more question, but not for all that a page can take.
    inbox.call_end = Some(Instant::now() + Duration::from_secs(15));
    let reply = inbox.list(20, None).await;
    assert_eq!(dates(&reply), [5, 4]);
    assert_eq!(
        inbox.mail.questions(),
        [Question::State, Question::Page, Question::Details]
    );
    inbox.call_end = None;
    let rest = inbox.list(20, Some(&reply)).await;
    assert_eq!(dates(&rest), [3, 2, 1]);
    assert!(rest.get("next_cursor").is_none());
}

#[tokio::test]
async fn a_failure_on_a_later_page_keeps_what_the_call_found_before() {
    let inbox = Inbox::new(inbox_of([ADDRESS; 5]), 2, 1_000);
    let held = inbox.mail.hold_next(Question::Details);
    let (reply, ()) = tokio::join!(inbox.try_list(20, &Value::Null), async {
        started(held.started).await;
        let timeout = SourceError::OsStatus(-1712);
        inbox.mail.fail_page_at("account-a", timeout);
        held.release.send(()).unwrap();
    });
    let reply = reply.unwrap();
    assert_eq!(dates(&reply), [5, 4]);

    // Without progress the call fails, and its cursor stays good.
    let failed = inbox.try_list(20, &reply["next_cursor"]).await;
    let failed = failed.unwrap_err().reply();
    assert_eq!(failed["reason"], "timeout");
    assert!(failed.get("items").is_none() && failed.get("next_cursor").is_none());
    inbox.mail.fail_page_at("no-account", SourceError::Internal);
    let rest = inbox.list(20, Some(&reply)).await;
    assert_eq!(dates(&rest), [3, 2, 1]);
}

#[tokio::test]
async fn a_cursor_tells_nothing_about_the_mail_behind_it() {
    let inbox = Inbox::new(inbox_of([OTHER; 11]), 100, 10);
    let replies = [inbox.list(20, None).await, inbox.list(20, None).await];
    let [first, second] = replies.map(|reply| {
        assert_eq!(reply["items"], json!([]));
        reply["next_cursor"].as_str().unwrap().to_owned()
    });
    // The same place, but another text of only 16 random bytes each time.
    assert_ne!(first, second);
    assert_eq!(URL_SAFE_NO_PAD.decode(first).unwrap().len(), 16);
}

#[tokio::test]
async fn a_cursor_that_is_unknown_or_from_another_permission_is_refused() {
    let mut inbox = Inbox::new(inbox_of([ADDRESS; 3]), 100, 1_000);
    let good = inbox.list(1, None).await["next_cursor"].take();
    let asked = inbox.mail.questions();
    let refused = json!({
        "outcome": "ability_args_invalid", "message": "the ability arguments are invalid",
    });
    for unknown in [
        json!(""),
        json!("made up"),
        json!(format!("{}=", good.as_str().unwrap())),
        json!(URL_SAFE_NO_PAD.encode([0; 16])),
        json!("a".repeat(1_000_000)),
    ] {
        let error = inbox.try_list(1, &unknown).await.unwrap_err();
        assert_eq!(error.reply(), refused);
    }
    for other in [
        GrantDigest::new("ada", ADDRESS, 1),
        GrantDigest::new("lin", OTHER, 1),
        GrantDigest::new("lin", ADDRESS, 2),
    ] {
        inbox.grant = other;
        let error = inbox.try_list(1, &good).await.unwrap_err();
        assert_eq!(error.reply(), refused);
    }
    assert_eq!(inbox.mail.questions(), asked, "Mail isn't asked");

    // Another limit doesn't matter, but a restart of the service ends the list.
    inbox.grant = grant();
    let rest = inbox.try_list(50, &good).await.unwrap();
    assert_eq!(dates(&rest), [2, 1]);
    let restarted = Inbox::new(inbox_of([ADDRESS; 3]), 100, 1_000);
    let error = restarted.try_list(50, &good).await.unwrap_err();
    assert_eq!(error.reply(), refused);
}

#[tokio::test]
async fn mails_that_were_passed_over_are_counted_once_over_all_replies() {
    // Newest first: two passed over, a match, one passed over, two matches.
    let mut messages = inbox_of([ADDRESS; 6]);
    for place in [5, 4, 2] {
        messages[place].passed_over = true;
    }
    for (page, scan, in_the_first) in [(100, 1_000, 3), (1, 1_000, 3), (4, 4, 3), (2, 2, 2)] {
        let inbox = Inbox::new(messages.clone(), page, scan);
        let replies = inbox.walk(1).await;
        assert_eq!(
            replies.iter().flat_map(dates).collect::<Vec<_>>(),
            [4, 2, 1]
        );
        assert_eq!(skipped(&replies).iter().sum::<u64>(), 3, "{replies:?}");
        assert_eq!(replies[0]["skipped"], in_the_first);
    }
}

/// How many mails each reply says it passed over.
fn skipped(replies: &[Value]) -> Vec<u64> {
    let skipped = replies.iter().map(|reply| match reply.get("skipped") {
        Some(skipped) => skipped.as_u64().filter(|skipped| *skipped > 0).unwrap(),
        None => 0,
    });
    skipped.collect()
}

#[tokio::test]
async fn a_page_left_in_the_middle_counts_no_mail_behind_that_place() {
    // Newest first: two matches, and one passed over.
    let mut messages = inbox_of([ADDRESS; 3]);
    messages[0].passed_over = true;
    let inbox = Inbox::new(messages, 3, 1_000);
    let replies = inbox.walk(1).await;
    assert_eq!(replies.iter().flat_map(dates).collect::<Vec<_>>(), [3, 2]);
    assert_eq!(skipped(&replies), [0, 1]);
}

/// Mail can't tell its sender, for example. The mail is visible and in the inbox, so
/// it must not be missing without a word.
#[tokio::test]
async fn a_match_that_mail_cannot_tell_about_is_counted_once_and_one_that_is_gone_is_not() {
    let mut messages = inbox_of([ADDRESS; 4]);
    messages[1].details_unreadable = true;
    for limit in [1, 2, 50] {
        let inbox = Inbox::new(messages.clone(), 100, 1_000);
        let replies = inbox.walk(limit).await;
        let found: Vec<_> = replies.iter().flat_map(dates).collect();
        assert_eq!(found, [4, 3, 1]);
        assert_eq!(skipped(&replies).iter().sum::<u64>(), 1, "limit {limit}");
    }

    let inbox = Inbox::new(messages.clone(), 100, 1_000);
    let held = inbox.mail.hold_next(Question::Details);
    let (reply, ()) = tokio::join!(inbox.list(50, None), async {
        started(held.started).await;
        inbox.mail.replace(messages[2..].to_vec());
        held.release.send(()).unwrap();
    });
    assert_eq!(dates(&reply), [4, 3]);
    assert!(reply.get("skipped").is_none(), "{reply}");
}

/// Twenty matches are the usual page. If their details were one question, a Mail
/// that is a bit slow about each would never finish it.
#[tokio::test]
async fn details_are_asked_for_in_small_parts_and_a_failure_keeps_the_earlier_ones() {
    let mut inbox = Inbox::new(inbox_of([ADDRESS; 20]), 100, 1_000);
    assert_eq!(dates(&inbox.list(20, None).await).len(), 20);
    let details = [Question::Details; 4];
    let asked = [&[Question::State, Question::Page][..], &details].concat();
    assert_eq!(inbox.mail.questions(), asked);

    // The second part runs out of time.
    inbox.limits.question = Duration::from_millis(500);
    let first = inbox.mail.hold_next(Question::Details);
    let (reply, second) = tokio::join!(inbox.list(20, None), async {
        started(first.started).await;
        let second = inbox.mail.hold_next(Question::Details);
        first.release.send(()).unwrap();
        second
    });
    assert_eq!(dates(&reply), [20, 19, 18, 17, 16]);
    second.release.send(()).unwrap();
    inbox.limits.question = Limits::default().question;
    let rest = inbox.list(20, Some(&reply)).await;
    assert_eq!(dates(&rest), (1..=15).rev().collect::<Vec<_>>());
    assert!(rest.get("next_cursor").is_none());
}
