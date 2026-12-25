//! Replies to made-up mail and reports what Mail did. Only a test Mac runs it.
//! The cases about a message's text, in `text.rs`, use its events and checks.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cerebellum::mail_desk::CommandMessage;
use cerebellum_macos::apple_mail::inbox_probe::{
    AccountField, MailField, Mails, Question, RawValue,
};
use cerebellum_macos::apple_mail::reply_probe::{
    Change, Failure, Mailbox, OriginalField, OutgoingField, Reading, ServerField, Setting,
    WindowField,
};
use cerebellum_macos::apple_mail::{MailError, MailProcess};

use crate::cases::{self, Case, Step};
use crate::decode::{self, Reply, Value};
use crate::guard::{self, Envelope, Facts, Permit};
use crate::run::{failed, reply as copy, virtual_machine, Outcome, Probe, Stop};
use crate::watch::{ms, Look, Watch, Window};
use crate::{describe, stats};

/// The most time one event gets.
const EVENT: Duration = Duration::from_secs(15);
/// The most time one case gets, with all its waiting.
const CASE: Duration = Duration::from_secs(150);
/// Mail may hold a message back for some seconds, so that it can be undone.
const ARRIVAL: Duration = Duration::from_secs(60);
/// How long to watch when the server is told not to take the message.
const NO_ARRIVAL: Duration = Duration::from_secs(45);
/// How long Mail gets to file its copy and to mark the original as answered.
const FILED: Duration = Duration::from_secs(15);
const CLEANING: Duration = Duration::from_secs(30);
const BETWEEN_LOOKS: Duration = Duration::from_millis(25);

/// One answer to the question for the app's name: when it was asked, how long
/// it took, and whether it was answered.
type NameAnswer = (Instant, Duration, bool);

/// What came of a change.
pub struct Acted {
    pub reply: Option<Reply>,
    pub failed: Option<MailError>,
}

/// The message to send: by its id, or as the commands hold it.
pub enum Outgoing {
    Id(i32),
    Product {
        id: i32,
        message: Box<CommandMessage>,
    },
}

impl Outgoing {
    pub fn id(&self) -> i32 {
        match self {
            Self::Id(id) | Self::Product { id, .. } => *id,
        }
    }
}

/// Mail didn't answer in time. It keeps the event and still acts on it.
pub fn timed_out(error: MailError) -> bool {
    matches!(error, MailError::Transport(-1712) | MailError::Reply(-1712))
}

pub fn why(failure: &Failure) -> String {
    let text = failure.text.as_ref();
    let text = text.map_or(String::new(), |text| format!(", Mail's text: {text:?}"));
    format!("FAILED: {:?}{text}", failure.error)
}

fn look(mail: &MailProcess) -> Look {
    let window = |window: cerebellum_macos::apple_mail::reply_probe::ScreenWindow| Window {
        id: window.id,
        layer: window.layer,
        width: window.width,
        height: window.height,
        transparent: window.transparent,
    };
    Look {
        active: mail.active(),
        on_top: mail.owns_top_window(),
        windows: mail
            .screen_windows()
            .map(|windows| windows.into_iter().map(window).collect()),
    }
}

pub fn private_folder() -> Outcome<PathBuf> {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(folder) => Ok(PathBuf::from(folder)),
        None => failed("the private folder is not set"),
    }
}

/// Mails that were sent to the made-up server since its folder was emptied.
pub fn arrived() -> Outcome<usize> {
    mails_in("sent")
}

/// The mails that the server put into one of its folders. It renames each file
/// to this ending when the mail is complete.
pub fn mails_in(folder: &str) -> Outcome<usize> {
    let mails = std::fs::read_dir(private_folder()?.join(folder))?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|end| end == "eml"));
    Ok(mails.count())
}

impl Probe {
    // -- before the cases

