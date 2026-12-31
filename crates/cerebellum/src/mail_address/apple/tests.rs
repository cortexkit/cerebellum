//! The source against a stand-in for Mail that answers each event.

use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    time::Duration,
};

use cerebellum_ability::items::BodyState;

use serde_json::json;

use super::{
    super::{
        assigned::accounts::Account,
        cursor::GrantDigest,
        desk::MailOfAddress,
        id::MailId,
        page::{Direction, Position},
        reads::{Limits, Reader, Request},
        MailWorker,
    },
    asking::TIMED_OUT,
    raw::{AccountReadError, Value},
    *,
};
use crate::test_support::HANG_GUARD;

const ADDRESS: &str = "billing@example.com";
/// So much later than asked for a wait can end on a Mac.
const LATE: Duration = Duration::from_millis(100);

mod assigned;

#[test]
fn a_mail_without_a_date_is_reported_without_giving_it_a_position() {
    let mut undated = letter("account-a", 1, 10);
    undated.date = None;
    let mut rig = rig(vec![undated, letter("account-a", 2, 20)]);
    let page = rig.newest(50).unwrap();
    assert_eq!(page.without_date(), 1);
    assert_eq!(page.entries().len(), 1);
    assert_eq!(page.entries()[0].position().unwrap().received_second, 20);
    assert_eq!(rig.newest(50).unwrap().without_date(), 1);
}

#[derive(Clone)]
struct Letter {
    account: &'static str,
    number: u64,
    date: Option<i64>,
    message_id: &'static str,
    junk: bool,
    to: Vec<(&'static str, Option<&'static str>)>,
    attachments: Vec<&'static str>,
    size: i64,
    source: Option<&'static str>,
    content: Option<&'static str>,
    headers: &'static str,
    missing_headers: bool,
}

