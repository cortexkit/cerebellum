//! Counting new mail over many checks, against a fake Mail and a set clock.

use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

use super::{
    cursor::GrantDigest,
    fake::{FakeMail, Message, Question},
    notice::{check, NewMail},
    notice_cursor::{MailHash, Memory, Pass, MAX_SEEN},
    page::Position,
    reads::{Limits, Reader},
    *,
};

mod clock_and_limits;

const ADDRESS: &str = "billing@example.com";
const OTHER: &str = "other@example.com";
const HOUR: i64 = 60 * 60;
/// When the first check of each test begins, unless the test says otherwise.
const START: i64 = 1_700_000_000;

/// One automation's cursor and the Mail it asks about.
struct Checks {
    mail: FakeMail,
    worker: MailWorker,
    limits: Limits,
    grant: GrantDigest,
    call_end: Option<Instant>,
    cursor: Option<String>,
}

fn grant() -> GrantDigest {
    GrantDigest::new("lin", ADDRESS, 1)
}

fn message(number: u64, received_second: i64) -> Message {
    Message::new("account-a", number, received_second, ADDRESS)
}

fn other(number: u64, received_second: i64) -> Message {
    Message::new("account-b", number, received_second, OTHER)
}

/// `count` mails, the first at `from` and each `step` seconds after the last.
fn mails(count: u64, from: i64, step: i64) -> Vec<Message> {
    (0..count)
        .map(|number| message(10_000 + number, from + number as i64 * step))
        .collect()
}

fn without_message_id(mut message: Message) -> Message {
    message.full.details.mail.key.message_id = None;
    message
}

impl Checks {
    fn new(messages: Vec<Message>, page: usize, scan: usize) -> Self {
        let mail = FakeMail::new(messages);
        Self {
            worker: MailWorker::start(mail.clone()).unwrap(),
            mail,
            limits: Limits {
                page,
                scan,
                ..Limits::of_a_check()
            },
            grant: grant(),
            call_end: None,
            cursor: None,
        }
    }

    /// After a first check at `START` that found an empty inbox.
    async fn begun(page: usize, scan: usize) -> Self {
        let mut checks = Self::new(vec![], page, scan);
        assert_eq!(checks.check(START).await, (0, false));
        checks
    }

    async fn ask(&self, cursor: Option<&str>, at: i64) -> Result<NewMail, SourceError> {
        let reader = Reader {
            worker: &self.worker,
            guard: None,
            address: ADDRESS,
            grant: self.grant.clone(),
            call_end: self.call_end,
            limits: self.limits,
        };
        check(&reader, cursor, at)
            .await
            .map_err(super::visible::ReadError::unguarded_source_error)
    }

    /// The next check of an automation that keeps its cursor.
    async fn check(&mut self, at: i64) -> (u32, bool) {
        let new = self.ask(self.cursor.as_deref(), at).await.unwrap();
        assert!(!new.reset);
        assert_eq!(new.address, ADDRESS);
        assert!(new.cursor.len() <= 16 * 1024);
        self.cursor = Some(new.cursor);
        (new.count, new.more)
    }

    /// Checks until a pass ends. Returns the count of each check.
    async fn pass(&mut self, at: i64) -> Vec<u32> {
        let mut counts = vec![];
        loop {
            assert!(counts.len() < 200, "the pass doesn't end");
            let (count, more) = self.check(at).await;
            counts.push(count);
            if !more {
                return counts;
            }
        }
    }

    fn memory(&self) -> Memory {
        Memory::decode(&self.grant, self.cursor.as_ref().unwrap()).unwrap()
    }
}

#[tokio::test]
async fn new_mail_is_counted_once() {
    let mut checks = Checks::begun(25, 1_000).await;
    checks
        .mail
        .replace(vec![message(1, START + 1), message(2, START + 2)]);
    assert_eq!(checks.check(START + 10).await, (2, false));
    assert_eq!(checks.check(START + 10).await, (0, false));
    assert_eq!(checks.check(START + 300).await, (0, false));
}