    /// Report the settings that change a reply, and refuse early when the
    /// checks before each sending could not pass.
    pub fn check_replies(&mut self) -> Outcome<()> {
        self.line("\nMail's settings:")?;
        let mut copies = serde_json::Map::new();
        for (setting, name) in [
            (Setting::Version, "version"),
            (Setting::PrimaryEmail, "primary email"),
            (Setting::QuoteOriginal, "quote original message"),
            (
                Setting::IncludeAllOfOriginal,
                "include all original message text",
            ),
            (Setting::SameReplyFormat, "same reply format"),
            (
                Setting::DefaultFormat,
                "default format ('dmpt' plain, 'dmrt' rich)",
            ),
            (Setting::SelectedSignature, "selected signature"),
            (Setting::AlwaysCcMyself, "always cc myself"),
            (Setting::AlwaysBccMyself, "always bcc myself"),
        ] {
            let answer = self.process.read(Reading::Setting(setting), EVENT);
            let shown = match answer.result {
                Ok(Some(raw)) => {
                    let raw = copy(raw);
                    let field = match setting {
                        Setting::AlwaysCcMyself => Some("cc"),
                        Setting::AlwaysBccMyself => Some("bcc"),
                        _ => None,
                    };
                    if let (Some(field), Value::Bool(on)) = (field, raw.value()) {
                        copies.insert(field.into(), on.into());
                    }
                    describe::reply(&raw)
                }
                Ok(None) => "no value".into(),
                Err(failure) => why(&failure),
            };
            self.line(format!("  {name}: {shown}"))?;
        }
        // The scripts that judge the emails expect a copy for the sender then.
        let path = private_folder()?.join("copies-set.json");
        std::fs::write(path, serde_json::Value::Object(copies).to_string())?;
        guard::surroundings(&self.facts(Instant::now() + CASE)).map_err(Stop::Refused)
    }

    /// A question whose answer may be missing. The guard refuses then.
    pub fn known(&self, reading: Reading<'_>, end: Instant) -> Option<Value> {
        let raw = self.process.read(reading, left(end)?).result.ok()??;
        Some(copy(raw).value())
    }

    fn known_account(&self, question: Question<'_>, end: Instant) -> Option<Value> {
        let raw: RawValue = self.process.ask(question, left(end)?).result.ok()?;
        Some(copy(raw).value())
    }

    pub fn facts(&self, end: Instant) -> Facts {
        let account_ids = self.known_account(Question::EveryAccount(AccountField::Id), end);
        let first = match &account_ids {
            Some(Value::List(ids)) => ids.first().and_then(decode::text),
            _ => None,
        };
        let first = first.as_deref();
        let server =
            |field| first.and_then(|id| self.known(Reading::DeliveryServer(id, field), end));
        Facts {
            virtual_machine: virtual_machine(),
            account_addresses: first.and_then(|id| {
                self.known_account(Question::Account(id, AccountField::Addresses), end)
            }),
            account_host: server(ServerField::Host),
            account_port: server(ServerField::Port),
            every_host: self.known(Reading::EveryDeliveryServer(ServerField::Host), end),
            every_port: self.known(Reading::EveryDeliveryServer(ServerField::Port), end),
            account_ids,
        }
    }

    /// Close every outgoing message and empty the outbox. Mail may keep a closed
    /// message as a draft.
    /// Fails when something stays; the run script then starts Mail again.
    pub fn clean_replies(&mut self) -> Outcome<()> {
        let end = Instant::now() + CLEANING;
        let mut before = None;
        loop {
            let open = self.outgoing_ids(end);
            let waiting = self
                .known(Reading::MailCount(Mailbox::Outbox), end)
                .as_ref()
                .and_then(decode::int);
            if open.as_ref().is_some_and(Vec::is_empty) && waiting == Some(0) {
                return Ok(());
            }
            let state = format!(
                "{} outgoing messages open, {} mails in the outbox",
                shown_count(open.as_ref().map(Vec::len)),
                shown_count(waiting)
            );
            before.get_or_insert_with(|| state.clone());
            for id in open.into_iter().flatten() {
                if let Some(time) = left(end) {
                    self.process.change(Change::Close(id), time);
                }
            }
            if waiting != Some(0) {
                if let Some(time) = left(end) {
                    self.process.change(Change::EmptyOutbox, time);
                }
            }
            // A message that Mail keeps in its list after closing stays there,
            // and only a restart removes it, so waiting longer doesn't help.
            if self.closing_did_not_help(end) || left(end).is_none() {
                let before = before.unwrap_or_default();
                return failed(format!("Mail is not clean ({before}, and {state} later)"));
            }
        }
    }

    fn closing_did_not_help(&self, end: Instant) -> bool {
        for _ in 0..5 {
            sleep(Duration::from_secs(1));
            let clean = self.outgoing_ids(end).is_some_and(|ids| ids.is_empty())
                && self
                    .known(Reading::MailCount(Mailbox::Outbox), end)
                    .as_ref()
                    .and_then(decode::int)
                    == Some(0);
            if clean {
                return false;
            }
        }
        true
    }