fn letter(account: &'static str, number: u64, date: i64) -> Letter {
    Letter {
        account,
        number,
        date: Some(date),
        message_id: "",
        junk: false,
        to: vec![(ADDRESS, None)],
        attachments: vec![],
        size: 100,
        source: Some("Subject: Hello\n\nText"),
        content: Some("Shown"),
        headers: "Content-Type: text/plain",
        missing_headers: false,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AccountField {
    Name,
    Enabled,
    Addresses,
    IncomingServer,
    Kind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Event {
    AccountIds,
    AccountProperty(String, AccountField),
    Inboxes,
    Numbers(String),
    Dates(String),
    Fact(u64, Fact),
    Server(String),
    Quotes,
}

type Hook = Box<dyn FnMut(&Event, &mut Mail) -> Option<EventError> + Send>;

struct Mail {
    process: u32,
    accounts: Vec<&'static str>,
    assigned_accounts: Vec<Account>,
    assigned_places: Option<Vec<Option<&'static str>>>,
    restart_during_permission: bool,
    letters: Vec<Letter>,
    events: Vec<Event>,
    fact_overrides: BTreeMap<(u64, Fact), Value>,
    scan_clock: Option<Instant>,
    /// This run of Mail lets everybody wait: an event for all of its time, and
    /// macOS's answer about the permission as long as this is set, even when
    /// another run has begun.
    unresponsive: Option<u32>,
    /// What macOS answers. Without it, the thread that asks ends in a panic.
    permission: Option<State>,
    /// By the run of Mail. The number of another run can't be read.
    threads: Vec<(u32, Threads)>,
    /// Sees each event before it is answered, can change the mail and can let
    /// the event fail.
    hook: Option<Hook>,
}

struct Fake {
    mail: Mutex<Mail>,
    /// How often macOS was asked about the permission.
    states: AtomicUsize,
    running: AtomicUsize,
    most: AtomicUsize,
    limits: Mutex<Vec<(Event, Duration)>>,
}

struct Rig {
    raw: Arc<Fake>,
    source: AppleMail<Fake>,
    pauses: Arc<AtomicU64>,
}

fn rig(letters: Vec<Letter>) -> Rig {
    let accounts: BTreeSet<_> = letters.iter().map(|letter| letter.account).collect();
    let raw = Arc::new(Fake {
        mail: Mutex::new(Mail {
            process: 1,
            accounts: accounts.into_iter().collect(),
            assigned_accounts: Vec::new(),
            assigned_places: None,
            restart_during_permission: false,
            letters,
            events: vec![],
            fact_overrides: BTreeMap::new(),
            scan_clock: None,
            unresponsive: None,
            permission: Some(State::Ready),
            threads: vec![],
            hook: None,
        }),
        states: AtomicUsize::new(0),
        running: AtomicUsize::new(0),
        most: AtomicUsize::new(0),
        limits: Mutex::default(),
    });
    let pauses = Arc::default();
    Rig {
        source: AppleMail::new(Arc::clone(&raw), Arc::clone(&pauses)),
        raw,
        pauses,
    }
}

impl Fake {
    /// Whether the Mail that runs now lets everybody wait.
    fn unresponsive(&self) -> bool {
        let mail = self.mail.lock().unwrap();
        mail.unresponsive == Some(mail.process)
    }

    fn ask<T>(
        &self,
        process: u32,
        limit: Duration,
        event: Event,
        answer: impl FnOnce(&Mail) -> Option<T>,
    ) -> Result<T, EventError> {
        if self.unresponsive() {
            self.mail.lock().unwrap().events.push(event);
            std::thread::sleep(limit + LATE);
            return Err(EventError::TimedOut);
        }
        let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(running, Ordering::SeqCst);
        if matches!(event, Event::Fact(..)) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut mail = self.mail.lock().unwrap();
        let mail = &mut *mail;
        mail.events.push(event.clone());
        self.limits.lock().unwrap().push((event.clone(), limit));
        let mut hook = mail.hook.take();
        let failure = hook.as_mut().and_then(|hook| hook(&event, mail));
        mail.hook = hook;
        self.running.fetch_sub(1, Ordering::SeqCst);
        if let Some(error) = failure {
            return Err(error);
        }
        if mail.process != process {
            return Err(EventError::Restarted);
        }
        answer(mail).ok_or(EventError::Gone)
    }

    fn column<T>(mail: &Mail, inbox: &Inbox, read: impl Fn(&Letter) -> T) -> Option<Vec<T>> {
        let account = mail.accounts.get(inbox.place as usize - 1)?;
        let letters = mail.letters.iter().filter(|it| it.account == *account);
        Some(letters.map(read).collect())
    }

    fn assigned_column<T>(
        mail: &Mail,
        inbox: &Inbox,
        read: impl Fn(&Letter) -> T,
    ) -> Option<Vec<T>> {
        let Some(places) = &mail.assigned_places else {
            return Self::column(mail, inbox, read);
        };
        let account = (*places.get(inbox.place as usize - 1)?)?;
        Some(
            mail.letters
                .iter()
                .filter(|letter| letter.account == account)
                .map(read)
                .collect(),
        )
    }
}

fn some_text(text: &str) -> Value {
    Value::Text(Some(text.to_owned()))
}

impl RawMail for Fake {
    type Process = u32;

    fn state(&self, _: Instant) -> State {
        let asked = self.mail.lock().unwrap().process;
        self.states.fetch_add(1, Ordering::SeqCst);
        let permission = loop {
            let mail = self.mail.lock().unwrap();
            if mail.unresponsive != Some(asked) {
                break mail.permission;
            }
            drop(mail);
            std::thread::sleep(Duration::from_millis(5));
        };
        permission.expect("this thread ends without an answer")
    }

    fn process(&self, _: Instant) -> Result<u32, EventError> {
        match self.mail.lock().unwrap().process {
            0 => Err(EventError::NotRunning),
            process => Ok(process),
        }
    }

    fn worker_threads(&self, mail: u32, _: Instant) -> Option<Threads> {
        let threads = &self.mail.lock().unwrap().threads;
        threads.iter().find(|it| it.0 == mail).map(|it| it.1)
    }

    fn inboxes(&self, mail: u32, limit: Duration) -> Result<Vec<Inbox>, EventError> {
        self.ask(mail, limit, Event::Inboxes, |mail| {
            let inbox = |(place, account): (u32, &&str)| Inbox {
                account: (*account).into(),
                place,
            };
            Some((1..).zip(&mail.accounts).map(inbox).collect())
        })
    }

    fn numbers(&self, mail: u32, inbox: &Inbox, limit: Duration) -> Result<Vec<u64>, EventError> {
        let event = Event::Numbers(inbox.account.clone());
        self.ask(mail, limit, event, |mail| {
            Self::column(mail, inbox, |letter| letter.number)
        })
    }

    fn dates(
        &self,
        mail: u32,
        inbox: &Inbox,
        limit: Duration,
    ) -> Result<Vec<Option<i64>>, EventError> {
        let event = Event::Dates(inbox.account.clone());
        self.ask(mail, limit, event, |mail| {
            Self::column(mail, inbox, |letter| letter.date)
        })
    }

    fn fact(
        &self,
        mail: u32,
        _: &Inbox,
        number: u64,
        fact: Fact,
        limit: Duration,
    ) -> Result<Value, EventError> {
        self.ask(mail, limit, Event::Fact(number, fact), |mail| {
            if let Some(value) = mail.fact_overrides.get(&(number, fact)) {
                return Some(value.clone());
            }
            // Like the real Mail, this doesn't look at the inbox.
            let mail = mail.letters.iter().find(|it| it.number == number)?;
            let texts = |texts: Vec<Option<&str>>| {
                Value::Texts(texts.into_iter().map(|it| it.map(str::to_owned)).collect())
            };
            Some(match fact {
                Fact::MessageId => some_text(mail.message_id),
                Fact::Junk => Value::Flag(mail.junk),
                Fact::ToAddresses => texts(mail.to.iter().map(|it| Some(it.0)).collect()),
                Fact::ToNames => texts(mail.to.iter().map(|it| it.1).collect()),
                Fact::CcAddresses | Fact::CcNames => texts(vec![]),
                Fact::Sender => some_text("Ada <ada@example.com>"),
                Fact::Subject => some_text("Hello"),
                Fact::Read => Value::Flag(true),
                Fact::AttachmentNames => {
                    texts(mail.attachments.iter().copied().map(Some).collect())
                }
                Fact::Size => Value::Number(mail.size),
                Fact::Source => Value::Text(mail.source.map(str::to_owned)),
                Fact::Content => Value::Text(mail.content.map(str::to_owned)),
                Fact::Headers if mail.missing_headers => Value::Text(None),
                Fact::Headers => some_text(mail.headers),
                Fact::WasRepliedTo => Value::Flag(true),
            })
        })
    }

    fn server(
        &self,
        mail: u32,
        account: &str,
        limit: Duration,
    ) -> Result<Option<String>, EventError> {
        self.ask(mail, limit, Event::Server(account.into()), |mail| {
            let listed = mail.accounts.contains(&account);
            listed.then(|| Some(format!("imap.{account}.example.com")))
        })
    }

    fn quotes_original(&self, mail: u32, limit: Duration) -> Result<bool, EventError> {
        self.ask(mail, limit, Event::Quotes, |_| Some(false))
    }

    fn assigned_permission(&self, process: u32) -> State {
        let mut mail = self.mail.lock().unwrap();
        if mail.process != process {
            return State::NotRunning;
        }
        let permission = mail.permission.unwrap_or(State::Unknown);
        if mail.restart_during_permission {
            mail.process += 1;
        }
        permission
    }

    fn scan_now(&self) -> Instant {
        self.mail
            .lock()
            .unwrap()
            .scan_clock
            .unwrap_or_else(Instant::now)
    }

    fn assigned_accounts(
        &self,
        process: u32,
        deadline: Instant,
    ) -> Result<Vec<Account>, AccountReadError> {
        let left = || deadline.saturating_duration_since(Instant::now());
        let ask_ids = || {
            self.ask(process, left(), Event::AccountIds, |mail| {
                Some(
                    mail.assigned_accounts
                        .iter()
                        .map(|account| account.id.clone())
                        .collect::<Vec<_>>(),
                )
            })
        };
        let started = Instant::now();
        let read = || {
            let first = ask_ids()?;
            let mut accounts = Vec::new();
            for id in &first {
                let property = |field| {
                    self.ask(
                        process,
                        left(),
                        Event::AccountProperty(id.clone(), field),
                        |mail| {
                            mail.assigned_accounts
                                .iter()
                                .find(|row| row.id == *id)
                                .cloned()
                        },
                    )
                };
                accounts.push(Account {
                    id: id.clone(),
                    name: property(AccountField::Name)?.name,
                    enabled: property(AccountField::Enabled)?.enabled,
                    addresses: property(AccountField::Addresses)?.addresses,
                    incoming_server: property(AccountField::IncomingServer)?.incoming_server,
                    kind: property(AccountField::Kind)?.kind,
                });
            }
            if first != ask_ids()? {
                return Err(EventError::Unreadable);
            }
            Ok(accounts)
        };
        read().map_err(|error| AccountReadError {
            error,
            charged: started.elapsed(),
        })
    }

    fn assigned_inboxes(
        &self,
        process: u32,
        limit: Duration,
    ) -> Result<Vec<Option<String>>, EventError> {
        self.ask(process, limit, Event::Inboxes, |mail| {
            let ids = match &mail.assigned_places {
                Some(places) => places.iter().map(|id| id.map(str::to_owned)).collect(),
                None => mail.accounts.iter().map(|id| Some((*id).into())).collect(),
            };
            Some(ids)
        })
    }

    fn assigned_numbers(
        &self,
        process: u32,
        inbox: &Inbox,
        limit: Duration,
    ) -> Result<Vec<u64>, EventError> {
        self.ask(process, limit, numbered(&inbox.account), |mail| {
            Self::assigned_column(mail, inbox, |letter| letter.number)
        })
    }

    fn assigned_dates(
        &self,
        process: u32,
        inbox: &Inbox,
        limit: Duration,
    ) -> Result<Vec<Option<i64>>, EventError> {
        self.ask(process, limit, dated(&inbox.account), |mail| {
            Self::assigned_column(mail, inbox, |letter| letter.date)
        })
    }
}

fn soon() -> Instant {
    Instant::now() + HANG_GUARD
}

fn query(direction: Direction, limit: usize) -> PageQuery {
    PageQuery {
        direction,
        oldest_second: None,
        newest_second: None,
        after: None,
        limit,
    }
}

/// The numbers on a page. A mail that wasn't read has none.
fn numbers(page: &Page) -> Vec<Option<u64>> {
    let number = |entry: &Entry| match entry {
        Entry::Readable(mail) => Some(mail.key.number),
        Entry::Unreadable(_) => None,
    };
    page.entries().iter().map(number).collect()
}

impl Rig {
    fn page(&mut self, query: PageQuery) -> Result<Page, SourceError> {
        self.source.page(query, soon())
    }

    fn newest(&mut self, limit: usize) -> Result<Page, SourceError> {
        self.page(query(Direction::NewestFirst, limit))
    }

    fn change(&self, change: impl FnOnce(&mut Mail)) {
        change(&mut self.raw.mail.lock().unwrap());
    }

    fn hook(&self, hook: impl FnMut(&Event, &mut Mail) -> Option<EventError> + Send + 'static) {
        self.change(|mail| mail.hook = Some(Box::new(hook)));
    }

    /// The events since the last call.
    fn events(&self) -> Vec<Event> {
        std::mem::take(&mut self.raw.mail.lock().unwrap().events)
    }

    fn lists(&self) -> Vec<Event> {
        let mut events = self.events();
        events.retain(|event| !matches!(event, Event::Fact(..)));
        events
    }

    fn keys(&mut self) -> Vec<MailKey> {
        let page = self.newest(50).unwrap();
        page.entries()
            .iter()
            .filter_map(|entry| match entry {
                Entry::Readable(mail) => Some(mail.key.clone()),
                Entry::Unreadable(_) => None,
            })
            .collect()
    }

    fn one(&mut self, number: u64) -> Option<FullMail> {
        self.source.one(by_number(number), ADDRESS, soon()).unwrap()
    }
}

/// A mail of the account "a" that was received in second 10.
fn by_number(number: u64) -> Lookup {
    Lookup::Number {
        account: "a".into(),
        number,
        received_second: 10,
    }
}

fn numbered(account: &str) -> Event {
    Event::Numbers(account.into())
}

fn dated(account: &str) -> Event {
    Event::Dates(account.into())
}

#[test]
fn pages_in_both_directions_are_cut_from_all_inboxes() {
    let mut rig = rig(vec![
        letter("a", 1, 30),
        letter("a", 2, 10),
        letter("b", 3, 40),
        letter("b", 4, 20),
        letter("b", 5, 20),
    ]);
    let mut same_second = [4, 5];
    same_second.sort_by_key(|&number| {
        Position::new(&MailKey {
            account: "b".into(),
            number,
            received_second: 20,
            message_id: None,
        })
    });
    let [first, second] = same_second;
    let oldest_first = [2, first, second, 1, 3];
    let mut newest_first = oldest_first;
    newest_first.reverse();
    for (direction, expected) in [
        (Direction::OldestFirst, oldest_first),
        (Direction::NewestFirst, newest_first),
    ] {
        let mut found = vec![];
        let mut after = None;
        loop {
            let page = rig
                .page(PageQuery {
                    after,
                    ..query(direction, 2)
                })
                .unwrap();
            found.extend(numbers(&page).into_iter().flatten());
            let progress = page.progress(page.looked_at()).unwrap();
            after = progress.position;
            if progress.end {
                break;
            }
        }
        assert_eq!(found, expected);
    }
    let bounded = PageQuery {
        oldest_second: Some(11),
        newest_second: Some(30),
        ..query(Direction::OldestFirst, 9)
    };
    let page = rig.page(bounded).unwrap();
    assert_eq!(numbers(&page), [Some(first), Some(second), Some(1)]);
    assert!(rig.raw.most.load(Ordering::SeqCst) <= 4);
}

#[test]
fn an_unchanged_inbox_costs_one_event_and_a_changed_one_is_paired_again() {
    let mut rig = rig(vec![letter("a", 1, 10), letter("b", 2, 20)]);
    rig.newest(9).unwrap();
    let [inboxes, a, b] = [Event::Inboxes, numbered("a"), numbered("b")];
    assert_eq!(
        rig.lists(),
        [&inboxes, &a, &dated("a"), &a, &b, &dated("b"), &b, &inboxes].map(Event::clone)
    );
    rig.newest(9).unwrap();
    assert_eq!(rig.lists(), [&inboxes, &a, &b, &inboxes].map(Event::clone));
    rig.change(|mail| mail.letters.push(letter("b", 3, 30)));
    let page = rig.newest(9).unwrap();
    assert_eq!(numbers(&page), [Some(3), Some(2), Some(1)]);
    assert_eq!(
        rig.lists(),
        [&inboxes, &a, &b, &dated("b"), &b, &inboxes].map(Event::clone)
    );
    // Another run of Mail may use the same numbers for other mail.
    rig.change(|mail| {
        mail.process = 2;
        mail.letters[0].date = Some(99);
    });
    let page = rig.newest(1).unwrap();
    assert_eq!(numbers(&page), [Some(1)]);
}

#[test]
fn numbers_and_dates_are_paired_only_if_no_mail_came_between_them() {
    for (arrivals, paired) in [(1, true), (2, false)] {
        let mut rig = rig(vec![letter("a", 1, 10)]);
        let mut left = arrivals;
        rig.hook(move |event, mail| {
            // A mail that arrives in front would give each date to its
            // neighbour.
            if matches!(event, Event::Dates(_)) && left > 0 {
                left -= 1;
                let arrived = letter("a", 10 + left, 50 + left as i64);
                mail.letters.insert(0, arrived);
            }
            None
        });
        match rig.newest(9) {
            Ok(page) => {
                assert!(paired);
                assert_eq!(numbers(&page), [Some(10), Some(1)]);
                assert_eq!(page.entries()[1].position().unwrap().received_second, 10);
            }
            Err(error) => {
                assert!(!paired);
                assert_eq!(error, SourceError::Restarted);
            }
        }
    }
}

#[test]
fn a_list_read_while_the_accounts_changed_is_not_used() {
    let mut rig = rig(vec![letter("a", 1, 10), letter("b", 2, 20)]);
    let mut changed = false;
    rig.hook(move |event, mail| {
        // Both inboxes trade places behind the list of accounts, so the inbox
        // of "b" answers for "a".
        if *event == numbered("a") && !changed {
            mail.accounts.reverse();
            changed = true;
        }
        None
    });
    assert_eq!(rig.newest(9).err(), Some(SourceError::Restarted));
    let page = rig.newest(9).unwrap();
    let accounts: Vec<_> = page
        .entries()
        .iter()
        .map(|entry| match entry {
            Entry::Readable(mail) => (mail.key.account.as_str(), mail.key.number),
            Entry::Unreadable(_) => panic!("both mails can be read"),
        })
        .collect();
    assert_eq!(accounts, [("b", 2), ("a", 1)]);

    rig.change(|mail| mail.accounts = vec!["a"]);
    assert_eq!(numbers(&rig.newest(9).unwrap()), [Some(1)]);
}

#[test]
fn a_mail_that_is_gone_or_unreadable_keeps_its_place_and_a_dateless_one_has_none() {
    let mut dateless = letter("a", 4, 0);
    dateless.date = None;
    let mut rig = rig(vec![
        letter("a", 1, 10),
        letter("a", 2, 20),
        letter("a", 3, 30),
        dateless,
    ]);
    rig.hook(|event, _| match event {
        Event::Fact(1, Fact::Junk) => Some(EventError::Gone),
        Event::Fact(3, Fact::CcAddresses) => Some(EventError::Unreadable),
        _ => None,
    });
    let page = rig.newest(9).unwrap();
    assert_eq!(numbers(&page), [None, Some(2), None]);
    let seconds = page.entries().iter().map(|entry| entry.position().unwrap());
    let seconds: Vec<_> = seconds.map(|position| position.received_second).collect();
    assert_eq!(seconds, [30, 20, 10]);
}

#[test]
fn details_check_the_list_again_and_reuse_only_what_never_changes() {
    let mut rig = rig(vec![
        letter("a", 1, 10),
        letter("a", 2, 20),
        letter("a", 3, 30),
    ]);
    let keys = rig.keys();
    rig.events();
    rig.change(|mail| {
        mail.letters[0].junk = true;
        // Moved to another mailbox. Mail still answers for its number.
        mail.letters[1].account = "elsewhere";
        mail.letters[2].to = vec![("changed@example.com", Some("Bill"))];
        mail.letters[2].attachments = vec!["a.pdf", "Mail Attachment"];
    });
    let found = rig.source.details(&keys, ADDRESS, soon()).unwrap();
    let [Found::Mail(third), Found::Gone, Found::Gone] = &found[..] else {
        panic!("the moved mail and the junk are absent")
    };
    // The number still names the same mail, so its address can't have changed.
    assert_eq!(third.mail.to[0].address, ADDRESS);
    assert_eq!(third.mail.to[0].name.as_deref(), Some("Bill"));
    assert_eq!(third.attachments, 2);
    let from = third.from.as_ref().unwrap();
    assert_eq!(
        (from.name.as_deref(), from.address.as_str()),
        (Some("Ada"), "ada@example.com")
    );
    let events = rig.events();
    assert!(events.contains(&numbered("a")));
    assert!(events.contains(&Event::Fact(3, Fact::Junk)));
    assert!(!events
        .iter()
        .any(|event| matches!(event, Event::Fact(2, _) | Event::Fact(_, Fact::ToAddresses))));
    let of_junk = events
        .iter()
        .filter(|event| matches!(event, Event::Fact(1, _)));
    assert_eq!(of_junk.collect::<Vec<_>>(), [&Event::Fact(1, Fact::Junk)]);

    // Any other question in between ends the reuse.
    rig.source.state(soon()).unwrap();
    let changed = "changed@example.com";
    let found = rig.source.details(&keys, changed, soon()).unwrap();
    let first = found.into_iter().next().unwrap().mail().unwrap();
    assert_eq!(first.mail.to[0].address, changed);
    // The number now names a mail with another time.
    rig.change(|mail| {
        mail.process = 2;
        mail.letters[2].date = Some(31);
    });
    let found = rig.source.details(&keys, changed, soon()).unwrap();
    assert!(matches!(found[0], Found::Gone));
}

#[test]
fn a_renumbered_mail_is_found_by_its_second_and_message_id() {
    let named = |number, date, message_id| Letter {
        message_id,
        ..letter("a", number, date)
    };
    let mut rig = rig(vec![
        named(1, 10, "x"),
        named(2, 10, "y"),
        named(3, 11, "x"),
        letter("b", 4, 10),
    ]);
    let lookup = |rig: &mut Rig, message_id: &str| {
        let lookup = Lookup::MessageId {
            account: "a".into(),
            message_id: message_id.into(),
            received_second: 10,
        };
        let found = rig.source.one(lookup, ADDRESS, soon()).unwrap();
        found.map(|mail| mail.details.mail.key.number)
    };
    assert_eq!(lookup(&mut rig, "x"), Some(1));
    let asked: Vec<_> = rig
        .events()
        .into_iter()
        .filter(|event| matches!(event, Event::Fact(3 | 4, _)))
        .collect();
    assert_eq!(asked, []);
    assert_eq!(lookup(&mut rig, "z"), None);
    // A copy, or one that can't be read and could be a copy.
    rig.change(|mail| mail.letters.push(named(5, 10, "x")));
    assert_eq!(lookup(&mut rig, "x"), None);
    assert_eq!(lookup(&mut rig, "y"), Some(2));
    rig.hook(|event, _| {
        (*event == Event::Fact(5, Fact::MessageId)).then_some(EventError::Unreadable)
    });
    assert_eq!(lookup(&mut rig, "y"), None);

    // Up to ten mails of the same second are asked for their Message-ID.
    rig.change(|mail| {
        mail.hook = None;
        mail.letters = (1..=10).map(|number| named(number, 10, "")).collect();
        mail.letters[9].message_id = "x";
    });
    assert_eq!(lookup(&mut rig, "x"), Some(10));
    rig.change(|mail| mail.letters.push(named(11, 10, "")));
    rig.events();
    assert_eq!(lookup(&mut rig, "x"), None);
    assert!(!rig
        .events()
        .iter()
        .any(|event| matches!(event, Event::Fact(..))));
}

#[test]
fn a_text_comes_from_the_source_and_otherwise_from_what_mail_shows() {
    const PARTS: &str = "Content-Type: multipart/mixed; boundary=x\n\n--x\nContent-Type: \
        text/plain; charset=utf-8\n\nGr\u{c3}\u{bc}n\n--x\nContent-Type: text/plain; name=b.txt\n\n\n--x\n\
        Content-Type: application/pdf; name=a.pdf\n\n\n--x--\n";
    let mut parts = letter("a", 1, 10);
    parts.source = Some(PARTS);
    parts.attachments = vec!["a.pdf", "Mail Attachment", "b.txt"];
    let mut html = letter("a", 2, 10);
    html.source = Some("Content-Type: text/html\n\n<p>One &amp; two</p>");
    let mut large = letter("a", 3, 10);
    large.size = 4 * 1024 * 1024 + 1;
    large.headers = "Content-Type: text/html; charset=utf-8";
    let mut wide = letter("a", 4, 10);
    wide.source = Some("\n\n\u{20ac}");
    let mut broken = letter("a", 5, 10);
    broken.source = Some("Content-Type: multipart/mixed; boundary=x\n\nno part");
    broken.headers = "Content-Type: multipart/mixed; boundary=x";
    let mut unknown = letter("a", 6, 10);
    unknown.source = Some("Content-Type: text/plain; charset=utf-7\n\nx");
    let mut empty = letter("a", 7, 10);
    empty.source = None;
    empty.content = Some(" \n");
    let mut nothing = letter("a", 8, 10);
    nothing.source = None;
    nothing.content = None;
    let mut rig = rig(vec![
        parts, html, large, wide, broken, unknown, empty, nothing,
    ]);

    let mail = rig.one(1).unwrap();
    assert_eq!(mail.body.as_deref(), Some("Grün"));
    assert_eq!(mail.body_state, BodyState::Ok);
    assert_eq!(mail.details.attachments, 3);
    assert_eq!(mail.attachment_names, ["b.txt", "a.pdf"]);
    let asked = rig.events();
    assert!(!asked.contains(&Event::Fact(1, Fact::Content)));

    for (number, body, state) in [
        (2, Some("One & two"), BodyState::Html),
        (3, Some("Shown"), BodyState::Html),
        (4, Some("Shown"), BodyState::Ok),
        (5, Some("Shown"), BodyState::Ok),
        (6, Some("Shown"), BodyState::Ok),
        (7, None, BodyState::NoText),
        (8, None, BodyState::Undecodable),
    ] {
        let mail = rig.one(number).unwrap();
        assert_eq!((mail.body.as_deref(), mail.body_state), (body, state));
    }
    assert!(!rig.events().contains(&Event::Fact(3, Fact::Source)));
    assert!(rig.one(9).is_none());
    // In the mailbox of another account, or moved out of this one's inbox.
    rig.change(|mail| mail.letters[0].account = "elsewhere");
    assert!(rig.one(1).is_none());
}

/// The caller gets the rest of the mail instead of an error.
#[test]
fn a_text_that_is_not_parsed_in_time_cannot_be_read() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    let deadline = Instant::now() + Duration::from_secs(3);
    rig.hook(move |event, _| {
        if *event == Event::Fact(1, Fact::Source) {
            let end = deadline - ANSWER_RESERVE;
            std::thread::sleep(end.saturating_duration_since(Instant::now()));
        }
        None
    });
    let mail = rig.source.one(by_number(1), ADDRESS, deadline);
    let mail = mail.unwrap().unwrap();
    assert_eq!(mail.details.subject.as_deref(), Some("Hello"));
    assert_eq!((mail.body, mail.body_state), (None, BodyState::Undecodable));
}

#[test]
fn a_silence_about_an_inbox_leaves_mail_alone_for_every_question() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    rig.hook(|event, _| (*event == numbered("a")).then_some(EventError::TimedOut));
    assert_eq!(rig.newest(9).err(), Some(TIMED_OUT));
    assert_eq!(rig.pauses.load(Ordering::Relaxed), 1);
    rig.events();

    rig.change(|mail| mail.hook = None);
    assert_eq!(rig.newest(9).err(), Some(SourceError::Deadline));
    let key = MailKey {
        account: "a".into(),
        number: 1,
        received_second: 10,
        message_id: None,
    };
    let details = rig.source.details(&[key], ADDRESS, soon());
    assert_eq!(details.err(), Some(SourceError::Deadline));
    assert_eq!(rig.events(), []);
    assert_eq!(rig.source.state(soon()), Ok(State::Ready));

    rig.source.pause.end_now();
    assert_eq!(rig.newest(9).unwrap().looked_at(), 1);
    assert_eq!(rig.pauses.load(Ordering::Relaxed), 1);
}

#[test]
fn a_silence_about_one_mail_ends_only_its_question() {
    let mut rig = rig((1..=9).map(|number| letter("a", number, 10)).collect());
    let mut before = 6;
    rig.hook(move |event, _| {
        let Event::Fact(..) = event else { return None };
        if before == 0 {
            return Some(EventError::TimedOut);
        }
        before -= 1;
        None
    });
    // What was read in front of the silence isn't lost.
    let page = rig.newest(9).unwrap();
    assert_eq!(page.looked_at(), 1);
    assert!(!page.progress(1).unwrap().end);
    let sent = rig.events();
    let facts = sent.iter().filter(|event| matches!(event, Event::Fact(..)));
    assert_eq!(facts.count(), 7);

    // The next one is asked at once.
    rig.change(|mail| mail.hook = None);
    assert_eq!(rig.newest(9).unwrap().looked_at(), 9);
    assert_eq!(rig.pauses.load(Ordering::Relaxed), 0);
}

/// Mail lets every event wait, and this many of its threads are blocked.
fn silent(rig: &Rig, blocked: u32, state: u32) {
    rig.change(|mail| mail.threads = vec![(mail.process, Threads { blocked, state })]);
    rig.hook(|event, mail| {
        (mail.process == 1 && *event == Event::Inboxes).then_some(EventError::TimedOut)
    });
}

#[test]
fn a_mail_that_is_silent_at_its_limit_has_to_be_restarted_and_is_asked_again_after_that() {
    for (blocked, state) in [(60, 0), (12, 0x1), (64, 0x11)] {
        for time in [HANG_GUARD, Duration::from_millis(1_500)] {
            let mut rig = rig(vec![letter("a", 1, 10)]);
            silent(&rig, blocked, state);
            let all = query(Direction::NewestFirst, 9);
            let page = rig.source.page(all, Instant::now() + time);
            assert_eq!(page.err(), Some(SourceError::RestartNeeded));
            assert_eq!(rig.events(), [Event::Inboxes]);
            // It stays silent, so it isn't asked again.
            assert_eq!(rig.newest(9).err(), Some(SourceError::RestartNeeded));
            assert_eq!(rig.events(), []);
            assert_eq!(rig.pauses.load(Ordering::Relaxed), 0);

            // The new run has no number of its own here.
            rig.change(|mail| mail.process = 2);
            assert_eq!(numbers(&rig.newest(9).unwrap()), [Some(1)]);
        }
    }
}

#[test]
fn a_silent_mail_far_from_its_limit_or_without_a_number_is_left_alone_as_before() {
    for blocked in [Some(5), Some(59), None] {
        let mut rig = rig(vec![letter("a", 1, 10)]);
        silent(&rig, blocked.unwrap_or(64), 0);
        if blocked.is_none() {
            rig.change(|mail| mail.threads.clear());
        }
        assert_eq!(rig.newest(9).err(), Some(TIMED_OUT), "{blocked:?}");
        assert_eq!(rig.pauses.load(Ordering::Relaxed), 1);
        assert_eq!(rig.newest(9).err(), Some(SourceError::Deadline));
    }
}

#[test]
fn a_mail_that_answers_is_read_however_many_threads_it_blocks() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    silent(&rig, 64, 0x11);
    rig.change(|mail| mail.hook = None);
    assert_eq!(numbers(&rig.newest(9).unwrap()), [Some(1)]);
    // Another error than silence keeps its meaning.
    rig.hook(|event, _| (*event == Event::Inboxes).then_some(EventError::Unreadable));
    assert_eq!(rig.newest(9).err(), Some(SourceError::Internal));
}

