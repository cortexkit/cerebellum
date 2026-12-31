//! The mail of Apple Mail, read through Mail's own scripting interface.

mod asking;
#[cfg(any(
    test,
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
pub(super) mod assigned;
mod inbox;
#[cfg(target_os = "macos")]
mod native;
pub(crate) mod pause;
pub(crate) mod raw;
mod slow;
#[cfg(test)]
mod tests;
mod text;

use std::{
    cell::{Cell, RefCell},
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
    asking::{Asking, Facts, Wanted, ENOUGH},
    inbox::Kept,
    pause::Pause,
    raw::{EventError, Fact, Inbox, RawMail},
    slow::SlowMails,
};
use super::{
    page::{Direction, Entry, Page, PageQuery},
    visible::{is_visible, ReadError},
    Details, Found, FullMail, InboxMail, Lookup, MailKey, MailSource, Original, SourceError, State,
};
use crate::email_rules::mail_threads::Threads;
use crate::mail_threads::note;

#[cfg(target_os = "macos")]
pub(super) use native::Native;

/// What decides whether a mail is visible. For a single mail nothing else is
/// asked before.
const VISIBILITY: &[Fact] = &[Fact::Junk, Fact::ToAddresses, Fact::CcAddresses];
/// A page also names its mails.
const PAGE_FACTS: &[Fact] = &[
    Fact::Junk,
    Fact::MessageId,
    Fact::ToAddresses,
    Fact::CcAddresses,
];
/// What both reads need of a visible mail.
const DETAILS: &[Fact] = &[
    Fact::MessageId,
    Fact::ToNames,
    Fact::CcNames,
    Fact::Sender,
    Fact::Subject,
    Fact::Read,
    Fact::AttachmentNames,
];
/// What a reply needs of a visible mail in any case. Its other facts only decide
/// what the person is told about the mail.
const ORIGINAL: &[Fact] = &[Fact::MessageId, Fact::Sender, Fact::Subject];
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
/// A mail that had this much time and still isn't told about is slow itself, and not
/// only its question short of time. For any other, Mail needs a fraction of a second.
const TIME_FOR_ONE: Duration = Duration::from_secs(2);
/// The most mails received in one second that are asked for their Message-ID.
const SAME_SECOND: usize = 10;

/// Facts that never change while Mail uses the same number for a mail.
#[derive(Clone)]
struct Fixed {
    message_id: Option<String>,
    recipients: Recipients,
}

impl Fixed {
    fn take(facts: &mut Facts) -> Option<Self> {
        Some(Self {
            message_id: message_id(facts)?,
            recipients: Recipients::take(facts)?,
        })
    }
}

/// Without their names.
#[derive(Clone)]
struct Recipients {
    to: Vec<Address>,
    cc: Vec<Address>,
}

impl Recipients {
    fn take(facts: &mut Facts) -> Option<Self> {
        let mut addresses = |fact| -> Option<Vec<Address>> {
            // A recipient without an address, such as an empty group, is
            // nobody's address, but no reason to hide the mail from the others.
            let address = |text: Option<String>| Address {
                name: None,
                address: text.unwrap_or_default(),
            };
            Some(facts.texts(fact)?.into_iter().map(address).collect())
        };
        Some(Self {
            to: addresses(Fact::ToAddresses)?,
            cc: addresses(Fact::CcAddresses)?,
        })
    }
}

/// For a mail without a Message-ID, Mail answers with an empty text.
fn message_id(facts: &mut Facts) -> Option<Option<String>> {
    let message_id = facts.text(Fact::MessageId)?;
    Some(message_id.filter(|message_id| !message_id.is_empty()))
}

enum QuestionMode {
    Legacy,
    #[cfg(any(
        test,
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    Assigned,
    #[cfg(any(test, mail_source_reviewed))]
    Source(super::source::checks::Gate),
}