    pub fn outgoing_ids(&self, end: Instant) -> Option<Vec<i32>> {
        match self.known(Reading::EveryOutgoingId, end)? {
            Value::List(ids) => ids
                .iter()
                .map(|id| decode::int(id)?.try_into().ok())
                .collect(),
            _ => None,
        }
    }

    /// The mail that this case answers: Mail's own id for it and its message id.
    pub fn original(&self, name: &str) -> Outcome<(i32, String)> {
        let count = self.inbox_count()?;
        let last = i32::try_from(count).unwrap_or(i32::MAX);
        let every = Mails::Range(1, last);
        let read = |field| self.get(Question::Inbox(every, field));
        let ids = decode::mail_ids(&read(MailField::Id)?, count).map_err(Stop::Failed)?;
        let names = decode::texts(&read(MailField::MessageId)?, count).map_err(Stop::Failed)?;
        let found = names.into_iter().zip(ids);
        let mut found = found.filter(|(id, _)| cases::is_original(name, id));
        match (found.next(), found.next()) {
            (Some((message_id, id)), None) => Ok((id, message_id)),
            _ => failed("the inbox does not hold exactly one mail for this case"),
        }
    }

    // -- one case

    pub fn reply_case(&mut self, name: &str) -> Outcome<()> {
        let Some(case) = cases::find(name) else {
            return Err(Stop::Refused(format!("there is no case {name}")));
        };
        self.line(format!("\nCase {}: {}", case.name, case.title))?;
        let (original, _) = self.original(name)?;
        let names = Mutex::new(Vec::new());
        let mut running = Running {
            case,
            original,
            end: Instant::now() + CASE,
            sent: None,
        };
        let (result, watch) = self.watched(|probe| {
            if !case.ask_name {
                return probe.whole_case(&mut running);
            }
            let process = probe.process;
            let done = AtomicBool::new(false);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    while !done.load(Ordering::Acquire) {
                        let asked = Instant::now();
                        let answer = process.ask(Question::AppName, EVENT);
                        let answer: NameAnswer = (asked, answer.elapsed, answer.result.is_ok());
                        if let Ok(mut names) = names.lock() {
                            names.push(answer);
                        }
                        sleep(Duration::from_millis(50));
                    }
                });
                let result = probe.whole_case(&mut running);
                done.store(true, Ordering::Release);
                result
            })
        });
        for line in watch.iter().flat_map(Watch::lines) {
            self.line(format!("  {line}"))?;
        }
        if case.ask_name {
            self.report_names(names.into_inner().unwrap_or_default(), running.sent)?;
        }
        result
    }

    /// Do some work while a second thread keeps looking at what Mail shows on
    /// the screen.
    pub fn watched<T>(&mut self, work: impl FnOnce(&mut Self) -> T) -> (T, Option<Watch>) {
        let process = self.process;
        let watch = Mutex::new(Watch::new(look(&process)));
        let done = AtomicBool::new(false);
        let started = Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    let seen = look(&process);
                    if let Ok(mut watch) = watch.lock() {
                        watch.add(started.elapsed(), seen);
                    }
                    sleep(BETWEEN_LOOKS);
                }
            });
            let result = work(self);
            done.store(true, Ordering::Release);
            result
        });
        (result, watch.into_inner().ok())
    }

    fn report_names(&mut self, names: Vec<NameAnswer>, sent: Option<Instant>) -> Outcome<()> {
        let (before, after): (Vec<_>, Vec<_>) = names
            .into_iter()
            .partition(|(asked, ..)| sent.is_none_or(|sent| *asked <= sent));
        self.line(format!("  {}", stats::header()))?;
        for (label, answers) in [
            ("the app's name until send returned", before),
            ("the app's name after send returned", after),
        ] {
            let times: Vec<_> = answers.iter().map(|(_, time, _)| *time).collect();
            let missing = answers.iter().filter(|(.., answered)| !answered).count();
            let note = match missing {
                0 => "ok".into(),
                count => format!("{count} not answered"),
            };
            self.line(format!("  {}", stats::row(label, &times, 0, &note)))?;
        }
        Ok(())
    }

    fn whole_case(&mut self, run: &mut Running) -> Outcome<()> {
        let end = run.end;
        let old_windows = self.windows("before the case", end)?;
        if arrived()? > 0 {
            return failed("the made-up server's folder is not empty");
        }
        let old_copies = self.message_ids(Mailbox::Sent, end);
        self.show(
            "the original's 'reply to' property",
            Reading::Original(run.original, OriginalField::ReplyTo),
            end,
        )?;
        let mut message = None;
        for step in run.case.steps {
            match (step, message) {
                (Step::Reply | Step::Make, _) => message = Some(self.begin(*step, run)?),
                (_, Some(id)) => self.step(*step, id, run)?,
                (_, None) => return failed("the case has no message yet"),
            }
        }
        let Some(message) = message else {
            return failed("the case has no message");
        };

        let issued = self.checked_send(&mut Outgoing::Id(message), end)?;
        run.sent = Some(Instant::now());

        self.outgoing_message("right after send", message, end)?;
        let limit = if run.case.undeliverable {
            NO_ARRIVAL
        } else {
            ARRIVAL
        };
        self.wait_for_arrival(0, issued, limit, end)?;
        self.filed(run, old_copies.as_deref())?;
        self.outgoing_message("at the end", message, end)?;
        let windows = self.windows("after the case", end)?;
        let new = match (old_windows, windows) {
            (Some(Value::List(old)), Some(Value::List(now))) => {
                let new = now.into_iter().filter(|id| !old.contains(id)).collect();
                describe::value(&Value::List(new))
            }
            _ => "unknown".into(),
        };
        self.line(format!(
            "  ids of windows that Mail did not list before: {new}"
        ))
    }

    /// Send a message after the checks. Returns when the sending was asked.
    pub fn checked_send(&mut self, message: &mut Outgoing, end: Instant) -> Outcome<Instant> {
        let started = Instant::now();
        let permit = match self.permit(message.id(), end) {
            Ok(permit) => permit,
            Err(refusal) => {
                self.line(format!("  NOT SENT, the probe refused: {refusal}"))?;
                return failed(format!("not sent, because {refusal}"));
            }
        };
        self.line(format!(
            "  checks before sending: passed, {}",
            ms(started.elapsed())
        ))?;
        let issued = Instant::now();
        self.send(permit, message, end)?;
        Ok(issued)
    }

    /// All facts are read again here, directly before the sending.
    pub fn permit(&self, message: i32, end: Instant) -> Result<Permit, String> {
        let read = |field| self.known(Reading::Outgoing(message, field), end);
        let envelope = Envelope {
            sender: read(OutgoingField::Sender),
            to: read(OutgoingField::To),
            cc: read(OutgoingField::Cc),
            bcc: read(OutgoingField::Bcc),
        };
        guard::may_send(&self.facts(end), &envelope)
    }

    /// The only place that sends. It needs the permit of the guard.
    fn send(&mut self, _permit: Permit, message: &mut Outgoing, end: Instant) -> Outcome<()> {
        let Some(time) = left(end) else {
            return failed("the case's time was over before sending");
        };
        match message {
            Outgoing::Id(id) => {
                let answer = self.process.send_outgoing(*id, time);
                let shown = match answer.result {
                    Ok(Some(raw)) => format!("returned {}", describe::reply(&copy(raw))),
                    Ok(None) => "returned no value".into(),
                    Err(failure) => why(&failure),
                };
                self.line(format!("  send: {shown}, {}", ms(answer.elapsed)))
            }
            Outgoing::Product { message, .. } => {
                let sent = message.send();
                self.tell_events(message)?;
                self.line(match sent {
                    Ok(true) => "  the command would report it as sent",
                    Ok(false) | Err(_) => "  the command would report it as uncertain",
                })
            }
        }
    }

    /// Ask for the reply or the new message, and find out its id.
    fn begin(&mut self, step: Step, run: &Running) -> Outcome<i32> {
        let (label, change) = match step {
            Step::Make => ("make new outgoing message", Change::Make),
            _ => (
                "reply",
                Change::Reply {
                    original: run.original,
                    window: false,
                },
            ),
        };
        self.new_message(label, change, Duration::ZERO, run.end)
    }

    /// Let Mail make a message and find out its id. When Mail doesn't name it,
    /// its list is read until it has a new one, for at most `wait`.
    pub fn new_message(
        &mut self,
        label: &str,
        change: Change<'_>,
        wait: Duration,
        end: Instant,
    ) -> Outcome<i32> {
        let old = self.outgoing_ids(end);
        let acted = self.act(label, change, end)?;
        if let Some(id) = acted.reply.as_ref().and_then(describe::outgoing_id) {
            return Ok(id);
        }
        // Mail may have made the message and only failed to name it.
        let asked = Instant::now();
        loop {
            let now = self.outgoing_ids(end);
            let (Some(old), Some(now)) = (&old, now) else {
                return failed("Mail named no message, and its list could not be read");
            };
            let new: Vec<_> = now.into_iter().filter(|id| !old.contains(id)).collect();
            match (&new[..], acted.failed) {
                ([id], _) => {
                    self.line(format!(
                        "  Mail did not name the message, but its list has one new, id {id}"
                    ))?;
                    return Ok(*id);
                }
                ([], Some(error)) => return failed(format!("{label}: {error:?}")),
                ([], None) if asked.elapsed() < wait => sleep(Duration::from_millis(200)),
                _ => {
                    return failed(format!(
                        "Mail named no message, and {} are new in its list",
                        new.len()
                    ))
                }
            }
        }
    }

    fn step(&mut self, step: Step, id: i32, run: &Running) -> Outcome<()> {
        let end = run.end;
        let text = cases::reply_text(run.case.name);
        let (label, change) = match step {
            Step::Reply | Step::Make => return failed("a case makes only one message"),
            Step::Subject(subject) => ("set the subject", Change::Subject(id, subject)),
            Step::AddTo(address) => ("add a To recipient", Change::AddTo(id, address)),
            Step::Text => ("set the content", Change::Content(id, &text)),
            Step::Sender(address) => ("set the sender", Change::Sender(id, address)),
            Step::ChangeTo(address) => (
                "change the first To recipient's address",
                Change::FirstTo(id, address),
            ),
            Step::ReplaceTo(address) => {
                self.act("remove the To recipients", Change::RemoveEveryTo(id), end)?;
                ("add a To recipient", Change::AddTo(id, address))
            }
            Step::Header => {
                self.show("number of header elements", Reading::HeaderCount(id), end)?;
                let header = Change::AddHeader(id, "Auto-Submitted", "auto-replied");
                self.act("make a header element Auto-Submitted", header, end)?;
                return self.show("number of header elements", Reading::HeaderCount(id), end);
            }
            Step::Properties => return self.list_properties(id, end),
            Step::ReadBack => return self.read_back(id, run.case.name, end),
            Step::Pause => {
                sleep(Duration::from_secs(1));
                return self.line("  waited one second");
            }
        };
        self.act(label, change, end).map(drop)
    }

    fn list_properties(&mut self, id: i32, end: Instant) -> Outcome<()> {
        let reading = Reading::Outgoing(id, OutgoingField::Everything);
        let shown = match self
            .process
            .read(reading, left(end).unwrap_or(EVENT))
            .result
        {
            Ok(Some(raw)) => {
                let raw = copy(raw);
                describe::properties(&raw).unwrap_or_else(|| describe::reply(&raw))
            }
            Ok(None) => "no value".into(),
            Err(failure) => why(&failure),
        };
        self.line(format!("  properties of the outgoing message: {shown}"))
    }

    pub fn read_back(&mut self, id: i32, case: &str, end: Instant) -> Outcome<()> {
        self.line("  read back:")?;
        for (field, name) in [
            (OutgoingField::Sender, "  sender"),
            (OutgoingField::To, "  To"),
            (OutgoingField::Cc, "  Cc"),
            (OutgoingField::Bcc, "  Bcc"),
            (OutgoingField::Subject, "  subject"),
            (OutgoingField::Visible, "  visible"),
            (OutgoingField::Content, "  content"),
        ] {
            let value = self.show_value(name, Reading::Outgoing(id, field), end)?;
            if let (OutgoingField::Content, Some(Value::Text(content))) = (field, value) {
                let notes = cases::content_notes(case, &content);
                self.line(format!("    content is {notes}"))?;
            }
        }
        Ok(())
    }

    // -- after sending

    fn outgoing_message(&mut self, when: &str, id: i32, end: Instant) -> Outcome<()> {
        self.line(format!("  the outgoing message {when}:"))?;
        for (name, field) in [
            ("  id", OutgoingField::Id),
            ("  subject", OutgoingField::Subject),
            ("  visible", OutgoingField::Visible),
        ] {
            self.show(name, Reading::Outgoing(id, field), end)?;
        }
        self.show(
            "  ids of all outgoing messages",
            Reading::EveryOutgoingId,
            end,
        )
    }

    /// Wait for the server to get more messages than it had `before`, and note
    /// meanwhile what is in the outbox.
    pub fn wait_for_arrival(
        &mut self,
        before: usize,
        issued: Instant,
        limit: Duration,
        case_end: Instant,
    ) -> Outcome<bool> {
        let end = case_end.min(issued + limit);
        let (mut outbox, mut arrival) = (None, None);
        let mut next_look = Instant::now();
        while arrival.is_none() && Instant::now() < end {
            if arrived()? > before {
                arrival = Some(issued.elapsed());
            }
            if Instant::now() >= next_look {
                self.note_outbox(&mut outbox, issued, end)?;
                next_look = Instant::now() + Duration::from_secs(1);
            }
            sleep(Duration::from_millis(50));
        }
        let shown = match arrival {
            Some(time) => format!("arrived {} after send was asked", ms(time)),
            None => format!("NONE arrived within {}", ms(issued.elapsed())),
        };
        self.line(format!("  message at the made-up server: {shown}"))?;
        if arrival.is_none() {
            self.show(
                "subjects in the outbox",
                Reading::Subjects(Mailbox::Outbox),
                case_end,
            )?;
        }
        Ok(arrival.is_some())
    }

    fn note_outbox(
        &mut self,
        last: &mut Option<Option<i64>>,
        since: Instant,
        end: Instant,
    ) -> Outcome<()> {
        let count = self.known(Reading::MailCount(Mailbox::Outbox), end);
        let count = count.as_ref().and_then(decode::int);
        if *last != Some(count) {
            *last = Some(count);
            self.line(format!(
                "  mails in the outbox: {}, {} after send was asked",
                shown_count(count),
                ms(since.elapsed())
            ))?;
        }
        Ok(())
    }

    fn message_ids(&self, mailbox: Mailbox, end: Instant) -> Option<Vec<String>> {
        match self.known(Reading::MessageIds(mailbox), end)? {
            Value::List(ids) => ids.iter().map(decode::text).collect(),
            _ => None,
        }
    }

    /// The copy in Sent and the mark on the original.
    fn filed(&mut self, run: &Running, old: Option<&[String]>) -> Outcome<()> {
        let started = Instant::now();
        let wait = if run.case.undeliverable {
            Duration::ZERO
        } else {
            FILED
        };
        let end = run.end.min(started + wait + Duration::from_secs(1));
        loop {
            let copies = self.message_ids(Mailbox::Sent, run.end);
            let new = old.zip(copies).map(|(old, copies)| {
                let mut copies = copies;
                copies.retain(|id| !old.contains(id));
                copies
            });
            let answered = self.known(
                Reading::Original(run.original, OriginalField::WasRepliedTo),
                run.end,
            );
            let complete = new.as_ref().is_some_and(|new| !new.is_empty())
                && answered == Some(Value::Bool(true));
            if complete || Instant::now() >= end {
                let new = new.map_or("could not be read".into(), |new| format!("{new:?}"));
                let answered = answered
                    .as_ref()
                    .map_or("could not be read".into(), describe::value);
                let time = ms(started.elapsed());
                self.line(format!(
                    "  message ids new in Mail's Sent mailbox: {new}, {time} after waiting for it"
                ))?;
                return self.line(format!(
                    "  'was replied to' of the original: {answered}, {time} after waiting for it"
                ));
            }
            sleep(Duration::from_millis(500));
        }
    }

    /// After a case that could not be delivered, when the server takes mail
    /// again: does Mail send the message by itself, and can an event remove it?
    pub fn reply_outbox(&mut self) -> Outcome<()> {
        let started = Instant::now();
        let end = started + CASE;
        self.line("  after the server takes mail again:")?;
        let mut last = None;
        let mut came = false;
        while !came && started.elapsed() < ARRIVAL {
            came = arrived()? > 0;
            let count = self.known(Reading::MailCount(Mailbox::Outbox), end);
            let count = count.as_ref().and_then(decode::int);
            if last != Some(count) {
                last = Some(count);
                self.line(format!(
                    "    mails in the outbox: {}, after {}",
                    shown_count(count),
                    ms(started.elapsed())
                ))?;
            }
            if count == Some(0) && started.elapsed() > Duration::from_secs(10) {
                break;
            }
            sleep(Duration::from_millis(500));
        }
        self.line(if came {
            format!("    Mail sent the message, {}", ms(started.elapsed()))
        } else {
            format!("    Mail sent nothing within {}", ms(started.elapsed()))
        })?;
        if last != Some(Some(0)) {
            self.show(
                "  subjects in the outbox",
                Reading::Subjects(Mailbox::Outbox),
                end,
            )?;
            self.act("  delete the outbox's mails", Change::EmptyOutbox, end)?;
            sleep(Duration::from_secs(2));
            self.show(
                "  mails in the outbox then",
                Reading::MailCount(Mailbox::Outbox),
                end,
            )?;
        }
        self.windows("at the end", end).map(drop)
    }

    // -- asking and writing

    /// Mail's own list of windows and whether it says it is in front. Returns
    /// the ids of the windows.
    pub fn windows(&mut self, when: &str, end: Instant) -> Outcome<Option<Value>> {
        self.line(format!("  Mail's windows {when}:"))?;
        for (name, field) in [
            ("  titles", WindowField::Title),
            ("  visible", WindowField::Visible),
        ] {
            self.show(name, Reading::EveryWindow(field), end)?;
        }
        self.show("  Mail says it is in front", Reading::Frontmost, end)?;
        self.show_value("  ids", Reading::EveryWindow(WindowField::Id), end)
    }

    fn show(&mut self, name: &str, reading: Reading<'_>, end: Instant) -> Outcome<()> {
        self.show_value(name, reading, end).map(drop)
    }

    fn show_value(
        &mut self,
        name: &str,
        reading: Reading<'_>,
        end: Instant,
    ) -> Outcome<Option<Value>> {
        let Some(time) = left(end) else {
            self.line(format!("  {name}: not asked, the case's time was over"))?;
            return Ok(None);
        };
        let answer = self.process.read(reading, time);
        let (shown, value) = match answer.result {
            Ok(Some(raw)) => {
                let raw = copy(raw);
                (describe::reply(&raw), Some(raw.value()))
            }
            Ok(None) => ("no value".into(), None),
            Err(failure) => (why(&failure), None),
        };
        self.line(format!("  {name}: {shown}, {}", ms(answer.elapsed)))?;
        Ok(value)
    }

    /// Change something and write what came back. A failure is a result, so the
    /// case goes on.
    pub fn act(&mut self, name: &str, change: Change<'_>, end: Instant) -> Outcome<Acted> {
        let Some(time) = left(end) else {
            return failed(format!("the case's time was over before: {}", name.trim()));
        };
        let answer = self.process.change(change, time);
        let failed = answer.result.as_ref().err().map(|failure| failure.error);
        let (shown, reply) = match answer.result {
            Ok(Some(raw)) => {
                let raw = copy(raw);
                (format!("returned {}", describe::reply(&raw)), Some(raw))
            }
            Ok(None) => ("returned no value".into(), None),
            Err(failure) => (why(&failure), None),
        };
        self.line(format!("  {name}: {shown}, {}", ms(answer.elapsed)))?;
        if failed.is_some_and(timed_out) {
            // Mail still works on it, and the next event would only wait too.
            self.wait_for_mail(end)?;
        }
        Ok(Acted { reply, failed })
    }

    pub fn wait_for_mail(&mut self, end: Instant) -> Outcome<()> {
        let started = Instant::now();
        while let Some(time) = left(end) {
            if self.process.ask(Question::AppName, time).result.is_ok() {
                return self.line(format!(
                    "    after that deadline Mail answered nothing for another {}",
                    ms(started.elapsed())
                ));
            }
            sleep(Duration::from_millis(500));
        }
        failed("Mail stopped answering")
    }
}

/// What a running case needs to know.
struct Running {
    case: &'static Case,
    /// The id of the mail to reply to.
    original: i32,
    end: Instant,
    /// When `send` returned.
    sent: Option<Instant>,
}

/// The time an event may take, or `None` when none is left.
pub fn left(end: Instant) -> Option<Duration> {
    let left = end.saturating_duration_since(Instant::now()).min(EVENT);
    (left >= Duration::from_millis(50)).then_some(left)
}

fn shown_count(count: Option<impl ToString>) -> String {
    count.map_or("an unknown number of".into(), |count| count.to_string())
}