/// A question for the permission whose caller has left before macOS answered.
fn unanswered_permission() -> Rig {
    let mut rig = rig(vec![]);
    rig.change(|mail| mail.unresponsive = Some(1));
    let short = Instant::now() + Duration::from_millis(50);
    assert_eq!(rig.source.state(short), Ok(State::Unknown));
    // On a busy computer its thread may begin only now.
    wait_until(|| rig.raw.states.load(Ordering::SeqCst) == 1);
    rig
}

fn wait_until(reached: impl Fn() -> bool) {
    let end = soon();
    while !reached() {
        assert!(Instant::now() < end, "it must happen");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn after_a_restart_macos_is_asked_anew_while_the_old_question_is_still_open() {
    let mut rig = unanswered_permission();
    rig.change(|mail| {
        mail.process = 2;
        mail.permission = Some(State::Refused);
    });
    assert_eq!(rig.source.state(soon()), Ok(State::Refused));
    assert_eq!(rig.raw.states.load(Ordering::SeqCst), 2);
    rig.change(|mail| mail.unresponsive = None);
}

/// The person may have changed the permission since.
#[test]
fn an_answer_that_came_after_its_caller_had_left_is_not_used_later() {
    let mut rig = unanswered_permission();
    rig.change(|mail| mail.unresponsive = None);
    // The thread lets go of its Mail only after it has sent the answer.
    wait_until(|| Arc::strong_count(&rig.raw) == 2);
    rig.change(|mail| mail.permission = Some(State::Refused));
    assert_eq!(rig.source.state(soon()), Ok(State::Refused));
    assert_eq!(rig.raw.states.load(Ordering::SeqCst), 2);
}

#[test]
fn without_an_answer_the_permission_is_unknown_and_never_given() {
    let silent = unanswered_permission();
    silent.change(|mail| mail.unresponsive = None);

    let mut ends_early = rig(vec![]);
    ends_early.change(|mail| mail.permission = None);
    assert_eq!(ends_early.source.state(soon()), Ok(State::Unknown));
    assert_eq!(ends_early.raw.states.load(Ordering::SeqCst), 1);

    let mut never_starts = rig(vec![]);
    never_starts.source.no_threads = true;
    assert_eq!(never_starts.source.state(soon()), Ok(State::Unknown));
    assert_eq!(never_starts.raw.states.load(Ordering::SeqCst), 0);
    // Each of them is asked again as soon as that is possible.
    never_starts.source.no_threads = false;
    ends_early.change(|mail| mail.permission = Some(State::Ready));
    for mut rig in [ends_early, never_starts] {
        assert_eq!(rig.source.state(soon()), Ok(State::Ready));
    }
}

/// What a call answers with, with a call's own limits.
type Call = fn(&MailOfAddress, &str) -> serde_json::Value;

const CALLS: &[(&str, Call)] = &[
    ("messages.list", |mail, _| {
        let page = mail.read("messages.list", &json!({"limit": 5}));
        page.unwrap().reply
    }),
    ("messages.get", |mail, id| {
        mail.read("messages.get", &json!({"id": id})).unwrap().reply
    }),
    ("mail_address_new", |mail, _| mail.check(None).reply),
    #[cfg(mail_address_reviewed)]
    ("the mail that a reply answers", |mail, id| {
        let worker = mail.worker();
        let reader = Reader {
            worker: &worker,
            guard: None,
            address: ADDRESS,
            grant: GrantDigest::new("a test", ADDRESS, 1),
            call_end: None,
            limits: Limits::default(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        match runtime.block_on(reader.original(id, |_, _| ())) {
            Ok(_) => json!({"found": true}),
            Err(error) => error.reply(),
        }
    }),
];

/// Such a Mail doesn't refuse: every wait for it lasts until its own limit, and
/// the wait for macOS's answer about the permission has none.
#[test]
fn a_mail_that_uses_up_the_time_of_a_call_is_told_as_what_it_is() {
    let restart = ("mail_restart_needed", None);
    let slow = ("mail_unavailable", Some("timeout"));
    std::thread::scope(|scope| {
        for (what, call) in CALLS {
            for (blocked, state, expected) in [(64, 0x11, restart), (5, 0, slow)] {
                scope.spawn(move || {
                    let rig = rig(vec![letter("a", 1, 10)]);
                    let raw = Arc::clone(&rig.raw);
                    let worker = MailWorker::start(rig.source).unwrap();
                    let mail = MailOfAddress::new(worker, ADDRESS).unwrap();
                    let page = mail.read("messages.list", &json!({"limit": 1}));
                    let page = page.unwrap().reply;
                    let id = page["items"][0]["id"].as_str().unwrap();
                    let asked = raw.states.load(Ordering::SeqCst);
                    {
                        let mut mail = raw.mail.lock().unwrap();
                        mail.unresponsive = Some(1);
                        mail.threads = vec![(1, Threads { blocked, state })];
                        mail.events.clear();
                    }
                    for again in [false, true] {
                        let reply = call(&mail, id);
                        let told = (reply["outcome"].as_str().unwrap(), reply["reason"].as_str());
                        assert_eq!(told, expected, "{what}, again: {again}");
                    }
                    // Mail isn't asked a second time, and only one thread waits
                    // for macOS.
                    let events = std::mem::take(&mut raw.mail.lock().unwrap().events);
                    assert_eq!(events, [Event::Inboxes], "{what}");
                    assert_eq!(raw.states.load(Ordering::SeqCst), asked + 1, "{what}");

                    // The restarted Mail is read, however long the old one was silent.
                    if expected == restart {
                        raw.mail.lock().unwrap().process = 2;
                        let reply = call(&mail, id);
                        assert!(reply.get("outcome").is_none(), "{what}: {reply}");
                    }
                    raw.mail.lock().unwrap().unresponsive = None;
                });
            }
        }
    });
}

/// The limit can be reached while Mail is left alone.
#[test]
fn a_pause_neither_hides_the_limit_nor_outlasts_the_restart() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    silent(&rig, 40, 0);
    assert_eq!(rig.newest(9).err(), Some(TIMED_OUT));
    rig.events();
    silent(&rig, 64, 0x11);
    assert_eq!(rig.newest(9).err(), Some(SourceError::RestartNeeded));
    assert_eq!(rig.events(), []);
    rig.change(|mail| mail.process = 2);
    assert_eq!(numbers(&rig.newest(9).unwrap()), [Some(1)]);
}

#[test]
fn events_get_their_own_limit_and_none_is_sent_without_time_for_it() {
    let mut rig = rig((1..=9).map(|number| letter("a", number, 10)).collect());
    rig.newest(9).unwrap();
    for (event, limit) in rig.raw.limits.lock().unwrap().iter() {
        let one_mail = matches!(event, Event::Fact(..));
        let expected = Duration::from_secs(if one_mail { 2 } else { 5 });
        assert_eq!(*limit, expected, "{event:?}");
    }
    rig.events();
    let all = query(Direction::NewestFirst, 9);
    let result = rig
        .source
        .page(all, Instant::now() + Duration::from_millis(400));
    assert_eq!(result.err(), Some(SourceError::Deadline));
    assert_eq!(rig.events(), []);
    // Enough for a small event, but not for one about the whole inbox.
    let result = rig
        .source
        .page(all, Instant::now() + Duration::from_millis(1_500));
    assert_eq!(result.err(), Some(SourceError::Deadline));
    assert_eq!(rig.events(), [Event::Inboxes]);
    assert_eq!(rig.pauses.load(Ordering::Relaxed), 0);
}

/// Mail is only left alone if it had enough time to answer.
#[test]
fn an_event_cut_short_by_the_questions_own_time_starts_no_pause() {
    let mut rig = rig((1..=9)
        .map(|number| letter("a", number, 10 + number as i64))
        .collect());
    let all = query(Direction::NewestFirst, 9);
    for (unanswered, looked_at) in [
        (Event::Inboxes, None),
        (Event::Fact(8, Fact::Junk), Some(1)),
    ] {
        rig.hook(move |event, _| (*event == unanswered).then_some(EventError::TimedOut));
        let page = rig
            .source
            .page(all, Instant::now() + Duration::from_millis(2_900));
        assert_eq!(page.as_ref().ok().map(Page::looked_at), looked_at);
        assert_eq!(rig.pauses.load(Ordering::Relaxed), 0);
    }
    // With all the time that an event about the inboxes can have, it does.
    rig.hook(|event, _| (*event == Event::Inboxes).then_some(EventError::TimedOut));
    assert_eq!(rig.newest(9).err(), Some(TIMED_OUT));
    assert_eq!(rig.pauses.load(Ordering::Relaxed), 1);
}

#[test]
fn a_page_without_time_for_all_its_mail_ends_earlier_and_goes_on() {
    let mut rig = rig((1..=9).map(|number| letter("a", number, 10)).collect());
    rig.newest(9).unwrap();
    // With each event this slow, the time ends in the middle of the page.
    rig.hook(|event, _| {
        if matches!(event, Event::Fact(..)) {
            std::thread::sleep(Duration::from_millis(100));
        }
        None
    });
    let deadline = Instant::now() + Duration::from_millis(2_600);
    let all = query(Direction::NewestFirst, 9);
    let page = rig.source.page(all, deadline).unwrap();
    assert!((1..9).contains(&page.looked_at()), "{}", page.looked_at());
    let progress = page.progress(page.looked_at()).unwrap();
    assert!(!progress.end);
    let last = page.entries().last().unwrap().position();
    assert_eq!(progress.position, last);
}

#[test]
fn errors_of_a_whole_question_keep_their_meaning() {
    for (error, expected) in [
        (EventError::Os(-1743), SourceError::OsStatus(-1743)),
        (EventError::Os(-1744), SourceError::OsStatus(-1744)),
        (EventError::Os(-609), SourceError::OsStatus(-609)),
        (EventError::Unreadable, SourceError::Internal),
        (EventError::Restarted, SourceError::Restarted),
    ] {
        let mut rig = rig(vec![letter("a", 1, 10), letter("b", 2, 10)]);
        // The first account has answered by then.
        rig.hook(move |event, _| (*event == numbered("b")).then_some(error));
        assert_eq!(rig.newest(9).err(), Some(expected));
        assert_eq!(rig.pauses.load(Ordering::Relaxed), 0);
    }

    let mut rig = rig(vec![letter("a", 1, 10)]);
    rig.change(|mail| mail.process = 0);
    assert_eq!(rig.newest(9).err(), Some(SourceError::NotRunning));
    assert_eq!(rig.events(), []);
}

#[test]
fn a_mail_that_quits_while_it_is_asked_is_no_reason_for_a_pause() {
    for error in [EventError::TimedOut, EventError::Os(-609)] {
        let mut rig = rig(vec![letter("a", 1, 10)]);
        rig.hook(move |event, mail| {
            (*event == numbered("a") && mail.process == 1).then(|| {
                mail.process = 2;
                error
            })
        });
        assert_eq!(rig.newest(9).err(), Some(SourceError::Restarted));
        assert_eq!(rig.pauses.load(Ordering::Relaxed), 0);
        assert_eq!(numbers(&rig.newest(9).unwrap()), [Some(1)]);
    }
}

#[test]
fn a_sender_is_split_at_its_last_bracket() {
    for (text, name, address) in [
        (
            "Ada Sample <ada@example.com>",
            Some("Ada Sample"),
            "ada@example.com",
        ),
        ("ada@example.com", None, "ada@example.com"),
        ("<ada@example.com>", None, "ada@example.com"),
        (
            "\"Sample, Ada\" <ada@example.com>",
            Some("Sample, Ada"),
            "ada@example.com",
        ),
        (
            "you <billing@example.com> <ada@example.com>",
            Some("you <billing@example.com>"),
            "ada@example.com",
        ),
    ] {
        let address_found = sender(text.into()).unwrap();
        assert_eq!(address_found.name.as_deref(), name, "{text}");
        assert_eq!(address_found.address, address, "{text}");
    }
    assert!(sender("  ".into()).is_none());
}

#[test]
fn an_original_comes_with_its_headers_its_server_and_what_mail_does_with_a_quote() {
    let mut mail = letter("a", 1, 10);
    mail.message_id = "<1@example.com>";
    mail.headers = "From: Ada <ada@example.com>";
    let mut rig = rig(vec![mail, letter("b", 2, 20)]);
    let original_of = |rig: &mut Rig, number| {
        let found = rig.source.original(by_number(number), ADDRESS, soon());
        found.unwrap()
    };
    let original = original_of(&mut rig, 1).unwrap();
    assert_eq!(
        original.mail.key.message_id.as_deref(),
        Some("<1@example.com>")
    );
    assert_eq!(original.mail.key.received_second, 10);
    assert_eq!(original.mail.to[0].address, ADDRESS);
    assert_eq!(original.sender.as_deref(), Some("Ada <ada@example.com>"));
    assert_eq!(original.subject.as_deref(), Some("Hello"));
    let headers = original.headers.as_deref();
    assert_eq!(headers, Some("From: Ada <ada@example.com>"));
    assert_eq!(original.replied_to, Some(true));
    assert_eq!(original.server.as_deref(), Some("imap.a.example.com"));
    assert!(!original.quoted);

    // Nothing of the text is read, and nothing of a mail that isn't listed.
    let events = rig.events();
    let text = [Fact::Content, Fact::Source, Fact::Size];
    let read = |fact: &Fact| events.contains(&Event::Fact(1, *fact));
    assert!(!text.iter().any(read));
    assert!(original_of(&mut rig, 2).is_none());
    assert_eq!(rig.lists(), [Event::Inboxes, numbered("a"), Event::Inboxes]);
}

#[test]
fn an_original_with_facts_that_mail_does_not_tell_can_still_be_answered() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    let original = |rig: &mut Rig| rig.source.original(by_number(1), ADDRESS, soon());
    rig.hook(|event, _| match event {
        Event::Fact(1, Fact::Headers) | Event::Quotes => Some(EventError::Unreadable),
        Event::Fact(1, Fact::WasRepliedTo) | Event::Server(_) => Some(EventError::Gone),
        _ => None,
    });
    let found = original(&mut rig).unwrap().unwrap();
    assert_eq!(found.headers, None);
    assert_eq!(found.replied_to, None);
    assert_eq!(found.server, None);
    assert!(found.quoted, "rather told than not told");

    // Without its sender the mail counts as unreadable, and a Mail that stops
    // answering fails the question.
    rig.hook(|event, _| (*event == Event::Fact(1, Fact::Sender)).then_some(EventError::Unreadable));
    assert!(original(&mut rig).unwrap().is_none());
    rig.hook(|event, _| matches!(event, Event::Server(_)).then_some(EventError::TimedOut));
    assert_eq!(original(&mut rig).err(), Some(ReadError::Source(TIMED_OUT)));
}

/// A mail for somebody else, and a junk mail for this address.
fn hidden() -> [Letter; 2] {
    let mut other = letter("a", 1, 10);
    other.to = vec![("other@example.com", None)];
    let mut junk = letter("a", 1, 10);
    junk.junk = true;
    [other, junk].map(|hidden| Letter {
        message_id: "x",
        ..hidden
    })
}

#[test]
fn of_a_hidden_mail_only_its_junk_status_and_recipients_are_read() {
    let by_message_id = || Lookup::MessageId {
        account: "a".into(),
        message_id: "x".into(),
        received_second: 10,
    };
    let visibility = [Fact::Junk, Fact::ToAddresses, Fact::CcAddresses];
    let seen = |rig: &Rig| -> Vec<_> {
        let facts = rig.events().into_iter().filter_map(|event| match event {
            Event::Fact(_, fact) => Some(fact),
            _ => None,
        });
        facts.collect()
    };
    for hidden in hidden() {
        let mut rig = rig(vec![hidden]);
        for lookup in [by_number(1), by_message_id()] {
            assert!(rig.source.one(lookup, ADDRESS, soon()).unwrap().is_none());
            assert_eq!(seen(&rig), visibility);
        }
        for lookup in [by_number(1), by_message_id()] {
            let original = rig.source.original(lookup, ADDRESS, soon());
            assert!(original.unwrap().is_none());
            assert_eq!(seen(&rig), visibility);
        }
        // An id with another second names no mail at all.
        rig.change(|mail| {
            mail.process = 2;
            mail.letters[0].date = Some(11);
        });
        assert!(rig.one(1).is_none());
        assert_eq!(seen(&rig), []);
    }
}

/// The hidden mail has the same Message-ID, so it would be a second match.
#[test]
fn a_hidden_copy_does_not_keep_a_mail_from_being_found() {
    for hidden in hidden() {
        let visible = Letter {
            message_id: "x",
            ..letter("a", 2, 10)
        };
        let mut rig = rig(vec![hidden, visible]);
        let lookup = Lookup::MessageId {
            account: "a".into(),
            message_id: "x".into(),
            received_second: 10,
        };
        let found = rig.source.one(lookup, ADDRESS, soon()).unwrap().unwrap();
        assert_eq!(found.details.mail.key.number, 2);
    }
}

#[test]
fn a_hidden_mail_that_is_answered_too_slowly_is_not_found_either() {
    for hidden in hidden() {
        for (slow, gone) in [
            (Fact::Junk, false),
            (Fact::CcAddresses, false),
            (Fact::Junk, true),
        ] {
            let visible = Letter {
                message_id: "x",
                ..letter("a", 1, 10)
            };
            let rig = rig(vec![visible]);
            let raw = Arc::clone(&rig.raw);
            let pauses = Arc::clone(&rig.pauses);
            let mail = MailOfAddress::new(MailWorker::start(rig.source).unwrap(), ADDRESS).unwrap();
            let page = mail.read("messages.list", &json!({"limit": 1}));
            let id = page.unwrap().reply["items"][0]["id"].take();
            {
                let mut mail = raw.mail.lock().unwrap();
                mail.letters = if gone { vec![] } else { vec![hidden.clone()] };
                mail.hook = Some(Box::new(move |event, _| {
                    (*event == Event::Fact(1, slow)).then_some(EventError::TimedOut)
                }));
            }
            let reply = mail.read("messages.get", &json!({"id": id})).unwrap().reply;
            assert_eq!(reply, json!({"outcome": "mail_not_found"}));
            // Another answer to the next call would tell that there was a silence.
            assert_eq!(pauses.load(Ordering::Relaxed), 0);
        }
    }
}

#[test]
fn a_visible_mail_that_is_answered_too_slowly_is_not_called_missing() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    for slow in [Fact::MessageId, Fact::AttachmentNames, Fact::Source] {
        rig.hook(move |event, _| (*event == Event::Fact(1, slow)).then_some(EventError::TimedOut));
        let error = rig.source.one(by_number(1), ADDRESS, soon()).err();
        let error = error.unwrap().reply();
        assert_eq!(problem(&error), TIMEOUT, "{slow:?}");
    }
}

/// Runs whole calls against a fake Mail, and lets time pass between them.
struct Calls {
    mail: MailOfAddress,
    raw: Arc<Fake>,
    skipped: Arc<AtomicU64>,
}

impl Calls {
    /// Mail never tells the recipients of the mail with the number 2.
    fn with_a_slow_mail(letters: Vec<Letter>) -> Self {
        Self::with_a_slow_fact(letters, Fact::ToAddresses)
    }

    /// Mail never tells this fact of the mail with the number 2.
    fn with_a_slow_fact(letters: Vec<Letter>, fact: Fact) -> Self {
        let rig = rig(letters);
        rig.hook(move |event, _| (*event == Event::Fact(2, fact)).then_some(EventError::TimedOut));
        Self {
            raw: Arc::clone(&rig.raw),
            skipped: Arc::clone(&rig.source.skipped),
            mail: MailOfAddress::new(MailWorker::start(rig.source).unwrap(), ADDRESS).unwrap(),
        }
    }

    /// Long enough for another silence to count.
    fn let_time_pass(&self) {
        self.skipped.fetch_add(60, Ordering::SeqCst);
    }

    /// Whether Mail was asked about the slow mail since the last call.
    fn asked_about_it(&self) -> bool {
        let events = std::mem::take(&mut self.raw.mail.lock().unwrap().events);
        events
            .iter()
            .any(|event| matches!(event, Event::Fact(2, _)))
    }
}

const TIMEOUT: (Option<&str>, Option<&str>) = (Some("mail_unavailable"), Some("timeout"));

fn problem(reply: &serde_json::Value) -> (Option<&str>, Option<&str>) {
    (reply["outcome"].as_str(), reply["reason"].as_str())
}

#[test]
fn a_check_keeps_its_progress_and_steps_over_a_mail_that_mail_never_answers_for() {
    let now = i64::try_from(crate::wall_clock_ms() / 1_000).unwrap();
    let letters = (1..=3).map(|number| letter("a", number, now - 400 + 100 * number as i64));
    let calls = Calls::with_a_slow_mail(letters.collect());
    let found = |reply: &serde_json::Value| (reply["count"].as_u64(), reply["more"].as_bool());

    let first = calls.mail.check(None).reply;
    assert_eq!(found(&first), (Some(0), Some(true)));
    assert!(first.get("skipped").is_none(), "{first}");
    // Nothing is passed in this call.
    calls.let_time_pass();
    let cursor = first["cursor"].as_str();
    assert_eq!(problem(&calls.mail.check(cursor).reply), TIMEOUT);
    assert!(calls.asked_about_it());
    calls.let_time_pass();
    let rest = calls.mail.check(cursor).reply;
    assert_eq!(found(&rest), (Some(0), Some(false)));
    assert_eq!(rest["skipped"], 1);

    let fourth = letter("a", 4, now - 10);
    calls.raw.mail.lock().unwrap().letters.push(fourth);
    let new = calls.mail.check(rest["cursor"].as_str()).reply;
    assert_eq!(found(&new), (Some(1), Some(false)));
    assert_eq!(new["skipped"], 1);
    assert!(!calls.asked_about_it());

    // A day later it gets another chance.
    calls.skipped.fetch_add(24 * 60 * 60, Ordering::SeqCst);
    calls.mail.check(None);
    assert!(calls.asked_about_it());
}

#[test]
fn a_list_keeps_its_progress_and_steps_over_the_same_mail() {
    let mut letters: Vec<_> = (1..=3)
        .map(|number| letter("a", number, 10 * number as i64))
        .collect();
    letters[2].to = vec![("other@example.com", None)];
    let calls = Calls::with_a_slow_mail(letters);
    let list = |cursor: &serde_json::Value| {
        let mut input = json!({"limit": 5});
        if cursor.is_string() {
            input["cursor"] = cursor.clone();
        }
        calls.mail.read("messages.list", &input).unwrap().reply
    };
    let dates = |reply: &serde_json::Value| -> Vec<_> {
        let items = reply["items"].as_array().unwrap();
        items.iter().map(|item| item["date_ms"].as_i64()).collect()
    };
    let first = list(&json!(null));
    assert_eq!(dates(&first), []);
    assert!(first.get("skipped").is_none(), "{first}");
    calls.let_time_pass();
    assert_eq!(problem(&list(&first["next_cursor"])), TIMEOUT);
    calls.let_time_pass();
    let rest = list(&first["next_cursor"]);
    assert_eq!(dates(&rest), [Some(10_000)]);
    assert!(rest.get("next_cursor").is_none(), "{rest}");
    assert_eq!(rest["skipped"], 1);
}

/// Then the silence says nothing about the mail, however often it comes.
#[test]
fn a_mail_that_quits_or_is_silent_for_everybody_marks_no_mail_as_slow() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    for run in 1..=3 {
        rig.hook(|event, mail| {
            let silent = matches!(event, Event::Fact(..));
            mail.process += u32::from(silent);
            silent.then_some(EventError::TimedOut)
        });
        assert_eq!(rig.newest(9).err(), Some(SourceError::Restarted), "{run}");
        rig.source.skipped.fetch_add(15 * 60, Ordering::SeqCst);
    }
    for _ in 1..=3 {
        let threads = Threads {
            blocked: 64,
            state: 0x11,
        };
        rig.change(|mail| {
            mail.process += 1;
            mail.threads = vec![(mail.process, threads)];
        });
        rig.hook(|event, _| matches!(event, Event::Fact(..)).then_some(EventError::TimedOut));
        assert_eq!(rig.newest(9).err(), Some(SourceError::RestartNeeded));
        rig.source.skipped.fetch_add(15 * 60, Ordering::SeqCst);
    }
    rig.change(|mail| {
        mail.process += 1;
        mail.hook = None;
    });
    assert_eq!(numbers(&rig.newest(9).unwrap()), [Some(1)]);
}

