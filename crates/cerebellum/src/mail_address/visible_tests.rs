use std::time::Instant;

use cerebellum_ability::items::Address;
use serde_json::json;

use super::{
    fake::{FakeMail, Message, Question},
    id::{MailId, MAX_ID_BYTES},
    page::{Direction, Entry, PageQuery},
    visible::{self, is_visible, ReadError, Visible},
    *,
};
use crate::test_support::HANG_GUARD;

const ADDRESS: &str = "billing@example.com";
const OTHER: &str = "other@example.com";

fn deadline() -> Instant {
    Instant::now() + HANG_GUARD
}

fn recipient(name: Option<&str>, address: &str) -> Address {
    Address {
        name: name.map(Into::into),
        address: address.into(),
    }
}

fn mail(number: u64, received_second: i64) -> Message {
    Message::new("account-a", number, received_second, ADDRESS)
}

fn facts(message: &mut Message) -> &mut InboxMail {
    &mut message.full.details.mail
}

fn mint(message: &Message) -> String {
    MailId::mint(message.key()).unwrap()
}

/// What a list reply does: find the matches on a page, then read their details.
async fn matches(worker: &MailWorker) -> Vec<MailKey> {
    let query = PageQuery {
        direction: Direction::NewestFirst,
        oldest_second: None,
        newest_second: None,
        after: None,
        limit: 100,
    };
    let page = worker.page(query, deadline()).await.unwrap();
    page.entries()
        .iter()
        .filter_map(|entry| match entry {
            Entry::Readable(mail) if is_visible(mail, ADDRESS) => Some(mail.key.clone()),
            _ => None,
        })
        .collect()
}

fn subjects(found: &[Option<Visible<Details>>]) -> Vec<Option<&str>> {
    found
        .iter()
        .map(|found| found.as_ref()?.mail.subject.as_deref())
        .collect()
}

/// The details of the mails that were found, in the order of the keys.
async fn details(
    worker: &MailWorker,
    address: &str,
    keys: &[MailKey],
    deadline: Instant,
) -> Result<Vec<super::Found<Visible<Details>>>, SourceError> {
    visible::details(worker.questions(None), address, keys, deadline)
        .await
        .map_err(ReadError::unguarded_source_error)
}

async fn read(
    worker: &MailWorker,
    address: &str,
    id: &str,
    deadline: Instant,
) -> Result<Visible<super::FullMail>, ReadError> {
    visible::read(worker.questions(None), address, id, deadline).await
}

async fn found_details(worker: &MailWorker, keys: &[MailKey]) -> Vec<Option<Visible<Details>>> {
    let found = details(worker, ADDRESS, keys, deadline()).await.unwrap();
    found.into_iter().map(Found::mail).collect()
}

async fn assert_not_found(worker: &MailWorker, id: &str, case: &str) {
    let error = read(worker, ADDRESS, id, deadline()).await.err();
    assert_eq!(error, Some(ReadError::NotFound), "{case}");
    assert_eq!(
        error.unwrap().reply(),
        json!({"outcome": "mail_not_found"}),
        "{case}"
    );
}

#[tokio::test]
async fn only_inbox_mail_with_the_address_in_to_or_cc_is_visible() {
    let to = mail(1, 90);
    let mut cc = Message::new("account-b", 2, 80, OTHER);
    // The last of more recipients than a reply can name, in another spelling.
    facts(&mut cc).cc = (0..300)
        .map(|n| recipient(None, &format!("reader-{n}@example.com")))
        .chain([recipient(None, "Billing@Example.COM")])
        .collect();

    let other = Message::new("account-a", 3, 70, OTHER);
    let mut junk = mail(4, 60);
    facts(&mut junk).junk = true;
    let mut archived = mail(5, 50);
    archived.inbox = false;
    let mut unreadable = mail(6, 40);
    unreadable.readable = false;
    let mut hidden = vec![other, junk, archived, unreadable];
    for (number, name, address) in [
        (7, Some(ADDRESS), OTHER),
        (8, None, "x-billing@example.com"),
        (9, None, "billing@example.com.evil.org"),
        (10, None, "billing+tag@example.com"),
    ] {
        let mut message = Message::new("account-a", number, 30, OTHER);
        facts(&mut message).to = vec![recipient(name, address)];
        hidden.push(message);
    }

    let mut messages = hidden.clone();
    messages.extend([to.clone(), cc.clone()]);
    let worker = MailWorker::start(FakeMail::new(messages)).unwrap();
    let keys = matches(&worker).await;
    let found = found_details(&worker, &keys).await;
    assert_eq!(
        subjects(&found),
        [Some("Fictional subject 1"), Some("Fictional subject 2")]
    );
    for visible in found.into_iter().flatten() {
        let one = read(&worker, ADDRESS, &visible.id, deadline())
            .await
            .unwrap();
        assert_eq!(one.id, visible.id);
        assert_eq!(one.mail.details.subject, visible.mail.subject);
    }
    // Knowing the exact name of a mail doesn't make it visible either.
    let keys: Vec<_> = hidden.iter().map(|m| m.key().clone()).collect();
    let found = found_details(&worker, &keys).await;
    assert_eq!(subjects(&found), vec![None; hidden.len()]);
    for message in &hidden {
        assert_not_found(&worker, &mint(message), &message.key().number.to_string()).await;
    }
}