/// The automation is told each time, because each time the mail may be a new one
/// for this address.
#[tokio::test]
async fn a_mail_that_is_passed_over_is_told_by_every_check_and_counted_once_it_is_read() {
    let mut checks = Checks::begun(25, 1_000).await;
    let mut slow = message(1, START + 1);
    slow.passed_over = true;
    let read = message(2, START + 2);
    checks.mail.replace(vec![slow, read.clone()]);
    for count in [1, 0] {
        let new = checks.ask(checks.cursor.as_deref(), START + 10).await;
        let new = new.unwrap();
        assert_eq!((new.count, new.more, new.skipped), (count, false, 1));
        assert_eq!(serde_json::to_value(&new).unwrap()["skipped"], 1);
        checks.cursor = Some(new.cursor);
    }
    checks.mail.replace(vec![message(1, START + 1), read]);
    let new = checks.ask(checks.cursor.as_deref(), START + 20).await;
    let new = new.unwrap();
    assert_eq!((new.count, new.more, new.skipped), (1, false, 0));
    let reply = serde_json::to_value(&new).unwrap();
    assert!(reply.get("skipped").is_none(), "{reply}");
}

#[tokio::test]
async fn a_check_that_stops_at_its_most_counts_no_passed_over_mail_behind_that_place() {
    let mut messages = mails(52, START + 1, 1);
    messages[51].passed_over = true;
    let mut checks = Checks::begun(100, 1_000).await;
    checks.mail.replace(messages);
    for expected in [(50, true, 0), (1, false, 1)] {
        let new = checks.ask(checks.cursor.as_deref(), START + 100).await;
        let new = new.unwrap();
        assert_eq!((new.count, new.more, new.skipped), expected);
        checks.cursor = Some(new.cursor);
    }
}

#[tokio::test]
async fn a_first_pass_over_several_checks_counts_nothing() {
    // The oldest lies at the floor, the next one behind it.
    let mut messages = mails(100, START - 48 * HOUR, 60);
    messages.push(message(1, START - 48 * HOUR - 1));
    for (page, scan, checks_needed) in [(25, 1_000, 1), (7, 30, 4), (25, 25, 4), (1, 20, 5)] {
        let mut checks = Checks::new(messages.clone(), page, scan);
        assert_eq!(checks.pass(START).await, vec![0; checks_needed]);
        assert_eq!(checks.memory().seen.len(), 100);
        assert_eq!(checks.pass(START + 1).await.iter().sum::<u32>(), 0);
    }
}

#[tokio::test]
async fn exactly_fifty_leave_nothing_more() {
    for page in [25, 50, 60] {
        let mut checks = Checks::begun(page, 1_000).await;
        // Mail for others behind the last match is looked at but adds nothing.
        let mut messages = mails(50, START + 1, 1);
        messages.extend((1..=30).map(|number| other(number, START + 100)));
        checks.mail.replace(messages);
        assert_eq!(checks.check(START + 200).await, (50, false));
    }
}

#[tokio::test]
async fn one_hundred_and_twenty_come_in_three_checks() {
    // Over three days, so that some are more than 48 hours older than the
    // newest. None is older than the floor of the first check.
    let messages = mails(120, START - 47 * HOUR, HOUR);
    let now = START + 73 * HOUR;
    for page in [25, 50, 120, 1_000] {
        let mut checks = Checks::begun(page, 1_000).await;
        checks.mail.replace(messages.clone());
        assert_eq!(checks.pass(now).await, [50, 50, 20], "pages of {page}");
        assert_eq!(checks.memory().floor, START - 48 * HOUR);
        assert_eq!(checks.memory().seen.len(), 120);
        assert_eq!(checks.pass(now).await, [0]);
        let memory = checks.memory();
        assert_eq!(memory.floor, START + (72 - 48) * HOUR);
        assert_eq!(memory.seen.len(), 49, "older mail is forgotten");
    }
}

