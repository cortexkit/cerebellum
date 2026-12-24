//! The mail of Apple Mail, read through Mail's own scripting interface.

mod asking;
mod inbox;
#[cfg(target_os = "macos")]
mod native;
mod pause;
pub(crate) mod raw;
#[cfg(test)]
mod tests;
mod text;

use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap},
    io,
    sync::{
        atomic::AtomicU64,
        mpsc::{self, RecvTimeoutError, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use cerebellum_ability::items::Address;

use self::{
    asking::{Asking, Facts, Wanted, TIMED_OUT},
    inbox::Kept,
    pause::Pause,
    raw::{EventError, Fact, Inbox, RawMail},
};
use super::{
    page::{Direction, Entry, Page, PageQuery},
    Details, FullMail, InboxMail, Lookup, MailKey, MailSource, Original, SourceError, State,
};
use crate::mail_threads::{note, Threads};

#[cfg(target_os = "macos")]
pub(super) use native::Native;

/// What decides whether a mail is visible. A page reads only this.
const PAGE_FACTS: &[Fact] = &[
    Fact::Junk,
    Fact::MessageId,
    Fact::ToAddresses,
    Fact::CcAddresses,
];
/// What a list reply needs of a mail whose page was just read. Only facts that
/// never change for one number are taken from the page.
const DETAILS_AFTER_PAGE: &[Fact] = &[
    Fact::Junk,
    Fact::ToNames,
    Fact::CcNames,
    Fact::Sender,
    Fact::Subject,
    Fact::Read,
    Fact::AttachmentNames,
];
const DETAILS: &[Fact] = &[
    Fact::Junk,
    Fact::MessageId,
    Fact::ToAddresses,
    Fact::CcAddresses,
    Fact::ToNames,
    Fact::CcNames,
    Fact::Sender,
    Fact::Subject,
    Fact::Read,
    Fact::AttachmentNames,
];
/// What a reply can't do without. Its other facts only decide what the person is
/// told about the mail.
const ORIGINAL: &[Fact] = &[
    Fact::Junk,
    Fact::MessageId,
    Fact::ToAddresses,
    Fact::CcAddresses,
    Fact::Sender,
    Fact::Subject,
];
/// What Mail calls an attachment that has no name.
const UNNAMED_ATTACHMENT: &str = "Mail Attachment";
/// Kept free at the end of a question. An event can wait for its answer as long
/// as the question has time, and what its silence means has to reach the caller
/// before that time is over. On a Mac, waits of 4 and 10 seconds ended about 0.1
/// seconds late.
const ANSWER_RESERVE: Duration = Duration::from_millis(300);
/// How long to wait until macOS tells whether this program may control Mail. That
/// takes milliseconds while Mail answers.
const STATE_LIMIT: Duration = Duration::from_secs(2);
/// The most mails received in one second that are asked for their Message-ID.
const SAME_SECOND: usize = 10;

/// Facts that never change while Mail uses the same number for a mail.
#[derive(Clone)]
struct Fixed {
    message_id: Option<String>,
    to: Vec<String>,
    cc: Vec<String>,
}

impl Fixed {
    fn take(facts: &mut Facts) -> Option<Self> {
        let addresses = |texts: Option<Vec<Option<String>>>| {
            // A recipient without an address, such as an empty group, is
            // nobody's address, but no reason to hide the mail from the others.
            Some(texts?.into_iter().map(Option::unwrap_or_default).collect())
        };
        Some(Self {
            message_id: message_id(facts)?,
            to: addresses(facts.texts(Fact::ToAddresses))?,
            cc: addresses(facts.texts(Fact::CcAddresses))?,
        })
    }
}

/// For a mail without a Message-ID, Mail answers with an empty text.
fn message_id(facts: &mut Facts) -> Option<Option<String>> {
    let message_id = facts.text(Fact::MessageId)?;
    Some(message_id.filter(|message_id| !message_id.is_empty()))
}

pub(crate) struct AppleMail<R: RawMail> {
    raw: Arc<R>,
    /// The run of Mail that everything below belongs to.
    process: Option<R::Process>,
    inboxes: BTreeMap<Inbox, Kept>,
    /// Of the page read last, for the `details` question that follows it.
    page: HashMap<(Inbox, u64), Fixed>,
    pause: Pause,
    /// The run of Mail that was silent because it answers no program any more.
    used_up: Option<R::Process>,
    /// The question for the permission that macOS hasn't answered yet, and the run
    /// of Mail it is about.
    asked_state: Option<(R::Process, mpsc::Receiver<State>)>,
    /// Set by a test to let the start of every thread fail, as it does when the
    /// computer has no room for another one.
    #[cfg(test)]
    no_threads: bool,
}

impl<R: RawMail> AppleMail<R> {
    /// `pauses` counts how often Mail was left alone because it didn't answer.
    pub(crate) fn new(raw: Arc<R>, pauses: Arc<AtomicU64>) -> Self {
        Self {
            raw,
            process: None,
            inboxes: BTreeMap::new(),
            page: HashMap::new(),
            pause: Pause::new(pauses),
            used_up: None,
            asked_state: None,
            #[cfg(test)]
            no_threads: false,
        }
    }

    fn start_thread(&self, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
        #[cfg(test)]
        if self.no_threads {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let thread = thread::Builder::new().name("mail-permission".into());
        thread.spawn(work).map(drop)
    }

    /// Whether macOS lets this program control Mail, or `Unknown` if macOS doesn't
    /// say in time.
    ///
    /// macOS has no time limit for this answer. For a Mail that answers no program
    /// it doesn't come, perhaps never. Waiting for it here would use up the call's
    /// time and then keep everybody from reading. So a thread of its own waits, at
    /// most one for each run of Mail. After `Unknown` the caller sends an event,
    /// which has a time limit, and its silence is looked into.
    fn state_in_time(&mut self, deadline: Instant) -> State {
        let started = Instant::now();
        let mail = self.raw.process(deadline).ok();
        let open = self.asked_state.take().filter(|(of, answer)| {
            // An answer that came after its caller had left may be old.
            Some(*of) == mail && matches!(answer.try_recv(), Err(TryRecvError::Empty))
        });
        let answer = match open {
            Some((_, answer)) => answer,
            None => {
                let (sender, answer) = mpsc::channel();
                let raw = Arc::clone(&self.raw);
                let asking = self.start_thread(move || {
                    // Nobody may be waiting any more.
                    let _ = sender.send(raw.state(deadline));
                });
                if asking.is_err() {
                    return State::Unknown;
                }
                answer
            }
        };
        let left = deadline.saturating_duration_since(Instant::now());
        let state = answer.recv_timeout(left.min(STATE_LIMIT));
        note(|| {
            let answered = if state.is_ok() {
                "answered"
            } else {
                "no answer"
            };
            let took = started.elapsed().as_millis();
            format!("macOS's permission for Mail: {answered} after {took} ms")
        });
        if state == Err(RecvTimeoutError::Timeout) {
            self.asked_state = mail.map(|mail| (mail, answer));
        }
        state.unwrap_or(State::Unknown)
    }

    /// Runs one question against the Mail that is running now.
    fn question<T>(
        &mut self,
        deadline: Instant,
        ask: impl FnOnce(&mut Self, &Asking<'_, R>) -> Result<T, SourceError>,
    ) -> Result<T, SourceError> {
        let raw = Arc::clone(&self.raw);
        let used_up = |mail: R::Process| {
            let read = raw.worker_threads(mail, deadline);
            read.is_some_and(Threads::used_up)
        };
        if self.pause.holds(Instant::now()) {
            // It was only slow when the pause began, but may not be any more.
            // The pause ends then: Mail works on nothing that it could be left
            // alone for, and once the person has restarted it, it answers.
            return match raw.process(deadline) {
                Ok(mail) if used_up(mail) => {
                    self.pause.answered();
                    self.used_up = Some(mail);
                    Err(SourceError::RestartNeeded)
                }
                _ => Err(SourceError::Deadline),
            };
        }
        let mail = raw.process(deadline).map_err(|error| match error {
            EventError::NotRunning => SourceError::NotRunning,
            EventError::Restarted | EventError::Gone => SourceError::Restarted,
            // Sending nothing yet, this only ran out of the question's time.
            EventError::TimedOut => SourceError::Deadline,
            EventError::Unreadable | EventError::Os(_) => SourceError::Internal,
        })?;
        if self.process != Some(mail) {
            self.process = Some(mail);
            self.inboxes.clear();
            self.page.clear();
        }
        // Another event to it would only cost the time until it isn't answered.
        if self.used_up == Some(mail) && used_up(mail) {
            return Err(SourceError::RestartNeeded);
        }
        self.used_up = None;
        let asking = Asking {
            raw: &*raw,
            mail,
            deadline: deadline.checked_sub(ANSWER_RESERVE).unwrap_or(deadline),
            unanswered: Cell::new(false),
        };
        let answer = ask(self, &asking);
        match answer {
            Err(_) if asking.unanswered.get() && used_up(mail) => {
                self.used_up = Some(mail);
                return Err(SourceError::RestartNeeded);
            }
            Ok(_) => self.pause.answered(),
            Err(SourceError::Deadline | SourceError::OsStatus(-1743 | -1744)) => {}
            // A Mail that quits doesn't answer either, and then there is no
            // reason to leave the next one alone.
            Err(_) if gone(&*raw, mail, deadline) => return Err(SourceError::Restarted),
            Err(TIMED_OUT) => self.pause.begin(Instant::now()),
            Err(_) => {}
        }
        answer
    }

    /// Every question begins with this, because only these lists say what is in
    /// an inbox. Mail also answers for the number of a mail that left it.
    ///
    /// Brings the lists of all inboxes up to date, or only those of the
    /// accounts that `matters` picks.
    fn refresh(
        &mut self,
        asking: &Asking<'_, R>,
        matters: impl Fn(&str) -> bool,
    ) -> Result<(), SourceError> {
        let inboxes = asking.inboxes()?;
        self.inboxes.retain(|inbox, _| inboxes.contains(inbox));
        for inbox in inboxes.iter().filter(|inbox| matters(&inbox.account)) {
            self.inboxes
                .entry(inbox.clone())
                .or_default()
                .refresh(inbox, asking)?;
        }
        // Each inbox was asked for by its place in this list. Another list now
        // could mean that some answers belong to another account.
        if asking.inboxes()? != inboxes {
            self.inboxes.clear();
            return Err(SourceError::Restarted);
        }
        Ok(())
    }

    /// The listed mail with this number, and the second it was received in.
    fn find(&self, account: &str, number: u64) -> Option<(&Inbox, i64)> {
        self.inboxes
            .iter()
            .filter(|(inbox, _)| inbox.account == account)
            .find_map(|(inbox, kept)| Some((inbox, kept.second_of(number)?)))
    }

    /// The only listed mail of the account with this Message-ID and second.
    fn find_by_message_id(
        &self,
        asking: &Asking<'_, R>,
        account: &str,
        message_id: &str,
        second: i64,
    ) -> Result<Option<(&Inbox, u64)>, SourceError> {
        let same_second: Vec<_> = self
            .inboxes
            .iter()
            .filter(|(inbox, _)| inbox.account == account)
            .flat_map(|(inbox, kept)| kept.received_in(second).map(move |number| (inbox, number)))
            .take(SAME_SECOND + 1)
            .collect();
        if same_second.len() > SAME_SECOND {
            return Ok(None);
        }
        let wanted: Vec<_> = same_second
            .iter()
            .map(|&(inbox, number)| Wanted {
                inbox,
                number,
                facts: &[Fact::MessageId],
            })
            .collect();
        let answers = asking.facts(&wanted)?;
        if answers.len() < wanted.len() {
            return Err(SourceError::Deadline);
        }
        let mut found = None;
        for (mail, answer) in same_second.into_iter().zip(answers) {
            // One that can't be read could be a second mail with this id.
            let Some(read) = answer.and_then(|mut facts| self::message_id(&mut facts)) else {
                return Ok(None);
            };
            if read.as_deref() == Some(message_id) && found.replace(mail).is_some() {
                return Ok(None);
            }
        }
        Ok(found)
    }

    fn read_page(&mut self, asking: &Asking<'_, R>, query: PageQuery) -> Result<Page, SourceError> {
        self.refresh(asking, |_| true)?;
        let mut mails: Vec<_> = self
            .inboxes
            .iter()
            .flat_map(|(inbox, kept)| kept.within(query).map(move |mail| (mail, inbox)))
            .collect();
        mails.sort_unstable();
        if query.direction == Direction::NewestFirst {
            mails.reverse();
        }
        let all = mails.len();
        mails.truncate(query.limit);
        let wanted: Vec<_> = mails
            .iter()
            .map(|(mail, inbox)| Wanted {
                inbox,
                number: mail.number,
                facts: PAGE_FACTS,
            })
            .collect();
        let answers = asking.facts(&wanted)?;
        if answers.is_empty() && all > 0 {
            return Err(SourceError::Deadline);
        }
        // With little time left the page is shorter than it could be. The next
        // one goes on behind it.
        let exhausted = answers.len() == all;
        let resume = answers
            .len()
            .checked_sub(1)
            .map(|last| mails[last].0.position);
        let mut entries = Vec::with_capacity(answers.len());
        let mut fixed = HashMap::with_capacity(answers.len());
        for ((mail, inbox), answer) in mails.into_iter().zip(answers) {
            let position = mail.position;
            let read = answer
                .and_then(|mut facts| Some((facts.flag(Fact::Junk)?, Fixed::take(&mut facts)?)));
            let Some((junk, facts)) = read else {
                entries.push(Entry::Unreadable(Some(position)));
                continue;
            };
            entries.push(Entry::Readable(InboxMail {
                key: MailKey {
                    account: inbox.account.clone(),
                    number: mail.number,
                    received_second: position.received_second,
                    message_id: facts.message_id.clone(),
                },
                junk,
                to: without_names(&facts.to),
                cc: without_names(&facts.cc),
            }));
            fixed.insert((inbox.clone(), mail.number), facts);
        }
        self.page = fixed;
        Page::new(query, entries, exhausted, resume)
    }

    fn read_details(
        &mut self,
        asking: &Asking<'_, R>,
        keys: &[MailKey],
    ) -> Result<Vec<Option<Details>>, SourceError> {
        self.refresh(asking, |account| {
            keys.iter().any(|key| key.account == account)
        })?;
        let listed: Vec<_> = keys
            .iter()
            .map(|key| {
                self.find(&key.account, key.number)
                    .filter(|(_, second)| *second == key.received_second)
                    .map(|(inbox, _)| {
                        let of_page = self.page.get(&(inbox.clone(), key.number));
                        (inbox, of_page)
                    })
            })
            .collect();
        let wanted: Vec<_> = keys
            .iter()
            .zip(&listed)
            .filter_map(|(key, listed)| {
                let (inbox, of_page) = listed.as_ref()?;
                Some(Wanted {
                    inbox,
                    number: key.number,
                    facts: match of_page {
                        Some(_) => DETAILS_AFTER_PAGE,
                        None => DETAILS,
                    },
                })
            })
            .collect();
        let answers = asking.facts(&wanted)?;
        if answers.len() < wanted.len() {
            return Err(SourceError::Deadline);
        }
        let mut answers = answers.into_iter();
        Ok(keys
            .iter()
            .zip(listed)
            .map(|(key, listed)| {
                let (_, of_page) = listed?;
                let mut facts = answers.next().flatten()?;
                let fixed = match of_page {
                    Some(fixed) => fixed.clone(),
                    None => Fixed::take(&mut facts)?,
                };
                Some(details(key, fixed, &mut facts)?.0)
            })
            .collect())
    }
}

impl<R: RawMail> AppleMail<R> {
    /// The mail that the lookup names, if it is in the inbox now: that inbox and
    /// the mail's key, still without its Message-ID.
    fn locate(
        &mut self,
        asking: &Asking<'_, R>,
        lookup: &Lookup,
    ) -> Result<Option<(&Inbox, MailKey)>, SourceError> {
        let (Lookup::Number { account, .. } | Lookup::MessageId { account, .. }) = lookup;
        self.refresh(asking, |listed| listed == account)?;
        let found = match lookup {
            Lookup::Number { number, .. } => self
                .find(account, *number)
                .map(|(inbox, second)| (inbox, *number, second)),
            Lookup::MessageId {
                message_id,
                received_second,
                ..
            } => self
                .find_by_message_id(asking, account, message_id, *received_second)?
                .map(|(inbox, number)| (inbox, number, *received_second)),
        };
        Ok(found.map(|(inbox, number, received_second)| {
            let key = MailKey {
                account: account.clone(),
                number,
                received_second,
                message_id: None,
            };
            (inbox, key)
        }))
    }

    fn read_original(
        &mut self,
        asking: &Asking<'_, R>,
        lookup: Lookup,
    ) -> Result<Option<Original>, SourceError> {
        let Some((inbox, key)) = self.locate(asking, &lookup)? else {
            return Ok(None);
        };
        let wanted = [ORIGINAL, &[Fact::Headers], &[Fact::WasRepliedTo]].map(|facts| Wanted {
            inbox,
            number: key.number,
            facts,
        });
        let answers: [Option<Facts>; 3] = asking
            .facts(&wanted)?
            .try_into()
            .map_err(|_| SourceError::Deadline)?;
        let [required, headers, replied_to] = answers;
        let read = required.and_then(|mut facts| {
            let fixed = Fixed::take(&mut facts)?;
            Some(Original {
                mail: InboxMail {
                    to: without_names(&fixed.to),
                    cc: without_names(&fixed.cc),
                    junk: facts.flag(Fact::Junk)?,
                    key: MailKey {
                        message_id: fixed.message_id,
                        ..key.clone()
                    },
                },
                sender: facts.text(Fact::Sender)?,
                subject: facts.text(Fact::Subject)?,
                headers: headers.and_then(|mut facts| facts.text(Fact::Headers)?),
                replied_to: replied_to.and_then(|mut facts| facts.flag(Fact::WasRepliedTo)),
                server: None,
                quoted: true,
            })
        });
        let Some(original) = read else {
            return Ok(None);
        };
        Ok(Some(Original {
            server: asking.server(&key.account)?,
            quoted: asking.quotes_original()?,
            ..original
        }))
    }

    fn read_one(
        &mut self,
        asking: &Asking<'_, R>,
        lookup: Lookup,
    ) -> Result<Option<FullMail>, SourceError> {
        let Some((inbox, key)) = self.locate(asking, &lookup)? else {
            return Ok(None);
        };
        let number = key.number;
        let Some(mut facts) = asking.facts_of(inbox, number, DETAILS)? else {
            return Ok(None);
        };
        let read = Fixed::take(&mut facts).and_then(|fixed| details(&key, fixed, &mut facts));
        let Some((details, names)) = read else {
            return Ok(None);
        };
        let text = text::read(asking, inbox, number)?;
        Ok(Some(FullMail {
            details,
            attachment_names: text.in_order(names),
            body: text.body,
            body_state: text.state,
        }))
    }
}

impl<R: RawMail> MailSource for AppleMail<R> {
    fn state(&mut self, deadline: Instant) -> Result<State, SourceError> {
        self.page.clear();
        Ok(self.state_in_time(deadline))
    }

    fn page(&mut self, query: PageQuery, deadline: Instant) -> Result<Page, SourceError> {
        self.page.clear();
        self.question(deadline, |source, asking| source.read_page(asking, query))
    }

    fn details(
        &mut self,
        keys: &[MailKey],
        deadline: Instant,
    ) -> Result<Vec<Option<Details>>, SourceError> {
        self.question(deadline, |source, asking| source.read_details(asking, keys))
    }

    fn one(&mut self, lookup: Lookup, deadline: Instant) -> Result<Option<FullMail>, SourceError> {
        self.page.clear();
        self.question(deadline, |source, asking| source.read_one(asking, lookup))
    }

    fn original(
        &mut self,
        lookup: Lookup,
        deadline: Instant,
    ) -> Result<Option<Original>, SourceError> {
        self.page.clear();
        self.question(deadline, |source, asking| {
            source.read_original(asking, lookup)
        })
    }
}

/// Whether Mail quit since `mail` was found. Not known counts as no.
fn gone<R: RawMail>(raw: &R, mail: R::Process, deadline: Instant) -> bool {
    match raw.process(deadline) {
        Ok(now) => now != mail,
        Err(error) => matches!(error, EventError::NotRunning | EventError::Restarted),
    }
}

fn without_names(addresses: &[String]) -> Vec<Address> {
    let address = |address: &String| Address {
        name: None,
        address: address.clone(),
    };
    addresses.iter().map(address).collect()
}

/// The details of the mail `key` names, and the names of its attachments. None
/// if one of the facts is missing.
fn details(key: &MailKey, fixed: Fixed, facts: &mut Facts) -> Option<(Details, Vec<String>)> {
    let attachments = facts.texts(Fact::AttachmentNames)?;
    let details = Details {
        mail: InboxMail {
            key: MailKey {
                message_id: fixed.message_id,
                ..key.clone()
            },
            junk: facts.flag(Fact::Junk)?,
            to: with_names(fixed.to, facts.texts(Fact::ToNames)?)?,
            cc: with_names(fixed.cc, facts.texts(Fact::CcNames)?)?,
        },
        from: facts.text(Fact::Sender)?.and_then(sender),
        subject: facts.text(Fact::Subject)?,
        read: facts.flag(Fact::Read)?,
        attachments: attachments.len(),
    };
    let names = attachments.into_iter().flatten();
    let names = names.filter(|name| !name.is_empty() && name != UNNAMED_ATTACHMENT);
    Some((details, names.collect()))
}

/// None if Mail named another number of names than addresses: then nothing says
/// whose name is whose.
fn with_names(addresses: Vec<String>, names: Vec<Option<String>>) -> Option<Vec<Address>> {
    (addresses.len() == names.len()).then(|| {
        addresses
            .into_iter()
            .zip(names)
            .map(|(address, name)| Address {
                name: name.filter(|name| !name.is_empty() && *name != address),
                address,
            })
            .collect()
    })
}

/// Splits what Mail shows as the sender: `Ada <ada@example.com>` or only the
/// address. The last `<` begins the address, because a name can contain one.
fn sender(text: String) -> Option<Address> {
    let text = text.trim();
    let split = text
        .strip_suffix('>')
        .and_then(|text| text.rsplit_once('<'));
    let (name, address) = split.unwrap_or(("", text));
    let name = name.trim();
    let name = name
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
        .unwrap_or(name);
    (!address.is_empty() || !name.is_empty()).then(|| Address {
        name: (!name.is_empty()).then(|| name.to_owned()),
        address: address.trim().to_owned(),
    })
}