#[tokio::test]
async fn a_mail_that_changes_between_finding_and_reading_is_left_out() {
    let [first, second, third, fourth] = [mail(1, 40), mail(2, 30), mail(3, 20), mail(4, 10)];
    let fake = FakeMail::new(vec![
        first.clone(),
        second.clone(),
        third.clone(),
        fourth.clone(),
    ]);
    let worker = MailWorker::start(fake.clone()).unwrap();
    let keys = matches(&worker).await;
    assert_eq!(keys.len(), 4);

    // Only the order changes.
    fake.replace(vec![
        third.clone(),
        first.clone(),
        fourth.clone(),
        second.clone(),
    ]);
    let found = found_details(&worker, &keys).await;
    assert_eq!(
        subjects(&found),
        [
            Some("Fictional subject 1"),
            Some("Fictional subject 2"),
            Some("Fictional subject 3"),
            Some("Fictional subject 4"),
        ]
    );

    let mut junk = first.clone();
    facts(&mut junk).junk = true;
    // Two newcomers the Fonso may see, so only the key tells that they are
    // other mails. The second even has the same received time.
    let mut newcomer = mail(2, 99);
    newcomer.full.details.subject = Some("Another mail".into());
    let mut twin = mail(3, 20);
    facts(&mut twin).key.message_id = Some("<twin@example.com>".into());
    twin.full.details.subject = Some("Another mail".into());
    fake.replace(vec![junk, newcomer, twin, fourth]);
    let found = found_details(&worker, &keys).await;
    assert_eq!(
        subjects(&found),
        [None, None, None, Some("Fictional subject 4")]
    );
}

#[tokio::test]
async fn an_earlier_id_finds_its_mail_under_a_new_number_or_nothing() {
    let original = mail(1, 10);
    let id = mint(&original);
    let mut renumbered = original.clone();
    facts(&mut renumbered).key.number = 7;
    let mut taken = mail(1, 50);
    taken.full.details.subject = Some("Another mail".into());
    let mut later_copy = renumbered.clone();
    facts(&mut later_copy).key.received_second = 11;
    let mut other_account = Message::new("account-b", 1, 10, ADDRESS);
    facts(&mut other_account).key.message_id = original.key().message_id.clone();

    let fake = FakeMail::new(vec![]);
    let worker = MailWorker::start(fake.clone()).unwrap();
    for others in [vec![], vec![taken.clone()]] {
        let mut messages = vec![renumbered.clone(), later_copy.clone()];
        messages.extend(others);
        fake.replace(messages);
        let found = read(&worker, ADDRESS, &id, deadline()).await.unwrap();
        assert!(found.mail.details.mail.key == *renumbered.key());
        assert_eq!(found.id, mint(&renumbered));
        assert_eq!(
            found.mail.details.subject.as_deref(),
            Some("Fictional subject 1")
        );
    }

    let mut second_copy = renumbered.clone();
    facts(&mut second_copy).key.number = 8;
    let mut junk = original.clone();
    facts(&mut junk).junk = true;
    let mut renumbered_junk = renumbered.clone();
    facts(&mut renumbered_junk).junk = true;
    let mut archived = original.clone();
    archived.inbox = false;
    let mut readdressed = original.clone();
    facts(&mut readdressed).to = vec![recipient(None, OTHER)];
    let mut unreadable = original.clone();
    unreadable.readable = false;
    for (case, messages) in [
        ("deleted", vec![]),
        ("number taken", vec![taken]),
        ("two copies", vec![renumbered, second_copy]),
        ("junk", vec![junk]),
        ("junk under a new number", vec![renumbered_junk]),
        ("archived", vec![archived]),
        ("for another address", vec![readdressed]),
        ("unreadable", vec![unreadable]),
    ] {
        let mut messages = messages;
        messages.extend([later_copy.clone(), other_account.clone()]);
        fake.replace(messages);
        assert_not_found(&worker, &id, case).await;
    }
    fake.replace(vec![original]);
    let made_up = mint(&mail(404, 10));
    let too_long = "A".repeat(MAX_ID_BYTES + 1);
    for made_up in [made_up.as_str(), "", "made up", "e30", &too_long] {
        assert_not_found(&worker, made_up, "made up").await;
    }
}