/// Only its text is slow, so the Fonso hears of the mail all the same.
#[test]
fn a_mail_with_a_slow_text_stays_in_the_list_and_in_the_count() {
    for slow in [Fact::Size, Fact::Source, Fact::Content, Fact::Headers] {
        let now = i64::try_from(crate::wall_clock_ms() / 1_000).unwrap();
        let mut mail = letter("a", 2, now - 100);
        // Then Mail is asked for all four.
        mail.source = Some("Content-Type: text/plain; charset=utf-7\n\nx");
        let calls = Calls::with_a_slow_fact(vec![], slow);
        let before = calls.mail.check(None).reply;
        calls.raw.mail.lock().unwrap().accounts = vec!["a"];
        calls.raw.mail.lock().unwrap().letters = vec![mail];
        let list = || {
            let list = calls.mail.read("messages.list", &json!({"limit": 5}));
            list.unwrap().reply
        };
        let id = list()["items"][0]["id"].take();
        let get = || {
            let read = calls.mail.read("messages.get", &json!({"id": id}));
            read.unwrap().reply
        };
        for _ in 0..2 {
            assert_eq!(problem(&get()), TIMEOUT, "{slow:?}");
            calls.let_time_pass();
        }

        let list = list();
        assert_eq!(list["items"][0]["id"], id, "{slow:?}");
        assert!(list.get("skipped").is_none(), "{list}");
        let new = calls.mail.check(before["cursor"].as_str()).reply;
        assert_eq!(new["count"], 1, "{slow:?}");
        assert!(new.get("skipped").is_none(), "{new}");
        calls.raw.mail.lock().unwrap().events.clear();
        let item = get()["item"].take();
        assert_eq!(item["subject"], "Hello", "{slow:?}");
        assert_eq!(item["body"], json!(null));
        assert_eq!(item["body_state"], "undecodable");
        let events = std::mem::take(&mut calls.raw.mail.lock().unwrap().events);
        for text in [Fact::Size, Fact::Source, Fact::Content, Fact::Headers] {
            assert!(!events.contains(&Event::Fact(2, text)), "{slow:?}");
        }

        // A day later Mail is asked for it again.
        calls.skipped.fetch_add(24 * 60 * 60, Ordering::SeqCst);
        assert_eq!(problem(&get()), TIMEOUT, "{slow:?}");
    }
}