#[tokio::test]
async fn a_pass_ends_at_the_second_in_which_it_began() {
    let bound = START + 100;
    let mut checks = Checks::begun(1, 2).await;
    let messages: Vec<_> = (97..=101)
        .map(|second| message(second, START + second as i64))
        .collect();
    checks.mail.replace(messages);
    assert_eq!(checks.check(bound).await, (2, true));
    let pass = checks.memory().pass.unwrap();
    assert_eq!((pass.first, pass.bound), (false, bound));
    // The clock goes on, but the pass keeps its bound.
    assert_eq!(checks.check(bound + 50).await, (1, false));
    assert_eq!(checks.pass(bound).await.iter().sum::<u32>(), 0);
    assert_eq!(checks.pass(bound + 1).await.iter().sum::<u32>(), 1);
    assert_eq!(checks.pass(bound + 2).await.iter().sum::<u32>(), 1);
}

#[tokio::test]
async fn a_first_pass_ends_while_more_mail_keeps_arriving_than_it_can_look_at() {
    let scan = 10;
    let many = 6 * scan as u64;
    let mut messages: Vec<_> = (0..many).map(|n| other(n, START - 1_000)).collect();
    let mut checks = Checks::new(messages.clone(), 5, scan);
    let mut now = START;
    let mut next = many;
    let mut arrive = |messages: &mut Vec<Message>, now: i64| {
        messages.extend((next..next + many).map(|n| other(n, now)));
        next += many;
    };
    let mut runs = 0;
    let mut first = true;
    while first {
        assert!(runs < 10, "the first pass doesn't end");
        runs += 1;
        for _ in 0..5 {
            let (count, more) = checks.check(now).await;
            assert_eq!(count, 0);
            first = first && more;
            if !more {
                break;
            }
        }
        if runs == 1 {
            messages.push(message(1, START + 1));
        }
        now += 300;
        arrive(&mut messages, now - 10);
        checks.mail.replace(messages.clone());
    }
    assert_eq!(runs, 2);
    assert_eq!(checks.pass(now).await.iter().sum::<u32>(), 1);
    assert_eq!(checks.pass(now).await.iter().sum::<u32>(), 0);
}

#[tokio::test]
async fn one_match_among_more_other_mail_than_the_scan_limit_is_counted_once() {
    for (page, scan) in [(4, 10), (10, 10), (25, 10), (3, 7)] {
        let mut checks = Checks::begun(page, scan).await;
        let mut messages: Vec<_> = (1..=61).map(|n| other(n, START + n as i64)).collect();
        messages[30] = message(1, START + 31);
        checks.mail.replace(messages);
        let counts = checks.pass(START + 100).await;
        assert_eq!(counts[0], 0, "a check without a match can lead on");
        assert_eq!(counts.iter().sum::<u32>(), 1, "{counts:?}");
        assert_eq!(counts.len(), 61_usize.div_ceil(scan));
        assert_eq!(checks.pass(START + 100).await.iter().sum::<u32>(), 0);
    }
}

#[tokio::test]
async fn an_inbox_that_ends_at_the_scan_limit_is_finished() {
    for (mail, counts) in [(10, vec![10]), (11, vec![10, 1])] {
        let mut checks = Checks::begun(4, 10).await;
        checks.mail.replace(mails(mail, START + 1, 1));
        assert_eq!(checks.pass(START + 100).await, counts);
    }
}

#[tokio::test]
async fn the_floor_follows_the_newest_mail_of_any_kind_and_never_goes_back() {
    let mut checks = Checks::begun(25, 1_000).await;
    let first_floor = START - 48 * HOUR;
    assert_eq!(checks.memory().floor, first_floor);
    let now = START + 100 * HOUR;
    let mine = message(1, START + HOUR);
    let mut unreadable = message(2, START + 60 * HOUR);
    unreadable.readable = false;
    // Let a pass finish at this time before driving the floor with newer mail.
    assert_eq!(checks.check(now).await, (0, false));
    for (newest, floor) in [
        (other(3, START + 50 * HOUR), START + 2 * HOUR),
        (unreadable.clone(), START + 12 * HOUR),
    ] {
        checks.mail.replace(vec![mine.clone(), newest]);
        checks.pass(now).await;
        let memory = checks.memory();
        assert_eq!(memory.floor, floor);
        assert!(memory.seen.is_empty(), "the match is older than the floor");
    }
    // An unreadable mail without a position of its own still moves the pass on.
    unreadable.position_readable = false;
    unreadable.full.details.mail.key.received_second = START + 61 * HOUR;
    checks.mail.replace(vec![unreadable]);
    checks.pass(now).await;
    assert_eq!(checks.memory().floor, START + 13 * HOUR);

    for left in [vec![], vec![message(4, START + 20 * HOUR)]] {
        checks.mail.replace(left);
        checks.pass(now).await;
        assert_eq!(checks.memory().floor, START + 13 * HOUR);
    }
}

