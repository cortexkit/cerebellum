//! An in-memory Mail source, with no platform or operator state.

use std::{
    sync::{mpsc, Arc, Mutex},
    thread::{self, ThreadId},
    time::Instant,
};

use cerebellum_ability::items::{Address, BodyState};
use tokio::sync::{oneshot, watch};

use super::{
    page::{Direction, Entry},
    permission::MailPermission,
    visible::{is_visible, ReadError},
    *,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Question {
    State,
    Page,
    Details,
    One,
    Original,
}

struct Hold {
    question: Question,
    started: oneshot::Sender<(ThreadId, Instant)>,
    release: mpsc::Receiver<()>,
}

pub(crate) struct Held {
    pub started: oneshot::Receiver<(ThreadId, Instant)>,
    // Dropping the sender also lets the worker go when a test fails.
    pub release: mpsc::Sender<()>,
}

#[derive(Clone)]
pub(crate) struct Message {
    pub full: FullMail,
    pub inbox: bool,
    pub readable: bool,
    pub position_readable: bool,
    /// The inbox lists it, but Mail doesn't tell who it is for.
    pub passed_over: bool,
    /// The same for what a list shows of it. The mail is known to be visible.
    pub details_unreadable: bool,
    pub headers: Option<String>,
    pub replied_to: Option<bool>,
    /// The server name of the mail's account.
    pub server: Option<String>,
}

impl Message {
    pub(crate) fn new(account: &str, number: u64, received_second: i64, to: &str) -> Self {
        Self {
            full: FullMail {
                details: Details {
                    mail: InboxMail {
                        key: MailKey {
                            account: account.into(),
                            number,
                            received_second,
                            message_id: Some(format!("<{account}-{number}@example.com>")),
                        },
                        junk: false,
                        to: vec![Address {
                            name: None,
                            address: to.into(),
                        }],
                        cc: vec![],
                    },
                    from: Some(Address {
                        name: None,
                        address: "sender@example.com".into(),
                    }),
                    subject: Some(format!("Fictional subject {number}")),
                    read: false,
                    attachments: 0,
                },
                body: Some("Fictional text.".into()),
                body_state: BodyState::Ok,
                attachment_names: vec![],
            },
            inbox: true,
            readable: true,
            position_readable: true,
            passed_over: false,
            details_unreadable: false,
            headers: Some("From: sender@example.com\n".into()),
            replied_to: Some(false),
            server: Some("imap.example.com".into()),
        }
    }

    pub(crate) fn key(&self) -> &MailKey {
        &self.full.details.mail.key
    }

    pub(crate) fn position(&self) -> Position {
        self.full.details.mail.position()
    }
}

/// Stands for a text of a mail that a panic quotes.
const PRIVATE: &str = "a private text";

struct Data {
    state: State,
    messages: Vec<Message>,
    hold: Option<Hold>,
    questions: Vec<Question>,
    fail_page_at: Option<(String, SourceError)>,
    page_accounts: Vec<String>,
    quoted: bool,
    fail_original: Option<SourceError>,
    /// The next question of this kind panics.
    panic_at: Option<Question>,
    started_anew: usize,
}

#[derive(Clone)]
pub(crate) struct FakeMail(Arc<Mutex<Data>>);

impl FakeMail {
    pub(crate) fn new(messages: Vec<Message>) -> Self {
        Self(Arc::new(Mutex::new(Data {
            state: State::Ready,
            messages,
            hold: None,
            questions: vec![],
            fail_page_at: None,
            page_accounts: vec![],
            quoted: false,
            fail_original: None,
            panic_at: None,
            started_anew: 0,
        })))
    }

    pub(crate) fn replace(&self, messages: Vec<Message>) {
        self.0.lock().unwrap().messages = messages;
    }

    /// Change the first mail.
    pub(crate) fn change(&self, change: impl FnOnce(&mut Message)) {
        change(&mut self.0.lock().unwrap().messages[0]);
    }

    /// From now on no original can be read for a reply.
    pub(crate) fn fail_original(&self, error: SourceError) {
        self.0.lock().unwrap().fail_original = Some(error);
    }

    /// Mail's setting for the original below a reply.
    pub(crate) fn set_quoted(&self, quoted: bool) {
        self.0.lock().unwrap().quoted = quoted;
    }

    pub(crate) fn set_state(&self, state: State) {
        self.0.lock().unwrap().state = state;
    }

    pub(crate) fn questions(&self) -> Vec<Question> {
        self.0.lock().unwrap().questions.clone()
    }

    pub(crate) fn fail_page_at(&self, account: &str, error: SourceError) {
        self.0.lock().unwrap().fail_page_at = Some((account.into(), error));
    }

    pub(crate) fn page_accounts(&self) -> Vec<String> {
        self.0.lock().unwrap().page_accounts.clone()
    }

    pub(crate) fn panic_at_next(&self, question: Question) {
        self.0.lock().unwrap().panic_at = Some(question);
    }

    /// How often the source had to forget everything.
    pub(crate) fn started_anew(&self) -> usize {
        self.0.lock().unwrap().started_anew
    }

    pub(crate) fn hold_next(&self, question: Question) -> Held {
        let (started, observed) = oneshot::channel();
        let (release, latch) = mpsc::channel();
        let mut data = self.0.lock().unwrap();
        assert!(data.hold.is_none());
        data.hold = Some(Hold {
            question,
            started,
            release: latch,
        });
        Held {
            started: observed,
            release,
        }
    }

    /// The mail in the inbox that the lookup names, if it is readable, visible
    /// and the only one.
    fn found(&self, lookup: &Lookup, address: &str) -> Option<Message> {
        let data = self.0.lock().unwrap();
        let mut matches = data.messages.iter().filter(|message| {
            let key = message.key();
            message.inbox
                && match lookup {
                    Lookup::Number {
                        account,
                        number,
                        received_second,
                    } => {
                        &key.account == account
                            && &key.number == number
                            && &key.received_second == received_second
                    }
                    Lookup::MessageId {
                        account,
                        message_id,
                        received_second,
                    } => {
                        &key.account == account
                            && key.message_id.as_ref() == Some(message_id)
                            && &key.received_second == received_second
                    }
                }
        });
        matches
            .next()
            .filter(|m| m.readable && matches.next().is_none())
            .filter(|m| is_visible(&m.full.details.mail, address))
            .cloned()
    }

    fn asked(&self, question: Question, deadline: Instant) {
        let panics = {
            let mut data = self.0.lock().unwrap();
            data.panic_at.take_if(|at| *at == question).is_some()
        };
        assert!(!panics, "planted panic about {}", PRIVATE);
        let hold = {
            let mut data = self.0.lock().unwrap();
            data.questions.push(question);
            if data
                .hold
                .as_ref()
                .is_some_and(|hold| hold.question == question)
            {
                data.hold.take()
            } else {
                None
            }
        };
        if let Some(hold) = hold {
            let _ = hold.started.send((thread::current().id(), deadline));
            let _ = hold.release.recv_timeout(crate::test_support::HANG_GUARD);
        }
    }
}

/// Stands in for macOS's permission to control the fake Mail.
pub(crate) struct FakePermission {
    mail: FakeMail,
    /// How often the permission was read, and how often macOS asked.
    counts: watch::Sender<(usize, usize)>,
    answers: Mutex<mpsc::Receiver<State>>,
}

impl FakePermission {
    /// Each question stays open until the sender gives the state it leads to.
    pub(crate) fn new(mail: &FakeMail) -> (Arc<Self>, mpsc::Sender<State>) {
        let (answer, answers) = mpsc::channel();
        let permission = Self {
            mail: mail.clone(),
            counts: watch::Sender::new((0, 0)),
            answers: Mutex::new(answers),
        };
        (Arc::new(permission), answer)
    }

    pub(crate) fn counts(&self) -> (usize, usize) {
        *self.counts.borrow()
    }

    /// Wait until macOS has asked `count` times.
    pub(crate) async fn wait_for_question(&self, count: usize) {
        let mut counts = self.counts.subscribe();
        let asked = counts.wait_for(|(_, asked)| *asked >= count);
        tokio::time::timeout(crate::test_support::HANG_GUARD, asked)
            .await
            .expect("macOS must ask")
            .unwrap();
    }
}

impl MailPermission for FakePermission {
    fn state(&self) -> State {
        self.counts.send_modify(|(read, _)| *read += 1);
        self.mail.0.lock().unwrap().state
    }

    fn ask(&self) {
        self.counts.send_modify(|(_, asked)| *asked += 1);
        let answers = self.answers.lock().unwrap();
        if let Ok(state) = answers.recv_timeout(crate::test_support::HANG_GUARD) {
            self.mail.set_state(state);
        }
    }
}

impl MailSource for FakeMail {
    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_picker(
        &mut self,
        _: super::assigned::accounts::Loopback,
        _: Instant,
    ) -> super::assigned::Result<super::assigned::accounts::Inventory> {
        Err(super::assigned::Failure::Inventory)
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_page(
        &mut self,
        _: super::assigned::scan::Scan,
        _: super::assigned::accounts::Loopback,
        _: Instant,
    ) -> super::assigned::Result<super::assigned::scan::ScanPage> {
        Err(super::assigned::Failure::Inventory)
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_open(
        &mut self,
        _: super::assigned::open::Open,
        _: super::assigned::accounts::Loopback,
        _: Instant,
    ) -> super::assigned::open::OpenResult {
        super::assigned::open::OpenResult::Incomplete(super::assigned::Failure::Inventory)
    }

    #[cfg(test)]
    fn assigned_check(
        &mut self,
        _: super::assigned::Check,
        _: Instant,
    ) -> super::assigned::Result<usize> {
        Err(super::assigned::Failure::Inventory)
    }

    fn start_anew(&mut self) {
        self.0.lock().unwrap().started_anew += 1;
    }

    fn state(&mut self, deadline: Instant) -> Result<State, SourceError> {
        self.asked(Question::State, deadline);
        Ok(self.0.lock().unwrap().state)
    }

    fn page(&mut self, query: PageQuery, deadline: Instant) -> Result<Page, SourceError> {
        self.asked(Question::Page, deadline);
        let mut data = self.0.lock().unwrap();
        let mut accounts = std::collections::BTreeMap::<_, Vec<_>>::new();
        for message in data.messages.iter().filter(|message| message.inbox) {
            accounts
                .entry(message.key().account.clone())
                .or_default()
                .push(message.clone());
        }
        let mut candidates = Vec::new();
        for (account, messages) in accounts {
            data.page_accounts.push(account.clone());
            if let Some((_, error)) = data
                .fail_page_at
                .as_ref()
                .filter(|(name, _)| *name == account)
            {
                return Err(*error);
            }
            candidates.extend(
                messages
                    .into_iter()
                    .filter(|m| query.includes(m.position())),
            );
        }
        candidates.sort_by_key(Message::position);
        if query.direction == Direction::NewestFirst {
            candidates.reverse();
        }
        let exhausted = candidates.len() <= query.limit;
        candidates.truncate(query.limit);
        let resume = candidates.last().map(Message::position);
        let entries = candidates
            .into_iter()
            .map(|message| {
                if message.passed_over {
                    Entry::Unreadable(Some(message.position()))
                } else if message.readable {
                    Entry::Readable(message.full.details.mail)
                } else {
                    // The fake models a source that can advance past an item
                    // without being able to include its position in that slot.
                    Entry::Unreadable(message.position_readable.then(|| message.position()))
                }
            })
            .collect();
        Page::new(query, entries, exhausted, resume)
    }

    fn details(
        &mut self,
        keys: &[MailKey],
        address: &str,
        deadline: Instant,
    ) -> Result<Vec<Found<Details>>, SourceError> {
        self.asked(Question::Details, deadline);
        let data = self.0.lock().unwrap();
        Ok(keys
            .iter()
            .map(|key| {
                data.messages
                    .iter()
                    .find(|m| {
                        m.inbox
                            && m.readable
                            && is_visible(&m.full.details.mail, address)
                            && m.key().account == key.account
                            && m.key().number == key.number
                    })
                    .map_or(Found::Gone, |m| {
                        if m.details_unreadable {
                            Found::Unreadable
                        } else {
                            Found::Mail(m.full.details.clone())
                        }
                    })
            })
            .collect())
    }

    fn one(
        &mut self,
        lookup: Lookup,
        address: &str,
        deadline: Instant,
    ) -> Result<Option<FullMail>, ReadError> {
        self.asked(Question::One, deadline);
        Ok(self.found(&lookup, address).map(|message| message.full))
    }

    fn original(
        &mut self,
        lookup: Lookup,
        address: &str,
        deadline: Instant,
    ) -> Result<Option<Original>, ReadError> {
        self.asked(Question::Original, deadline);
        let (quoted, failure) = {
            let data = self.0.lock().unwrap();
            (data.quoted, data.fail_original)
        };
        if let Some(error) = failure {
            return Err(error.into());
        }
        Ok(self.found(&lookup, address).map(|message| {
            let details = message.full.details;
            // As Mail shows a sender.
            let sender = details.from.map(|from| match from.name {
                Some(name) => format!("{name} <{}>", from.address),
                None => from.address,
            });
            Original {
                mail: details.mail,
                sender,
                subject: details.subject,
                headers: message.headers,
                replied_to: message.replied_to,
                server: message.server,
                quoted,
            }
        }))
    }
}