/// A reply can do without knowing whether the mail was answered.
#[test]
fn a_mail_whose_answer_is_slow_can_still_be_read_and_answered() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    rig.hook(|event, _| {
        (*event == Event::Fact(1, Fact::WasRepliedTo)).then_some(EventError::TimedOut)
    });
    let original = |rig: &mut Rig| rig.source.original(by_number(1), ADDRESS, soon());
    for _ in 0..2 {
        assert!(original(&mut rig).is_err());
        rig.source.skipped.fetch_add(15 * 60, Ordering::SeqCst);
    }
    let found = original(&mut rig).unwrap().unwrap();
    assert_eq!(found.replied_to, None);
    assert!(found.headers.is_some());
    assert_eq!(rig.one(1).unwrap().body.as_deref(), Some("Text"));
    assert_eq!(numbers(&rig.newest(9).unwrap()), [Some(1)]);
}

/// Each costs two calls that end at it, a minute apart. All other questions are
/// answered meanwhile.
#[test]
fn ten_slow_mails_in_a_row_hold_up_only_their_page_and_for_two_minutes_each() {
    let mut rig = rig((1..=10).map(|number| letter("a", number, 10)).collect());
    rig.hook(|event, _| matches!(event, Event::Fact(..)).then_some(EventError::TimedOut));
    let mut minutes = 0;
    while !rig.newest(20).is_ok_and(|page| page.looked_at() == 10) {
        rig.source.skipped.fetch_add(60, Ordering::SeqCst);
        minutes += 1;
        assert!(minutes < 24 * 60, "the page never gets past them");
    }
    assert_eq!(minutes, 20);
    assert_eq!(rig.pauses.load(Ordering::Relaxed), 0);
}