#[tokio::test]
async fn a_gap_between_passes_does_not_close_the_window_for_late_mail() {
    let mut checks = Checks::begun(1, 1).await;
    let new = START + 70 * HOUR;
    let late = Message::new("account-b", 2, START + HOUR, ADDRESS);
    let first = message(1, new);
    checks.mail.replace(vec![first.clone(), other(1, new + 1)]);
    assert_eq!(checks.check(new + 2).await, (1, true));
    // The continuation happens much later, but it doesn't start a new pass.
    assert_eq!(checks.check(new + 3 * HOUR).await, (0, false));
    assert_eq!(checks.memory().previous_start, Some(new + 2));
    checks.mail.replace(vec![first, late]);
    assert_eq!(checks.pass(new + 3 * HOUR).await.iter().sum::<u32>(), 1);
    assert_eq!(checks.pass(new + 3 * HOUR).await.iter().sum::<u32>(), 0);
}

#[tokio::test]
async fn mail_that_arrives_behind_the_position_is_counted_by_the_next_pass() {
    let mut checks = Checks::begun(5, 10).await;
    let mut messages: Vec<_> = (1..=20).map(|n| other(n, START + n as i64)).collect();
    checks.mail.replace(messages.clone());
    let now = START + 100;
    assert_eq!(checks.check(now).await, (0, true));
    messages.push(message(1, START + 3));
    checks.mail.replace(messages);
    assert_eq!(checks.pass(now).await, [0]);
    assert_eq!(checks.pass(now).await.iter().sum::<u32>(), 1);
}

#[tokio::test]
async fn during_a_first_pass_only_mail_behind_its_position_is_new() {
    let mut messages: Vec<_> = (1..=20).map(|n| other(n, START - 100 + n as i64)).collect();
    let mut checks = Checks::new(messages.clone(), 5, 10);
    assert_eq!(checks.check(START).await, (0, true));
    let behind = message(1, START - 95);
    let in_front = message(2, START - 85);
    messages.extend([behind.clone(), in_front.clone()]);
    checks.mail.replace(messages);
    // The later checks still belong to the first pass.
    assert!(checks.memory().pass.unwrap().first);
    assert_eq!(checks.pass(START + 10).await.iter().sum::<u32>(), 0);
    let seen = |checks: &Checks, message: &Message| {
        let hash = MailHash::new(&grant(), &message.full.details.mail);
        checks.memory().seen.contains_key(&hash)
    };
    assert!(seen(&checks, &in_front) && !seen(&checks, &behind));
    assert_eq!(checks.pass(START + 10).await.iter().sum::<u32>(), 1);
    assert!(seen(&checks, &behind));
}

#[tokio::test]
async fn a_mail_moved_away_and_back_is_not_new() {
    for mail in [
        message(1, START + 1),
        without_message_id(message(1, START + 1)),
    ] {
        let mut checks = Checks::begun(25, 1_000).await;
        checks.mail.replace(vec![mail.clone()]);
        assert_eq!(checks.check(START + 10).await, (1, false));
        let mut moved = mail.clone();
        moved.inbox = false;
        checks.mail.replace(vec![moved]);
        assert_eq!(checks.check(START + 20).await, (0, false));
        let mut back = mail;
        back.full.details.mail.key.number = 77;
        checks.mail.replace(vec![back]);
        assert_eq!(checks.check(START + 30).await, (0, false));
    }
}