pub(crate) struct AppleMail<R: RawMail> {
    raw: Arc<R>,
    /// The run of Mail that everything below belongs to.
    process: Option<R::Process>,
    inboxes: BTreeMap<Inbox, Kept>,
    /// Of the page read last, for the `details` question that follows it.
    page: HashMap<(Inbox, u64), Fixed>,
    pause: Pause,
    slow: SlowMails,
    /// The run of Mail that was silent because it answers no program any more.
    used_up: Option<R::Process>,
    /// The question for the permission that macOS hasn't answered yet, and the run
    /// of Mail it is about.
    asked_state: Option<(R::Process, mpsc::Receiver<State>)>,
    #[cfg(any(
        test,
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    assigned_permission: Option<(R::Process, mpsc::Receiver<State>)>,
    #[cfg(any(
        test,
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    attended_process: Option<R::Process>,
    /// Set by a test to let the start of every thread fail, as it does when the
    /// computer has no room for another one.
    #[cfg(test)]
    no_threads: bool,
    /// How many seconds a test let pass without waiting for them.
    #[cfg(test)]
    skipped: Arc<AtomicU64>,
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
            slow: SlowMails::default(),
            used_up: None,
            asked_state: None,
            #[cfg(any(
                test,
                mail_source_reviewed,
                all(feature = "desk-probe", target_os = "macos")
            ))]
            assigned_permission: None,
            #[cfg(any(
                test,
                mail_source_reviewed,
                all(feature = "desk-probe", target_os = "macos")
            ))]
            attended_process: None,
            #[cfg(test)]
            no_threads: false,
            #[cfg(test)]
            skipped: Arc::default(),
        }
    }

    /// The time that the pause and the list of slow mails go by. Tests can put it
    /// ahead.
    fn now(&self) -> Instant {
        let now = Instant::now();
        #[cfg(test)]
        let now = now + Duration::from_secs(self.skipped.load(std::sync::atomic::Ordering::SeqCst));
        now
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
        mode: QuestionMode,
        completed: impl FnOnce(&T) -> bool,
        ask: impl FnOnce(&mut Self, &Asking<'_, R>) -> Result<T, SourceError>,
    ) -> Result<T, SourceError> {
        #[cfg(any(test, mail_source_reviewed))]
        let open = match &mode {
            QuestionMode::Source(open) if !open() => return Err(SourceError::Deadline),
            QuestionMode::Source(open) => Some(Arc::clone(open)),
            _ => None,
        };
        let raw = Arc::clone(&self.raw);
        let used_up = |mail: R::Process| {
            let read = raw.worker_threads(mail, deadline);
            read.is_some_and(Threads::used_up)
        };
        if self.pause.holds(self.now()) {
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
        let legacy = matches!(mode, QuestionMode::Legacy);
        if legacy && self.process != Some(mail) {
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
            passed_over: if legacy {
                self.slow.passed_over(self.now())
            } else {
                Default::default()
            },
            unanswered: Cell::new(None),
            slow_mail: RefCell::default(),
            hidden_error: Cell::new(None),
            #[cfg(any(test, mail_source_reviewed))]
            open,
        };
        let answer = ask(self, &asking);
        let unanswered = asking.unanswered.get();
        if unanswered.is_some() && used_up(mail) {
            self.used_up = Some(mail);
            if !legacy {
                return Err(SourceError::RestartNeeded);
            }
            return answer.map_err(|_| SourceError::RestartNeeded);
        }
        let error = answer.as_ref().err().copied();
        let error = error.or(asking.hidden_error.get());
        // Even with an answer to the whole question, one of its events can have got
        // none.
        let lost = match error {
            None | Some(SourceError::Deadline | SourceError::OsStatus(-1743 | -1744)) => {
                unanswered.is_some()
            }
            Some(_) => true,
        };
        // A Mail that quits doesn't answer either. That is no reason to leave the
        // next one alone, and it says nothing about the mail that was asked about.
        if lost && gone(&*raw, mail, deadline) {
            if !legacy {
                return Err(SourceError::Restarted);
            }
            return answer.map_err(|_| SourceError::Restarted);
        }
        if unanswered.is_some_and(|limit| limit >= ENOUGH) {
            self.pause.begin(self.now());
        } else if error.is_none() && answer.as_ref().is_ok_and(completed) {
            self.pause.answered();
        }
        if let Some((slow, limit)) = legacy.then(|| asking.slow_mail.take()).flatten() {
            let now = self.now();
            self.slow.unanswered(slow, limit, now);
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

    /// The inbox that lists a mail with this number, received in this second.
    fn find(&self, account: &str, number: u64, second: i64) -> Option<&Inbox> {
        self.inboxes
            .iter()
            .filter(|(inbox, _)| inbox.account == account)
            .find_map(|(inbox, kept)| Some((inbox, kept.second_of(number)?)))
            .filter(|(_, received)| *received == second)
            .map(|(inbox, _)| inbox)
    }

    /// The only listed and visible mail of the account with this Message-ID and
    /// second.
    fn find_by_message_id(
        &self,
        asking: &Asking<'_, R>,
        account: &str,
        message_id: &str,
        second: i64,
        address: &str,
    ) -> Result<Option<(&Inbox, InboxMail)>, ReadError> {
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
        let mut found = None;
        for (inbox, number) in same_second {
            let key = MailKey {
                account: account.to_owned(),
                number,
                received_second: second,
                message_id: None,
            };
            let Some(mail) = visible_or_silent(asking, inbox, key, address)? else {
                continue;
            };
            // One that can't be read could be a second mail with this id.
            let facts = asking.facts_of(inbox, number, &[Fact::MessageId])?;
            let Some(read) = facts.and_then(|mut facts| self::message_id(&mut facts)) else {
                return Ok(None);
            };
            if read.as_deref() == Some(message_id) && found.replace((inbox, mail)).is_some() {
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
                to: facts.recipients.to.clone(),
                cc: facts.recipients.cc.clone(),
            }));
            fixed.insert((inbox.clone(), mail.number), facts);
        }
        self.page = fixed;
        let without_date = self.inboxes.values().map(Kept::without_date).sum();
        Ok(Page::new(query, entries, exhausted, resume)?.with_undated_mail(without_date))
    }

    /// Ends in front of the first mail there was no time for. If that is the very
    /// first one, the answer is an error, and `too_slow` says whether it is because of
    /// this mail.
    fn read_details(
        &mut self,
        asking: &Asking<'_, R>,
        keys: &[MailKey],
        address: &str,
        too_slow: &mut bool,
    ) -> Result<Vec<Found<Details>>, SourceError> {
        self.refresh(asking, |account| {
            keys.iter().any(|key| key.account == account)
        })?;
        let mut found = Vec::with_capacity(keys.len());
        for key in keys {
            let had_time = asking.left() >= TIME_FOR_ONE;
            match self.read_details_of(asking, key, address) {
                Ok(details) => found.push(details),
                Err(SourceError::Deadline) if !found.is_empty() => break,
                Err(error) => {
                    *too_slow = had_time && error == SourceError::Deadline;
                    return Err(error);
                }
            }
        }
        Ok(found)
    }

    fn read_details_of(
        &self,
        asking: &Asking<'_, R>,
        key: &MailKey,
        address: &str,
    ) -> Result<Found<Details>, SourceError> {
        let Some(inbox) = self.find(&key.account, key.number, key.received_second) else {
            return Ok(Found::Gone);
        };
        let of_page = self.page.get(&(inbox.clone(), key.number));
        let recipients = of_page.map(|fixed| &fixed.recipients);
        let mut mail = match visible(asking, inbox, key.clone(), address, recipients)? {
            Found::Mail(mail) => mail,
            Found::Gone => return Ok(Found::Gone),
            Found::Unreadable => return Ok(Found::Unreadable),
        };
        let wanted: Vec<_> = DETAILS
            .iter()
            .copied()
            .filter(|fact| of_page.is_none() || *fact != Fact::MessageId)
            .collect();
        let Some(mut facts) = asking.facts_of(inbox, key.number, &wanted)? else {
            return Ok(Found::Unreadable);
        };
        let message_id = match of_page {
            Some(fixed) => Some(fixed.message_id.clone()),
            None => message_id(&mut facts),
        };
        let read = message_id.and_then(|message_id| {
            mail.key.message_id = message_id;
            Some(details(mail, &mut facts)?.0)
        });
        Ok(read.map_or(Found::Unreadable, Found::Mail))
    }
}

impl<R: RawMail> AppleMail<R> {
    /// The mail that the lookup names, if it is in the inbox now and visible: that
    /// inbox and the mail, still without its Message-ID.
    fn locate(
        &mut self,
        asking: &Asking<'_, R>,
        lookup: Lookup,
        address: &str,
    ) -> Result<Option<(&Inbox, InboxMail)>, ReadError> {
        let (Lookup::Number { account, .. } | Lookup::MessageId { account, .. }) = &lookup;
        self.refresh(asking, |listed| listed == account)?;
        match lookup {
            Lookup::Number {
                account,
                number,
                received_second,
            } => {
                let Some(inbox) = self.find(&account, number, received_second) else {
                    return Ok(None);
                };
                let key = MailKey {
                    account,
                    number,
                    received_second,
                    message_id: None,
                };
                let mail = visible_or_silent(asking, inbox, key, address)?;
                Ok(mail.map(|mail| (inbox, mail)))
            }
            Lookup::MessageId {
                account,
                message_id,
                received_second,
            } => self.find_by_message_id(asking, &account, &message_id, received_second, address),
        }
    }

    fn read_original(
        &mut self,
        asking: &Asking<'_, R>,
        lookup: Lookup,
        address: &str,
    ) -> Result<Option<Original>, ReadError> {
        let Some((inbox, mut mail)) = self.locate(asking, lookup, address)? else {
            return Ok(None);
        };
        asking.check_details(inbox, mail.key.number)?;
        let wanted = [ORIGINAL, &[Fact::Headers], &[Fact::WasRepliedTo]].map(|facts| Wanted {
            inbox,
            number: mail.key.number,
            facts,
        });
        let answers: [Option<Facts>; 3] = asking
            .facts(&wanted)?
            .try_into()
            .map_err(|_| SourceError::Deadline)?;
        let [required, headers, replied_to] = answers;
        let read = required.and_then(|mut facts| {
            mail.key.message_id = message_id(&mut facts)?;
            Some(Original {
                mail,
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
            server: asking.server(&original.mail.key.account)?,
            quoted: asking.quotes_original()?,
            ..original
        }))
    }

    fn read_one(
        &mut self,
        asking: &Asking<'_, R>,
        lookup: Lookup,
        address: &str,
    ) -> Result<Option<FullMail>, ReadError> {
        let Some((inbox, mut mail)) = self.locate(asking, lookup, address)? else {
            return Ok(None);
        };
        let number = mail.key.number;
        asking.check_details(inbox, number)?;
        let Some(mut facts) = asking.facts_of(inbox, number, DETAILS)? else {
            return Ok(None);
        };
        let read = message_id(&mut facts).and_then(|message_id| {
            mail.key.message_id = message_id;
            details(mail, &mut facts)
        });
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

    /// A question about one mail, whose error can be that there is no such mail.
    fn question_about_one<T>(
        &mut self,
        deadline: Instant,
        ask: impl FnOnce(&mut Self, &Asking<'_, R>) -> Result<Option<T>, ReadError>,
    ) -> Result<Option<T>, ReadError> {
        self.page.clear();
        self.question(
            deadline,
            QuestionMode::Legacy,
            |_| true,
            |source, asking| match ask(source, asking) {
                Err(ReadError::Source(error)) => Err(error),
                answer => Ok(answer),
            },
        )?
    }
}

/// The mail that `key` names, if the Fonso may see it now. Another one counts as
/// gone. Asks for nothing else, and only for its junk status if its recipients are
/// known.
fn visible<R: RawMail>(
    asking: &Asking<'_, R>,
    inbox: &Inbox,
    key: MailKey,
    address: &str,
    recipients: Option<&Recipients>,
) -> Result<Found<InboxMail>, SourceError> {
    let wanted = match recipients {
        Some(_) => &[Fact::Junk],
        None => VISIBILITY,
    };
    let Some(mut facts) = asking.facts_of(inbox, key.number, wanted)? else {
        return Ok(Found::Unreadable);
    };
    let recipients = match recipients {
        Some(known) => Some(known.clone()),
        None => Recipients::take(&mut facts),
    };
    let mail = facts
        .flag(Fact::Junk)
        .zip(recipients)
        .map(|(junk, recipients)| InboxMail {
            key,
            junk,
            to: recipients.to,
            cc: recipients.cc,
        });
    Ok(match mail {
        None => Found::Unreadable,
        Some(mail) if is_visible(&mail, address) => Found::Mail(mail),
        Some(_) => Found::Gone,
    })
}

/// The same for a mail that the Fonso named itself. Mail is only asked about a mail
/// that is there, so every error of this question would tell the Fonso that it is.
fn visible_or_silent<R: RawMail>(
    asking: &Asking<'_, R>,
    inbox: &Inbox,
    key: MailKey,
    address: &str,
) -> Result<Option<InboxMail>, ReadError> {
    match visible(asking, inbox, key, address, None) {
        Ok(Found::Mail(mail)) => Ok(Some(mail)),
        Ok(Found::Gone | Found::Unreadable) => Ok(None),
        Err(error) => {
            asking.hidden_error.set(Some(error));
            Err(ReadError::NotFound)
        }
    }
}

impl<R: RawMail> MailSource for AppleMail<R> {
    #[cfg(any(test, mail_source_reviewed))]
    fn assigned_read(
        &mut self,
        query: super::source::tool::Question,
        deadline: Instant,
    ) -> super::assigned::Result<super::source::tool::Reading> {
        self.read_assignment(query, deadline)
    }

    #[cfg(any(test, mail_source_reviewed))]
    fn source_reread(
        &mut self,
        query: super::source::checks::Reread,
        deadline: Instant,
    ) -> super::assigned::Result<Vec<super::batches::Item>> {
        self.reread_members(query, deadline)
    }

    #[cfg(any(test, mail_source_reviewed))]
    fn source_inventory(
        &mut self,
        open: super::source::checks::Gate,
        deadline: Instant,
    ) -> super::assigned::Result<super::assigned::accounts::Inventory> {
        self.source_picker(open, deadline)
    }

    #[cfg(any(test, mail_source_reviewed))]
    fn source_piece(
        &mut self,
        query: super::source::checks::Question,
        deadline: Instant,
    ) -> super::assigned::Result<super::source::checks::Piece> {
        self.check_piece(query, deadline)
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_picker(
        &mut self,
        loopback: super::assigned::accounts::Loopback,
        deadline: Instant,
    ) -> super::assigned::Result<super::assigned::accounts::Inventory> {
        self.assigned_question(deadline, |session| session.inventory(loopback))
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_page(
        &mut self,
        scan: super::assigned::scan::Scan,
        loopback: super::assigned::accounts::Loopback,
        deadline: Instant,
    ) -> super::assigned::Result<super::assigned::scan::ScanPage> {
        self.scan_assigned(scan, loopback, deadline)
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_open(
        &mut self,
        open: super::assigned::open::Open,
        loopback: super::assigned::accounts::Loopback,
        deadline: Instant,
    ) -> super::assigned::open::OpenResult {
        self.open_assigned(open, loopback, deadline)
    }

    #[cfg(test)]
    fn assigned_check(
        &mut self,
        check: super::assigned::Check,
        deadline: Instant,
    ) -> super::assigned::Result<usize> {
        self.assigned_question(deadline, |session| session.check(&check))
    }

    fn start_anew(&mut self) {
        #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
        let attended_process = self.attended_process;
        *self = Self::new(Arc::clone(&self.raw), self.pause.counter());
        #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
        {
            self.attended_process = attended_process;
        }
    }

    fn state(&mut self, deadline: Instant) -> Result<State, SourceError> {
        self.page.clear();
        Ok(self.state_in_time(deadline))
    }

    fn page(&mut self, query: PageQuery, deadline: Instant) -> Result<Page, SourceError> {
        self.page.clear();
        self.question(
            deadline,
            QuestionMode::Legacy,
            |_| true,
            |source, asking| source.read_page(asking, query),
        )
    }

    fn details(
        &mut self,
        keys: &[MailKey],
        address: &str,
        deadline: Instant,
    ) -> Result<Vec<Found<Details>>, SourceError> {
        let mut too_slow = false;
        let found = self.question(
            deadline,
            QuestionMode::Legacy,
            |_| true,
            |source, asking| source.read_details(asking, keys, address, &mut too_slow),
        );
        match found {
            // As an error it would end every call at this mail.
            Err(SourceError::Deadline) if too_slow => Ok(vec![Found::Unreadable]),
            found => found,
        }
    }

    fn one(
        &mut self,
        lookup: Lookup,
        address: &str,
        deadline: Instant,
    ) -> Result<Option<FullMail>, ReadError> {
        self.question_about_one(deadline, |source, asking| {
            source.read_one(asking, lookup, address)
        })
    }

    fn original(
        &mut self,
        lookup: Lookup,
        address: &str,
        deadline: Instant,
    ) -> Result<Option<Original>, ReadError> {
        self.question_about_one(deadline, |source, asking| {
            source.read_original(asking, lookup, address)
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

/// The details of a visible mail, and the names of its attachments. None if one
/// of the facts is missing.
fn details(mut mail: InboxMail, facts: &mut Facts) -> Option<(Details, Vec<String>)> {
    let attachments = facts.texts(Fact::AttachmentNames)?;
    add_names(&mut mail.to, facts.texts(Fact::ToNames)?)?;
    add_names(&mut mail.cc, facts.texts(Fact::CcNames)?)?;
    let details = Details {
        mail,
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
fn add_names(recipients: &mut [Address], names: Vec<Option<String>>) -> Option<()> {
    if recipients.len() != names.len() {
        return None;
    }
    for (recipient, name) in recipients.iter_mut().zip(names) {
        recipient.name = name.filter(|name| !name.is_empty() && *name != recipient.address);
    }
    Some(())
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