/// Mail tells who the mail is for, but not this one fact that a list shows.
#[test]
fn a_mail_with_slow_details_is_counted_as_new_and_as_skipped_but_is_not_missing() {
    let details = [
        Fact::AttachmentNames,
        Fact::Sender,
        Fact::Subject,
        Fact::Read,
        Fact::ToNames,
        Fact::CcNames,
    ];
    for slow in details {
        let now = i64::try_from(crate::wall_clock_ms() / 1_000).unwrap();
        let calls = Calls::with_a_slow_fact(vec![], slow);
        let before = calls.mail.check(None).reply;
        {
            let mut mail = calls.raw.mail.lock().unwrap();
            mail.accounts = vec!["a"];
            mail.letters = vec![letter("a", 1, now - 200), letter("a", 2, now - 100)];
        }
        let key = MailKey {
            account: "a".into(),
            number: 2,
            received_second: now - 100,
            message_id: None,
        };
        let id = MailId::mint(&key).unwrap();
        let get = || {
            let read = calls.mail.read("messages.get", &json!({"id": id}));
            read.unwrap().reply
        };
        for _ in 0..2 {
            assert_eq!(problem(&get()), TIMEOUT, "{slow:?}");
            calls.let_time_pass();
        }

        let new = calls.mail.check(before["cursor"].as_str()).reply;
        assert_eq!(new["count"], 2, "{slow:?}");
        assert!(new.get("skipped").is_none(), "{new}");
        let list = calls.mail.read("messages.list", &json!({"limit": 5}));
        let list = list.unwrap().reply;
        assert_eq!(list["items"].as_array().unwrap().len(), 1, "{list}");
        assert_eq!(list["skipped"], 1, "{slow:?}");

        // Mail isn't asked for its details again, and it isn't called missing.
        calls.raw.mail.lock().unwrap().events.clear();
        assert_eq!(problem(&get()), TIMEOUT, "{slow:?}");
        let events = std::mem::take(&mut calls.raw.mail.lock().unwrap().events);
        assert!(!details
            .iter()
            .any(|fact| events.contains(&Event::Fact(2, *fact))));
        // For somebody else it is missing as before.
        calls.raw.mail.lock().unwrap().letters[1].to = vec![("other@example.com", None)];
        assert_eq!(get(), json!({"outcome": "mail_not_found"}), "{slow:?}");
    }
}