#[tokio::test]
async fn a_mail_that_leaves_junk_is_new_while_it_is_not_older_than_the_floor() {
    let floor = START - 48 * HOUR;
    for (received, count) in [(floor, 1), (floor - 1, 0)] {
        let mut mail = message(1, received);
        mail.full.details.mail.junk = true;
        let mut checks = Checks::new(vec![mail.clone()], 25, 1_000);
        assert_eq!(checks.check(START).await, (0, false));
        assert_eq!(checks.check(START + 10).await, (0, false));
        // Junk is no match, but it is the newest mail there is.
        assert_eq!(checks.memory().floor, floor);
        mail.full.details.mail.junk = false;
        checks.mail.replace(vec![mail]);
        // Nothing else arrived, so the floor waited.
        assert_eq!(checks.check(START + 100 * HOUR).await, (count, false));
        assert_eq!(checks.check(START + 101 * HOUR).await, (0, false));
    }
}

#[tokio::test]
async fn copies_of_a_mail_in_two_accounts_count_once() {
    let first = message(1, START);
    let mut copy = Message::new("account-b", 9, START + HOUR, ADDRESS);
    copy.full.details.mail.key.message_id = first.key().message_id.clone();
    for apart in [false, true] {
        let mut checks = Checks::begun(25, 1_000).await;
        if apart {
            checks.mail.replace(vec![first.clone()]);
            assert_eq!(checks.check(START + 10).await, (1, false));
        }
        let both = vec![first.clone(), copy.clone()];
        checks.mail.replace(both.clone());
        let expected = if apart { 0 } else { 1 };
        assert_eq!(checks.check(START + 2 * HOUR).await, (expected, false));

        // The floor moves to between the two.
        let between = START + HOUR / 2;
        let mut messages = both;
        messages.push(other(1, between + 48 * HOUR));
        checks.mail.replace(messages);
        let now = START + 60 * HOUR;
        assert_eq!(checks.check(now).await, (0, false));
        assert_eq!(checks.check(now).await, (0, false));
        assert_eq!(checks.memory().floor, between);
        assert_eq!(checks.check(now).await, (0, false));
    }
}

#[test]
fn a_mail_without_a_message_id_is_told_apart_by_account_time_and_recipients() {
    let mail = without_message_id(message(1, START)).full.details.mail;
    let hash = |mail: &InboxMail| MailHash::new(&grant(), mail);
    let changed = |change: fn(&mut InboxMail)| {
        let mut mail = mail.clone();
        change(&mut mail);
        mail
    };
    for same in [
        changed(|mail| mail.key.number = 2),
        changed(|mail| mail.to[0].name = Some("Billing".into())),
    ] {
        assert!(hash(&same) == hash(&mail));
    }
    for different in [
        changed(|mail| mail.key.account = "account-b".into()),
        changed(|mail| mail.key.received_second += 1),
        changed(|mail| mail.to[0].address = OTHER.into()),
        changed(|mail| mail.cc = mail.to.clone()),
        changed(|mail| mail.cc = std::mem::take(&mut mail.to)),
        changed(|mail| mail.key.message_id = Some("<1@example.com>".into())),
    ] {
        assert!(hash(&different) != hash(&mail));
    }
    // Under another permission the same mail has another name.
    let other = GrantDigest::new("ada", ADDRESS, 1);
    assert!(MailHash::new(&other, &mail) != hash(&mail));
}

#[tokio::test]
async fn a_restart_between_two_checks_changes_nothing() {
    let mut messages = mails(70, START + 1, 1);
    let mut checks = Checks::begun(25, 1_000).await;
    checks.mail.replace(messages.clone());
    assert_eq!(checks.check(START + 100).await, (50, true));

    let cursor = checks.cursor.clone();
    let expected = checks.ask(cursor.as_deref(), START + 100).await.unwrap();
    messages.push(message(1, START + 150));
    let mut restarted = Checks::new(messages.clone(), 25, 1_000);
    restarted.cursor = cursor.clone();
    // The old cursor gives the same answer again, whoever asks.
    for _ in 0..2 {
        let again = restarted.ask(cursor.as_deref(), START + 200).await;
        assert_eq!(again.unwrap(), expected);
    }
    assert_eq!(restarted.pass(START + 200).await, [20]);
    assert_eq!(restarted.pass(START + 200).await, [1], "arrived meanwhile");
}

