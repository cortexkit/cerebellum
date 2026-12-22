//! Gets a text into a message in different ways, sends or saves the message,
//! and reports what Mail did. Only a test Mac runs it. What the recipient gets
//! is read by `mail_lab.py text-result`.

use std::thread::sleep;
use std::time::{Duration, Instant};

use cerebellum_macos::apple_mail::reply_probe::{
    Change, MessageFormat, Place, Reading, Setting, TextElement, WindowField,
};
use cerebellum_macos::apple_mail::{
    EventWindow, MailError, MailProcess, OutgoingMessage, ReadBack,
};

use crate::cases::{content_notes, reply_text};
use crate::decode::{self, Value};
use crate::guard::{self, ADDRESS};
use crate::reply::{arrived, mails_in, private_folder, timed_out, Outgoing};
use crate::run::{failed, Outcome, Probe, Stop};
use crate::text_cases::{
    self, Act, Element, End, ProductField, TextCase, OTHER_SENDER, PLACEHOLDER, PRODUCT_FIELDS,
    RECIPIENT,
};
use crate::watch::{ms, Summary};

/// The most time one case gets, except for what tidies up after it.
const CASE: Duration = Duration::from_secs(90);
/// Mail may hold a message back for some seconds, so that it can be undone.
const ARRIVAL: Duration = Duration::from_secs(40);
const DRAFT: Duration = Duration::from_secs(30);
/// How long to go on watching the screen afterwards.
const AFTERWARDS: Duration = Duration::from_secs(2);
/// How long a link gets to show up as an outgoing message.
const LINK: Duration = Duration::from_secs(5);
const TIDYING: Duration = Duration::from_secs(10);
/// The product tries once. This probe tries again, because the first event
/// after Mail's start can be slow and the text is what the case is about.
const MAKE_TRIES: usize = 3;
/// Holds the format for new messages that has to be put back. The run script
/// looks for this name.
const FORMAT_FILE: &str = "format-before";
/// Tells the run script that only a new start of Mail closes a window.
const RESTART_FILE: &str = "restart-mail";

struct Running {
    case: &'static TextCase,
    end: Instant,
    message: Option<Outgoing>,
    /// What went wrong without ending the case.
    notes: Vec<String>,
}

impl Running {
    fn note(&mut self, text: String) {
        self.notes.push(text);
    }
}

fn element(element: Element) -> TextElement {
    match element {
        Element::Paragraph => TextElement::Paragraph,
        Element::Word => TextElement::Word,
        Element::Character => TextElement::Character,
    }
}

impl Probe {
    pub fn text_case(&mut self, name: &str) -> Outcome<()> {
        let Some(case) = text_cases::find(name) else {
            return Err(Stop::Refused(format!("there is no case {name}")));
        };
        self.line(format!("\nCase {}: {}", case.name, case.title))?;
        self.wait_for_front(case.mail_in_front)?;
        let mut run = Running {
            case,
            end: Instant::now() + CASE,
            message: None,
            notes: Vec::new(),
        };
        let (result, watch) = self.watched(|probe| {
            let windows = probe.window_ids(run.end);
            let result = if case.plain {
                probe.in_plain_format(&mut run)
            } else {
                probe.whole_text_case(&mut run)
            };
            let tidied = probe.tidy_up(&run, windows);
            result.and_then(|ended| tidied.map(|()| ended))
        });
        for line in watch.iter().flat_map(|watch| watch.lines()) {
            self.line(format!("  {line}"))?;
        }
        let ended = match result {
            Ok(ended) => ended,
            // Until a person has answered, no case gets anything from Mail.
            Err(Stop::PermissionAsked) => return Err(Stop::PermissionAsked),
            Err(Stop::Failed(why) | Stop::Refused(why)) => {
                self.line(format!("  The case ended early: {why}"))?;
                run.notes.insert(0, why);
                "stopped"
            }
        };
        let summary = watch.map_or(
            Summary {
                visible: None,
                front: "?",
            },
            |watch| watch.summary(),
        );
        let seen = serde_json::json!({
            "title": case.title,
            "ended": ended,
            "why": run.notes.join("; "),
            "window_ms": summary.visible.map(|time| time.as_millis() as u64),
            "front": summary.front,
        });
        let path = private_folder()?.join(format!("seen-{}.json", case.name));
        Ok(std::fs::write(path, seen.to_string())?)
    }