/// Mail answers each event about such a mail in time, but there are too many of them.
#[tokio::test]
async fn mails_whose_details_take_long_together_never_hold_a_list_at_the_same_place() {
    let rig = rig((1..=5)
        .map(|number| letter("a", number, 10 * number as i64))
        .collect());
    rig.hook(|event, _| {
        if let Event::Fact(number, fact) = event {
            if slow::Part::of(*fact) == slow::Part::Details {
                // The six facts of the third one don't fit into any question.
                let slow = if *number == 3 { 500 } else { 150 };
                std::thread::sleep(Duration::from_millis(slow));
            }
        }
        None
    });
    let worker = MailWorker::start(rig.source).unwrap();
    let limits = Limits {
        question: Duration::from_secs(3),
        ..Limits::default()
    };
    let reader = Reader {
        worker: &worker,
        guard: None,
        address: ADDRESS,
        grant: GrantDigest::new("a test", ADDRESS, 1),
        call_end: None,
        limits,
    };
    let list = Request::List {
        cursor: None,
        limit: 5,
    };
    let reply = list.run(&reader).await.unwrap();
    let items = reply["items"].as_array().unwrap();
    let dates: Vec<_> = items.iter().map(|item| item["date_ms"].as_i64()).collect();
    let expected = [50_000, 40_000, 20_000, 10_000].map(Some);
    assert_eq!(dates, expected, "{reply}");
    assert_eq!(reply["skipped"], 1);
    assert!(reply.get("next_cursor").is_none(), "{reply}");
}