#[tokio::test]
async fn pages_of_unreadable_mail_lead_on_to_the_match() {
    let mut messages = mails(9, START + 1, 1);
    for (place, message) in messages[..8].iter_mut().enumerate() {
        message.readable = false;
        message.position_readable = place % 3 == 1;
    }
    // Four mails on a page. The scan limit falls behind the first page, behind
    // the second, inside the second and behind the match.
    for scan in [4, 8, 6, 9] {
        for positions in [false, true] {
            let mut messages = messages.clone();
            for message in &mut messages {
                message.position_readable &= positions;
            }
            let mut checks = Checks::begun(4, scan).await;
            checks.mail.replace(messages);
            let counts = checks.pass(START + 100).await;
            assert_eq!(counts.iter().sum::<u32>(), 1, "scan {scan}");
            assert_eq!(counts.len(), 9_usize.div_ceil(scan));
            assert_eq!(checks.pass(START + 100).await.iter().sum::<u32>(), 0);
        }
    }
}

#[tokio::test]
async fn a_stop_inside_a_page_behind_unreadable_mail_repeats_and_skips_nothing() {
    let mut messages = mails(110, START + 1, 1);
    for place in [0, 50, 51, 104] {
        messages[place].readable = false;
        messages[place].position_readable = false;
    }
    for page in [1, 51, 52, 53, 200] {
        let mut checks = Checks::begun(page, 1_000).await;
        checks.mail.replace(messages.clone());
        assert_eq!(checks.pass(START + 200).await, [50, 50, 6], "page {page}");
    }
}

#[tokio::test]
async fn a_check_asks_for_another_page_only_while_it_has_time_for_one() {
    assert_eq!(Limits::of_a_check().question, Duration::from_secs(4));
    let mut checks = Checks::begun(5, 1_000).await;
    checks.mail.replace(mails(12, START + 1, 1));
    let asked = checks.mail.questions().len();
    // A page may take 4 seconds, and half a second stays for the reply.
    checks.call_end = Some(Instant::now() + Duration::from_millis(4_400));
    assert_eq!(checks.check(START + 100).await, (5, true));
    assert_eq!(
        checks.mail.questions()[asked..],
        [Question::State, Question::Page]
    );
    // The whole time of a call is enough for several quick pages.
    checks.call_end = Some(Instant::now() + Duration::from_secs(10));
    assert_eq!(checks.check(START + 100).await, (7, false));
}

#[tokio::test]
async fn a_failure_on_a_later_page_keeps_what_the_check_found_before() {
    let mut checks = Checks::begun(5, 1_000).await;
    checks.mail.replace(mails(12, START + 1, 1));
    let cursor = checks.cursor.clone();
    let started = |question| async {
        let started = tokio::time::timeout(crate::test_support::HANG_GUARD, question).await;
        assert!(matches!(started, Ok(Ok(_))), "the page must be asked for");
    };
    let first = checks.mail.hold_next(Question::Page);
    let (found, ()) = tokio::join!(checks.ask(cursor.as_deref(), START + 100), async {
        started(first.started).await;
        let second = checks.mail.hold_next(Question::Page);
        first.release.send(()).unwrap();
        started(second.started).await;
        let timeout = SourceError::OsStatus(-1712);
        checks.mail.fail_page_at("account-a", timeout);
        second.release.send(()).unwrap();
    });
    let found = found.unwrap();
    assert_eq!((found.count, found.more), (5, true));

    // Without progress the call fails, and its cursor stays good.
    let failed = checks.ask(Some(&found.cursor), START + 100).await;
    assert_eq!(failed.unwrap_err(), SourceError::OsStatus(-1712));
    checks
        .mail
        .fail_page_at("no-account", SourceError::Internal);
    checks.cursor = Some(found.cursor);
    assert_eq!(checks.check(START + 100).await, (7, false));
}