#[tokio::test]
async fn a_mail_without_a_usable_message_id_is_read_by_number_only() {
    let long = |end: &str| Some(format!("<{}{end}@example.com>", "x".repeat(2_000)));
    let fake = FakeMail::new(vec![]);
    let worker = MailWorker::start(fake.clone()).unwrap();
    for (message_id, another) in [
        (None, Some("<now-it-has-one@example.com>".into())),
        (long("a"), long("b")),
        (long("a"), None),
    ] {
        let mut original = mail(1, 10);
        facts(&mut original).key.message_id = message_id;
        fake.replace(vec![original.clone()]);
        let keys = matches(&worker).await;
        let found = found_details(&worker, &keys).await;
        let id = &found[0].as_ref().unwrap().id;
        assert!(id.len() <= MAX_ID_BYTES);
        let one = read(&worker, ADDRESS, id, deadline()).await.unwrap();
        assert_eq!(one.id, *id);
        assert_eq!(one.mail.body.as_deref(), Some("Fictional text."));

        let mut renumbered = original.clone();
        facts(&mut renumbered).key.number = 7;
        let mut later = original.clone();
        facts(&mut later).key.received_second = 11;
        let mut other = original.clone();
        facts(&mut other).key.message_id = another;
        for message in [renumbered, later, other] {
            fake.replace(vec![message]);
            let before = fake.questions().len();
            assert_not_found(&worker, id, "number and facts don't agree").await;
            // One question by number, and no search by Message-ID.
            assert_eq!(fake.questions()[before..], [Question::One]);
        }
    }
}

#[test]
fn an_id_keeps_the_longest_message_id_that_fits_and_never_exceeds_its_limit() {
    let mut message = mail(u64::MAX, i64::MIN);
    let key = &mut facts(&mut message).key;
    let mut searchable = Vec::new();
    for length in 1..=1_000 {
        key.message_id = Some("x".repeat(length));
        let id = MailId::mint(key).unwrap();
        assert!(id.len() <= MAX_ID_BYTES);
        let id = MailId::parse(&id).unwrap();
        assert!(id.is(key) && id.has_number(key));
        searchable.push(id.by_message_id().is_some());
    }
    let fits = searchable.iter().take_while(|text| **text).count();
    assert!((500..1_000).contains(&fits), "{fits}");
    assert!(searchable[fits..].iter().all(|text| !text));

    // Without room for the account there is no name for the mail at all.
    key.account = "a".repeat(MAX_ID_BYTES);
    assert!(MailId::mint(key).is_none());
    key.message_id = None;
    assert!(MailId::mint(key).is_none());
}

#[tokio::test]
async fn a_source_failure_is_not_reported_as_a_missing_mail() {
    let fake = FakeMail::new(vec![mail(1, 10)]);
    let worker = MailWorker::start(fake.clone()).unwrap();
    let id = mint(&mail(1, 10));
    let error = read(&worker, ADDRESS, &id, Instant::now()).await.err();
    assert_eq!(error, Some(ReadError::Source(SourceError::Deadline)));
    assert_eq!(error.unwrap().reply()["outcome"], "mail_unavailable");
    let keys = [mail(1, 10).key().clone()];
    let error = details(&worker, ADDRESS, &keys, Instant::now()).await.err();
    assert_eq!(error, Some(SourceError::Deadline));
}
