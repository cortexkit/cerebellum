pub(in crate::mail_address) mod assigned;
pub(in crate::mail_address) mod source;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{atomic::AtomicUsize, Mutex},
};

use super::{
    super::assigned::accounts::Account,
    raw::{AccountReadError, Fact, Inbox, Value},
    *,
};

pub(crate) const ADDRESS: &str = "billing@example.com";
/// So much later than asked for a wait can end on a Mac.
const LATE: Duration = Duration::from_millis(100);

#[derive(Clone)]
pub(crate) struct Letter {
    pub(crate) account: &'static str,
    pub(crate) number: u64,
    pub(crate) date: Option<i64>,
    pub(crate) message_id: &'static str,
    pub(crate) junk: bool,
    pub(crate) to: Vec<(&'static str, Option<&'static str>)>,
    pub(crate) size: i64,
    pub(crate) source: Option<&'static str>,
    pub(crate) content: Option<&'static str>,
    pub(crate) headers: &'static str,
    pub(crate) missing_headers: bool,
}

pub(crate) fn letter(account: &'static str, number: u64, date: i64) -> Letter {
    Letter {
        account,
        number,
        date: Some(date),
        message_id: "",
        junk: false,
        to: vec![(ADDRESS, None)],
        size: 100,
        source: Some("Subject: Hello\n\nText"),
        content: Some("Shown"),
        headers: "Content-Type: text/plain",
        missing_headers: false,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AccountField {
    Name,
    Enabled,
    Addresses,
    IncomingServer,
    Kind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Event {
    AccountIds,
    AccountProperty(String, AccountField),
    Inboxes,
    Numbers(String),
    Dates(String),
    Fact(u64, Fact),
}

pub(crate) type Hook = Box<dyn FnMut(&Event, &mut Mail) -> Option<EventError> + Send>;

pub(crate) struct Mail {
    pub(crate) process: u32,
    pub(crate) accounts: Vec<&'static str>,
    pub(crate) assigned_accounts: Vec<Account>,
    pub(crate) assigned_places: Option<Vec<Option<&'static str>>>,
    pub(crate) restart_during_permission: bool,
    pub(crate) letters: Vec<Letter>,
    pub(crate) events: Vec<Event>,
    pub(crate) fact_overrides: BTreeMap<(u64, Fact), Value>,
    pub(crate) scan_clock: Option<Instant>,
    /// This run of Mail lets everybody wait: an event for all of its time, and
    /// macOS's answer about the permission as long as this is set, even when
    /// another run has begun.
    pub(crate) unresponsive: Option<u32>,
    /// What macOS answers. Without it, the thread that asks ends in a panic.
    pub(crate) permission: Option<State>,
    /// By the run of Mail. The number of another run can't be read.
    pub(crate) threads: Vec<(u32, Threads)>,
    /// Sees each event before it is answered, can change the mail and can let
    /// the event fail.
    pub(crate) hook: Option<Hook>,
}

pub(crate) struct Fake {
    pub(crate) mail: Mutex<Mail>,
    /// How often macOS was asked about the permission.
    pub(crate) states: AtomicUsize,
    pub(crate) limits: Mutex<Vec<(Event, Duration)>>,
}

pub(crate) struct Rig {
    pub(crate) raw: Arc<Fake>,
    pub(crate) source: AppleMail<Fake>,
    pub(crate) pauses: Arc<AtomicU64>,
}

pub(crate) fn rig(letters: Vec<Letter>) -> Rig {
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

pub(crate) fn some_text(text: &str) -> Value {
    Value::Text(Some(text.to_owned()))
}

impl RawMail for Fake {
    type Process = u32;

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
                Fact::CcAddresses => texts(vec![]),
                Fact::Sender => some_text("Ada <ada@example.com>"),
                Fact::Subject => some_text("Hello"),
                Fact::Size => Value::Number(mail.size),
                Fact::Source => Value::Text(mail.source.map(str::to_owned)),
                Fact::Content => Value::Text(mail.content.map(str::to_owned)),
                Fact::Headers if mail.missing_headers => Value::Text(None),
                Fact::Headers => some_text(mail.headers),
            })
        })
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

impl Rig {
    pub(crate) fn change(&self, change: impl FnOnce(&mut Mail)) {
        change(&mut self.raw.mail.lock().unwrap());
    }
}

pub(crate) fn numbered(account: &str) -> Event {
    Event::Numbers(account.into())
}

pub(crate) fn dated(account: &str) -> Event {
    Event::Dates(account.into())
}

pub(in crate::mail_address) fn silent_worker_fixture() -> impl MailSource {
    rig(Vec::new()).source
}