#[tokio::test]
async fn a_cursor_that_is_not_for_this_permission_starts_over() {
    let mut checks = Checks::begun(25, 1_000).await;
    checks.mail.replace(vec![message(1, START + 1)]);
    let good = checks.cursor.clone().unwrap();
    let fresh = checks.ask(None, START + 10).await.unwrap();
    assert!(!fresh.reset);
    let bytes = URL_SAFE_NO_PAD.decode(&good).unwrap();
    let mut version = bytes.clone();
    version[0] += 1;
    let mut flags = bytes.clone();
    *flags.last_mut().unwrap() = 2;
    let mut too_many = bytes.clone();
    too_many.extend([0; 12 * (MAX_SEEN + 1)]);
    let mut refused: Vec<_> = [
        version,
        flags,
        too_many,
        [&bytes[..], &[0]].concat(),
        bytes[..bytes.len() - 1].to_vec(),
        b"{}".to_vec(),
        vec![],
    ]
    .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
    .into();
    refused.push(format!("{good}="));
    for grant in [
        GrantDigest::new("ada", ADDRESS, 1),
        GrantDigest::new("lin", OTHER, 1),
        GrantDigest::new("lin", ADDRESS, 2),
    ] {
        refused.push(cursor_for(grant));
    }
    for cursor in refused {
        let reply = checks.ask(Some(&cursor), START + 10).await.unwrap();
        assert!(reply.reset);
        assert_eq!((reply.count, reply.more), (0, false));
        assert_eq!(reply.cursor, fresh.cursor);
        assert_eq!(serde_json::to_value(&reply).unwrap()["reset"], true);
    }
    assert!(serde_json::to_value(&fresh).unwrap().get("reset").is_none());
    assert_eq!(checks.check(START + 10).await, (1, false));
}

/// A cursor that is good in itself but belongs to `grant`.
fn cursor_for(grant: GrantDigest) -> String {
    let memory = Memory {
        floor: START - 48 * HOUR,
        previous_start: None,
        seen: Default::default(),
        pass: None,
    };
    assert!(Memory::decode(&grant, &memory.encode(&grant)).is_some());
    memory.encode(&grant)
}

#[test]
fn the_longest_cursor_fits_and_keeps_every_member() {
    let hash = |number: u64| MailHash::new(&grant(), &message(number, START).full.details.mail);
    let position = Position::new(message(1, START).key());
    let memory = Memory {
        floor: START - 48 * HOUR,
        previous_start: Some(START - 10),
        seen: (0..MAX_SEEN as u64)
            .map(|number| (hash(number), START - number as i64))
            .collect(),
        pass: Some(Pass {
            first: true,
            started: START + 1,
            bound: START,
            position: Some(position),
            newest_second: Some(START - 1),
        }),
    };
    assert_eq!(memory.seen.len(), MAX_SEEN);
    let cursor = memory.encode(&grant());
    assert!(cursor.len() <= 16 * 1024, "{}", cursor.len());
    // Twelve bytes for a mail, and little else.
    let bytes = URL_SAFE_NO_PAD.decode(&cursor).unwrap();
    assert_eq!(
        bytes.len(),
        12 * MAX_SEEN + 1 + 43 + 8 + 8 + 1 + 8 + 8 + 40 + 8
    );
    assert_eq!(bytes[0], 2, "version 1 readers reject any other version");

    let read = Memory::decode(&grant(), &cursor).unwrap();
    assert_eq!(read.floor, memory.floor);
    assert_eq!(read.previous_start, memory.previous_start);
    assert!(read.seen == memory.seen);
    let pass = read.pass.unwrap();
    assert!(pass.first);
    assert_eq!(pass.bound, START);
    assert_eq!(pass.started, START + 1);
    assert_eq!(pass.position, Some(position));
    assert_eq!(pass.newest_second, Some(START - 1));
}

#[tokio::test]
async fn a_version_one_cursor_keeps_its_floor_and_counts_from_there() {
    let checks = Checks::begun(25, 1_000).await;
    let received = START + 1;
    checks.mail.replace(vec![message(1, received)]);
    // Version 1 ended a finished cursor immediately after the flags and seen entries.
    let mut old = vec![1];
    old.extend(grant().bytes());
    old.extend((START - 48 * HOUR).to_be_bytes());
    old.push(0);
    let old = URL_SAFE_NO_PAD.encode(old);
    let upgraded = checks.ask(Some(&old), received + 1).await.unwrap();
    assert!(!upgraded.reset);
    assert_eq!(upgraded.count, 1);
    let again = checks
        .ask(Some(&upgraded.cursor), received + 1)
        .await
        .unwrap();
    assert!(!again.reset);
    assert_eq!(again.count, 0);
}