#[test]
fn a_reply_to_a_mail_with_slow_details_is_told_that_mail_did_not_answer() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    rig.hook(|event, _| (*event == Event::Fact(1, Fact::Sender)).then_some(EventError::TimedOut));
    for _ in 0..3 {
        let found = rig.source.original(by_number(1), ADDRESS, soon());
        let expected = ReadError::Source(SourceError::Deadline);
        assert_eq!(found.err(), Some(expected));
        rig.source.skipped.fetch_add(60, Ordering::SeqCst);
    }
}

/// Mail refuses the question or names another number of names than addresses.
#[test]
fn a_listed_mail_that_mail_cannot_tell_about_is_unreadable_and_not_gone() {
    let mut rig = rig(vec![letter("a", 1, 10), letter("a", 2, 20)]);
    let keys = rig.keys();
    for (fact, error) in [
        (Fact::Subject, EventError::Unreadable),
        (Fact::AttachmentNames, EventError::Gone),
        (Fact::Junk, EventError::Unreadable),
    ] {
        rig.hook(move |event, _| (*event == Event::Fact(1, fact)).then_some(error));
        let found = rig.source.details(&keys, ADDRESS, soon()).unwrap();
        assert!(
            matches!(found[..], [Found::Mail(_), Found::Unreadable]),
            "{fact:?}"
        );
    }
}

/// With a very large inbox, a check has no time for all three answers.
#[test]
fn what_an_unfinished_question_learned_of_an_inbox_lets_the_next_one_finish() {
    let [inboxes, numbers_of_a] = [Event::Inboxes, numbered("a")];
    let ask = |rig: &mut Rig| {
        rig.source.pause.end_now();
        rig.events();
        let page = rig.newest(9).map(|page| numbers(&page));
        (page, rig.lists())
    };
    // Mail is silent at the times, or when it is asked for the numbers again.
    for (silent, silent_at, left) in [
        (dated("a"), 1, vec![dated("a"), numbers_of_a.clone()]),
        (numbers_of_a.clone(), 2, vec![numbers_of_a.clone()]),
    ] {
        for arrived in [false, true] {
            let mut rig = rig(vec![letter("a", 1, 10)]);
            let (silent, mut asked) = (silent.clone(), 0);
            rig.hook(move |event, _| {
                asked += u32::from(*event == silent);
                (*event == silent && asked == silent_at).then_some(EventError::TimedOut)
            });
            assert_eq!(rig.newest(9).err(), Some(TIMED_OUT));
            if !arrived {
                let mut expected = vec![inboxes.clone()];
                expected.extend(left.clone());
                expected.push(inboxes.clone());
                assert_eq!(ask(&mut rig), (Ok(vec![Some(1)]), expected));
                continue;
            }
            // The times belong to other numbers now, so all is asked again.
            rig.change(|mail| mail.letters.insert(0, letter("a", 2, 20)));
            let (page, lists) = ask(&mut rig);
            assert_eq!(page, Ok(vec![Some(2), Some(1)]));
            assert!(lists.ends_with(&[dated("a"), numbers_of_a.clone(), inboxes.clone()]));
        }
    }
}

#[test]
fn a_source_that_starts_anew_knows_nothing_any_more() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    rig.newest(9).unwrap();
    rig.hook(|event, _| (*event == Event::Inboxes).then_some(EventError::TimedOut));
    assert_eq!(rig.newest(9).err(), Some(TIMED_OUT));
    rig.hook(|_, _| None);
    rig.source.start_anew();
    rig.events();
    assert_eq!(numbers(&rig.newest(9).unwrap()), [Some(1)]);
    assert!(rig.lists().contains(&dated("a")));
    // The count of the pauses goes on.
    rig.hook(|event, _| (*event == Event::Inboxes).then_some(EventError::TimedOut));
    assert_eq!(rig.newest(9).err(), Some(TIMED_OUT));
    assert_eq!(rig.pauses.load(Ordering::Relaxed), 2);
}

/// Nothing is asked about a mail that isn't there, so an error would tell that this
/// one is.
#[test]
fn no_error_of_the_question_who_a_mail_is_for_tells_that_the_mail_exists() {
    let by_message_id = || Lookup::MessageId {
        account: "a".into(),
        message_id: "x".into(),
        received_second: 10,
    };
    let lookups: [&dyn Fn() -> Lookup; 2] = [&|| by_number(1), &by_message_id];
    let mut letters = hidden().to_vec();
    letters.push(Letter {
        message_id: "x",
        ..letter("a", 1, 10)
    });
    let cases = letters
        .iter()
        .flat_map(|letter| lookups.map(|lookup| (letter, lookup)));
    for (letter, lookup) in cases {
        for error in [
            Some(EventError::NotRunning),
            Some(EventError::Restarted),
            Some(EventError::Os(-1743)),
            Some(EventError::Os(-609)),
            // The lists of the inboxes used up the time.
            None,
        ] {
            let mut rig = rig(vec![letter.clone()]);
            let deadline = match error {
                Some(_) => soon(),
                None => Instant::now() + Duration::from_secs(4),
            };
            let mut lists = 0;
            rig.hook(move |event, _| {
                lists += u32::from(*event == Event::Inboxes);
                if error.is_none() && *event == Event::Inboxes && lists == 2 {
                    let end = deadline - ANSWER_RESERVE - Duration::from_millis(200);
                    std::thread::sleep(end.saturating_duration_since(Instant::now()));
                }
                error.filter(|_| matches!(event, Event::Fact(..)))
            });
            let found = rig.source.one(lookup(), ADDRESS, deadline);
            assert_eq!(found.err(), Some(ReadError::NotFound), "{error:?}");
        }
    }
}

/// The pauses go on growing: only a question without an error shows that Mail
/// answers again.
#[test]
fn an_error_that_is_told_as_a_missing_mail_does_not_shorten_the_next_pause() {
    let mut rig = rig(vec![letter("a", 1, 10)]);
    let silent = |rig: &Rig| {
        rig.hook(|event, _| (*event == numbered("a")).then_some(EventError::TimedOut));
    };
    silent(&rig);
    assert_eq!(rig.newest(9).err(), Some(TIMED_OUT));
    rig.source.pause.end_now();
    rig.hook(|event, _| matches!(event, Event::Fact(..)).then_some(EventError::Os(-1743)));
    let found = rig.source.one(by_number(1), ADDRESS, soon());
    assert_eq!(found.err(), Some(ReadError::NotFound));
    silent(&rig);
    assert_eq!(rig.newest(9).err(), Some(TIMED_OUT));
    // The second pause lasts two minutes.
    rig.hook(|_, _| None);
    rig.source.skipped.fetch_add(90, Ordering::SeqCst);
    assert_eq!(rig.newest(9).err(), Some(SourceError::Deadline));
    rig.source.skipped.fetch_add(30, Ordering::SeqCst);
    assert_eq!(numbers(&rig.newest(9).unwrap()), [Some(1)]);
}