    /// The run script has just asked macOS to bring an app to the front.
    fn wait_for_front(&mut self, mail: bool) -> Outcome<()> {
        let started = Instant::now();
        let wanted = Some(mail);
        while self.process.active() != wanted && started.elapsed() < Duration::from_secs(5) {
            sleep(Duration::from_millis(50));
        }
        let reached = if self.process.active() == wanted {
            "yes"
        } else {
            "NO"
        };
        let app = if mail { "Mail" } else { "another app" };
        self.line(format!("  {app} is in front at the start: {reached}"))
    }

    fn whole_text_case(&mut self, run: &mut Running) -> Outcome<&'static str> {
        if arrived()? > 0 {
            return failed("the made-up server's folder is not empty");
        }
        let answered = if run.case.answers_a_mail() {
            Some(self.original(run.case.name)?)
        } else {
            None
        };
        let started = Instant::now();
        for act in run.case.acts {
            if let Err(stop) = self.text_act(*act, answered.as_ref(), run) {
                // A link may have opened a window that is no outgoing message.
                self.windows("when the case ended", run.end)?;
                return Err(stop);
            }
        }
        self.line(format!(
            "  all events until the message was complete: {}",
            ms(started.elapsed())
        ))?;
        let Some(mut message) = run.message.take() else {
            return failed("the case has no message");
        };
        // Kept for tidying up, also when the sending fails.
        let id = message.id();
        run.message = Some(Outgoing::Id(id));
        if matches!(message, Outgoing::Id(_)) {
            self.read_back(id, run.case.name, run.end)?;
        }
        self.windows("before the last event", run.end)?;
        match run.case.end {
            End::Send => {
                let issued = self.checked_send(&mut message, run.end)?;
                if !self.wait_for_arrival(issued, ARRIVAL, run.end)? {
                    run.note("nothing arrived".into());
                }
                sleep(AFTERWARDS);
                Ok("sent")
            }
            End::Save => {
                self.save(&mut message, run)?;
                sleep(AFTERWARDS);
                Ok("saved")
            }
        }
    }

    fn text_act(
        &mut self,
        act: Act,
        answered: Option<&(i32, String)>,
        run: &mut Running,
    ) -> Outcome<()> {
        let end = run.end;
        let name = run.case.name;
        let (subject, text) = (text_cases::subject(name), reply_text(name));
        let link;
        let maker = match act {
            Act::Product => {
                let message = self.as_the_product(run)?;
                run.message = Some(Outgoing::Product(message));
                return Ok(());
            }
            Act::Pause => {
                sleep(Duration::from_secs(2));
                return self.line("  waited two seconds");
            }
            Act::Make => Some(("make new outgoing message", Change::Make, Duration::ZERO)),
            Act::MakeWith { visible } => Some((
                "make new outgoing message with properties",
                Change::MakeWith {
                    subject: &subject,
                    content: &text,
                    visible,
                },
                Duration::ZERO,
            )),
            Act::Reply { window } => {
                let Some(&(original, _)) = answered else {
                    return failed("the case has no mail to answer");
                };
                Some((
                    if window {
                        "reply with opening window"
                    } else {
                        "reply without opening window"
                    },
                    Change::Reply { original, window },
                    Duration::ZERO,
                ))
            }
            Act::Link { command, threaded } => {
                let answers = answered.map(|(_, id)| id.as_str()).filter(|_| threaded);
                link = text_cases::link(&subject, &text, answers);
                self.line(format!("  the link: {link}"))?;
                Some(if command {
                    ("mailto", Change::MailTo(&link), LINK)
                } else {
                    ("GetURL", Change::OpenLink(&link), LINK)
                })
            }
            _ => None,
        };
        if let Some((label, change, wait)) = maker {
            let id = self.new_message(label, change, wait, end)?;
            run.message = Some(Outgoing::Id(id));
            return Ok(());
        }
        let Some(id) = run.message.as_ref().map(Outgoing::id) else {
            return failed("the case has no message yet");
        };
        // Without the empty line the text would run into the quoted mail.
        let before_the_rest = format!("{text}\n\n");
        let (label, change) = match act {
            Act::Sender(sender) => ("set the sender", Change::Sender(id, sender)),
            Act::Subject => ("set the subject", Change::Subject(id, &subject)),
            Act::To => ("add the To recipient", Change::AddTo(id, RECIPIENT)),
            Act::Content => ("set the content", Change::Content(id, &text)),
            Act::Placeholder => (
                "set the content to one character",
                Change::Content(id, PLACEHOLDER),
            ),
            Act::InsertFirst(kind) => (
                "make the element at the beginning",
                Change::Insert(id, element(kind), Place::Beginning, &before_the_rest),
            ),
            Act::InsertLast(kind) => (
                "make the element at the end",
                Change::Insert(id, element(kind), Place::End, &text),
            ),
            Act::SetFirst(kind) => (
                "set the first element",
                Change::SetFirst(id, element(kind), &text),
            ),
            Act::SetEvery(kind) => (
                "set every element",
                Change::SetEvery(id, element(kind), &text),
            ),
            _ => return failed("a case makes only one message"),
        };
        match self.act(label, change, end)?.failed {
            None => {}
            Some(error) if timed_out(error) => run.note(format!("{label}: timed out")),
            Some(error) if act.puts_the_text_in() => {
                return failed(format!("{label}: {error:?}"));
            }
            Some(error) => run.note(format!("{label}: {error:?}")),
        }
        if act == Act::Sender(OTHER_SENDER) {
            self.line("    the received From header shows whether Mail took this name")?;
        }
        Ok(())
    }

    // -- the product's sequence

    /// One call of the product with the product's own time limit. `None` says
    /// that Mail didn't answer within it. The product ends its work there. Mail
    /// carries out the event all the same, so this case goes on and notes it.
    fn product_call<T>(
        &mut self,
        label: &str,
        run: &mut Running,
        call: impl FnOnce(MailProcess, &mut EventWindow) -> Result<T, MailError>,
    ) -> Outcome<Option<T>> {
        let left = run.end.saturating_duration_since(Instant::now());
        let mut window = EventWindow::new(run.end, left);
        let result = call(self.process, &mut window);
        let time = ms(window.spent());
        match result {
            Ok(value) => {
                self.line(format!("  product, {label}: ok, {time}"))?;
                Ok(Some(value))
            }
            Err(error) if timed_out(error) => {
                self.line(format!(
                    "  product, {label}: NO ANSWER within its limit, {time}. It would stop here."
                ))?;
                run.note(format!("the product would stop at: {label}"));
                self.wait_for_mail(run.end)?;
                Ok(None)
            }
            Err(error) => {
                self.line(format!("  product, {label}: FAILED: {error:?}, {time}"))?;
                failed(format!("{label}: {error:?}"))
            }
        }
    }

    /// The product's own functions in the order in which `make_and_set`,
    /// `construct` and `send` of `ability_use/host_command/mail.rs` call them.
    fn as_the_product(&mut self, run: &mut Running) -> Outcome<OutgoingMessage> {
        let name = run.case.name;
        let (subject, text) = (text_cases::subject(name), reply_text(name));
        self.product_call("read the accounts", run, |mail, window| {
            mail.accounts(window)
        })?;
        let mut made = None;
        for _ in 0..MAKE_TRIES {
            made = self.product_call("make", run, |mail, window| mail.make(window))?;
            if made.is_some() {
                break;
            }
            // The message whose id didn't come back in time.
            for id in self.outgoing_ids(run.end).into_iter().flatten() {
                self.act("  close it", Change::Close(id), run.end)?;
            }
        }
        let Some(mut message) = made else {
            return failed("make had no answer in time in any try");
        };
        for field in PRODUCT_FIELDS {
            let message = &mut message;
            match field {
                ProductField::Sender => self.product_call("set the sender", run, |mail, window| {
                    mail.set_sender(message, window, ADDRESS)
                }),
                ProductField::Subject => {
                    self.product_call("set the subject", run, |mail, window| {
                        mail.set_subject(message, window, &subject)
                    })
                }
                ProductField::Content => {
                    self.product_call("set the content", run, |mail, window| {
                        mail.set_content(message, window, &text)
                    })
                }
                ProductField::Recipient => {
                    self.product_call("add the To recipient", run, |mail, window| {
                        mail.add_to(message, window, RECIPIENT)
                    })
                }
                ProductField::NoSignature => {
                    self.product_call("clear the signature", run, |mail, window| {
                        mail.clear_signature(message, window)
                    })
                }
            }?;
        }
        self.product_read_back(&mut message, run)?;
        self.product_call("read the accounts", run, |mail, window| {
            mail.accounts(window)
        })?;
        self.product_read_back(&mut message, run)?;
        Ok(message)
    }

    fn product_read_back(
        &mut self,
        message: &mut OutgoingMessage,
        run: &mut Running,
    ) -> Outcome<()> {
        let read = self.product_call("read the message back", run, |mail, window| {
            mail.read_back(message, window)
        })?;
        let Some(read) = read else {
            return Ok(());
        };
        let ReadBack {
            sender,
            to,
            cc_count,
            bcc_count,
            attachment_count,
            subject,
            content,
        } = read;
        self.line(format!(
            "    sender {sender:?}, To {to:?}, subject {subject:?}"
        ))?;
        self.line(format!(
            "    {cc_count} Cc, {bcc_count} Bcc, {attachment_count} attachments"
        ))?;
        self.line(format!("    content {content:?}"))?;
        let notes = content_notes(run.case.name, &content);
        self.line(format!("    content is {notes}"))
    }

    // -- saving

    /// Save as a draft. It stays on the made-up server, so the recipients don't
    /// matter, but the account must still be the made-up one.
    fn save(&mut self, message: &mut Outgoing, run: &mut Running) -> Outcome<()> {
        guard::surroundings(&self.facts(run.end)).map_err(Stop::Refused)?;
        let before = mails_in("drafts")?;
        let issued = Instant::now();
        match message {
            Outgoing::Id(id) => {
                let failure = self.act("save", Change::Save(*id), run.end)?.failed;
                match failure {
                    None => {}
                    Some(error) if timed_out(error) => run.note("save: timed out".into()),
                    Some(error) => return failed(format!("save: {error:?}")),
                }
            }
            Outgoing::Product(message) => {
                self.product_call("save", run, |mail, window| {
                    mail.save(message, window, || Ok(()))
                })?;
                self.product_call("read the id", run, |mail, window| {
                    mail.read_id(message, window)
                })?;
            }
        }
        let end = run.end.min(issued + DRAFT);
        while mails_in("drafts")? <= before && Instant::now() < end {
            sleep(Duration::from_millis(50));
        }
        let time = ms(issued.elapsed());
        if mails_in("drafts")? > before {
            self.line(format!("  draft at the made-up server after {time}"))
        } else {
            run.note("no draft arrived".into());
            self.line(format!("  NO draft at the made-up server within {time}"))
        }
    }

    // -- the format for new messages

    fn in_plain_format(&mut self, run: &mut Running) -> Outcome<&'static str> {
        let before = match self.format(run.end) {
            Some(MessageFormat::Plain) => "plain",
            Some(MessageFormat::Rich) => "rich",
            None => return failed("Mail's format for new messages could not be read"),
        };
        // Written first, so that the run script can put it back if this program
        // ends in between.
        std::fs::write(private_folder()?.join(FORMAT_FILE), before)?;
        let change = Change::DefaultFormat(MessageFormat::Plain);
        let result = match self.act("set the default format to plain", change, run.end) {
            Ok(acted) => match acted.failed {
                Some(error) => failed(format!("the format can't be set: {error:?}")),
                None => {
                    let now = self.format(run.end);
                    self.line(format!("    the default format is now {now:?}"))?;
                    self.whole_text_case(run)
                }
            },
            Err(stop) => Err(stop),
        };
        self.put_format_back()?;
        result
    }

    fn format(&self, end: Instant) -> Option<MessageFormat> {
        match self.known(Reading::Setting(Setting::DefaultFormat), end)? {
            Value::Word(word) if &word == b"dmpt" => Some(MessageFormat::Plain),
            Value::Word(word) if &word == b"dmrt" => Some(MessageFormat::Rich),
            _ => None,
        }
    }

    /// Give Mail the format back that this folder remembers, if it does.
    pub fn put_format_back(&mut self) -> Outcome<()> {
        let path = private_folder()?.join(FORMAT_FILE);
        let format = match std::fs::read_to_string(&path).as_deref().map(str::trim) {
            Ok("plain") => MessageFormat::Plain,
            Ok("rich") => MessageFormat::Rich,
            Ok(_) => return failed("the remembered format is not readable"),
            Err(_) => return Ok(()),
        };
        let end = Instant::now() + TIDYING;
        self.act(
            "put the default format back",
            Change::DefaultFormat(format),
            end,
        )?;
        if self.format(end) != Some(format) {
            let text =
                format!("Mail's format for new messages could NOT be put back to {format:?}");
            self.line(format!("  {text}"))?;
            return failed(text);
        }
        self.line(format!("  the default format is {format:?} again"))?;
        Ok(std::fs::remove_file(path)?)
    }

    // -- afterwards

    fn window_ids(&self, end: Instant) -> Option<Vec<i32>> {
        match self.known(Reading::EveryWindow(WindowField::Id), end)? {
            Value::List(ids) => ids
                .iter()
                .map(|id| decode::int(id)?.try_into().ok())
                .collect(),
            _ => None,
        }
    }

    /// Leave nothing of this case open. A window that stays, for example because
    /// it asks something, keeps Mail from quitting, so the run script is then
    /// told to end Mail.
    fn tidy_up(&mut self, run: &Running, before: Option<Vec<i32>>) -> Outcome<()> {
        if let Ok(true) = self.close_everything_new(run, before) {
            return Ok(());
        }
        self.line("  A window may still be open, so Mail has to be started again")?;
        Ok(std::fs::write(private_folder()?.join(RESTART_FILE), "")?)
    }

    /// Close this case's message and every window that came up during it, without
    /// saving. Says whether all of them are gone.
    fn close_everything_new(&mut self, run: &Running, before: Option<Vec<i32>>) -> Outcome<bool> {
        let end = Instant::now() + TIDYING;
        if let Some(id) = run.message.as_ref().map(Outgoing::id) {
            let open = self.outgoing_ids(end).is_none_or(|ids| ids.contains(&id));
            if open {
                self.act("close the message without saving", Change::Close(id), end)?;
            }
        }
        let Some(before) = before else {
            return Ok(false);
        };
        for _ in 0..3 {
            // Mail may close the message's window only after its reply.
            sleep(Duration::from_millis(500));
            let Some(mut new) = self.window_ids(end) else {
                return Ok(false);
            };
            new.retain(|id| !before.contains(id));
            if new.is_empty() {
                return Ok(true);
            }
            for id in new {
                self.act(
                    "close a window without saving",
                    Change::CloseWindow(id),
                    end,
                )?;
            }
        }
        Ok(false)
    }
}
