//! Lets `messages.reply` answer made-up mails in the real Mail and writes down
//! what it said and what Mail then looked like. Only a test Mac runs it, and
//! `mail_answers.py` judges the results with what the made-up server knows.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cerebellum::mail_address_desk::{self, MailOfAddress};
use cerebellum::mail_desk::{temporary_signatures, Replies};
use cerebellum_macos::apple_mail::inbox_probe::{MailField, Mails, Question};
use cerebellum_macos::apple_mail::reply_probe::{Change, OutgoingField, Reading};
use cerebellum_macos::apple_mail::{ReceivedField, ReceivedValue};
use serde_json::{json, Value};

use crate::guard::{self, ADDRESS};
use crate::reply::{arrived, private_folder};
use crate::run::{failed, Outcome, Probe, Stop};
use crate::source_calls::simple_name;
use crate::text::ARRIVAL;
use crate::{decode, describe};

/// The most time one case gets, with everything around the reply.
const CASE: Duration = Duration::from_secs(300);
/// Right after its start Mail may need 26 seconds for its first message.
const FIRST_MAKE: Duration = Duration::from_secs(120);
/// How fast Mail makes a message once it is ready.
const READY: Duration = Duration::from_secs(2);
const TRIES: usize = 4;
/// How long Mail gets to notice that a mail left the inbox.
const MOVED: Duration = Duration::from_secs(120);
const QUESTION: Duration = Duration::from_secs(15);
/// Mail lists the inbox of its only account first.
const ONLY_INBOX: i32 = 1;
/// Subjects of the messages that this program makes besides the replies.
/// `mail_answers.py` tells them from the replies by these.
pub const THROWN_AWAY: &str = "Kit message to throw away";
const OPEN: &str = "Kit message that stays open";

/// One step of `run-mail-answers.sh`.
pub enum Answers<'a> {
    /// Wait until Mail is ready to make messages.
    Ready,
    /// Answer the mails of these cases, one right after the other.
    Reply(Around, Vec<&'a str>),
    /// What is left after all replies.
    End,
}

/// What else happens during a reply.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Around {
    Nothing,
    /// Another outgoing message is open.
    OpenMessage,
    /// The mail leaves the inbox while the card is shown.
    Move,
}

impl<'a> Answers<'a> {
    pub fn read(args: &[&'a str]) -> Option<Self> {
        let (around, names) = match args {
            ["ready"] => return Some(Self::Ready),
            ["end"] => return Some(Self::End),
            ["reply", names @ ..] if !names.is_empty() => (Around::Nothing, names),
            ["open", name] => (Around::OpenMessage, std::slice::from_ref(name)),
            ["moved", name] => (Around::Move, std::slice::from_ref(name)),
            _ => return None,
        };
        names
            .iter()
            .all(|name| simple_name(name))
            .then(|| Self::Reply(around, names.to_vec()))
    }
}

/// A made-up mail and the answer to it, as `mail_answers.py load` wrote them.
pub struct Case {
    from: String,
    pub text: String,
    message_id: Option<String>,
}

impl Case {
    pub fn read(name: &str) -> Outcome<Self> {
        let path = private_folder()?.join(format!("answer-{name}.json"));
        let case: Value = serde_json::from_slice(&std::fs::read(path)?)
            .map_err(|error| Stop::Failed(format!("the case {name}: {error}")))?;
        match (case["from"].as_str(), case["text"].as_str()) {
            (Some(from), Some(text)) => Ok(Self {
                from: from.into(),
                text: text.into(),
                message_id: case["message_id"].as_str().map(str::to_owned),
            }),
            _ => failed(format!("the case {name} is incomplete")),
        }
    }

    /// The mail's id and its number in Mail. Each case has a sender of its own.
    pub fn find(&self, listed: &Value) -> Option<(String, i32)> {
        let mut found = listed["items"]
            .as_array()?
            .iter()
            .filter(|item| item["from"]["address"] == self.from);
        let (Some(item), None) = (found.next(), found.next()) else {
            return None;
        };
        let id = item["id"].as_str()?;
        let number = mail_address_desk::number(id)?.try_into().ok()?;
        Some((id.to_owned(), number))
    }
}

/// The case's mail isn't in the reader's list, or it is there twice. The senders are
/// made up, so the message can name them.
pub fn not_listed(name: &str, listed: &Value) -> Stop {
    let senders: Vec<_> = listed["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| item["from"]["address"].as_str().unwrap_or("?"))
        .collect();
    let mut rest = listed.clone();
    if let Some(rest) = rest.as_object_mut() {
        rest.remove("items");
    }
    Stop::Failed(format!(
        "the reader doesn't list the mail of case {name}. It lists {} mails, from {senders:?}, and says {rest}",
        senders.len()
    ))
}

fn ask_server(request: &Value) -> Outcome<()> {
    let mut server = UnixStream::connect(private_folder()?.join("control"))?;
    server.set_read_timeout(Some(QUESTION))?;
    writeln!(server, "{request}")?;
    let mut answer = String::new();
    BufReader::new(server).read_line(&mut answer)?;
    match serde_json::from_str::<Value>(&answer) {
        Ok(answer) if answer.get("error").is_none() => Ok(()),
        _ => failed(format!("the made-up server said: {}", answer.trim())),
    }
}

fn keep(name: &str, seen: &Value) -> Outcome<()> {
    let path = private_folder()?.join(format!("seen-{name}.json"));
    Ok(std::fs::write(path, seen.to_string())?)
}

fn why(stop: &Stop) -> &str {
    match stop {
        Stop::Failed(why) | Stop::Refused(why) | Stop::UsedUp(why) => why,
        Stop::PermissionAsked => "macOS asks for permission",
    }
}

impl Probe {
    pub fn answers(&mut self, step: &Answers<'_>) -> Outcome<()> {
        match step {
            Answers::Ready => self.ready_to_answer(),
            Answers::Reply(around, names) => self.answer(*around, names),
            Answers::End => self.after_the_answers(),
        }
    }

    /// The first message after Mail's start takes far longer than a command
    /// waits. That says nothing about a reply, so it happens here once.
    fn ready_to_answer(&mut self) -> Outcome<()> {
        self.line("\nMessages to throw away, until Mail makes one quickly:")?;
        guard::surroundings(&self.facts(Instant::now() + CASE)).map_err(Stop::Refused)?;
        let end = Instant::now() + FIRST_MAKE;
        for _ in 0..TRIES {
            let started = Instant::now();
            let made = self.new_message("make", Change::Make, QUESTION, end);
            let took = started.elapsed();
            let id = match made {
                Ok(id) => id,
                Err(Stop::Failed(why)) => {
                    self.line(format!("  {why}"))?;
                    continue;
                }
                Err(stop) => return Err(stop),
            };
            self.act("name it", Change::Subject(id, THROWN_AWAY), end)?;
            self.act("close it", Change::Close(id), end)?;
            if took < READY {
                return Ok(());
            }
        }
        failed("Mail does not make a message in time")
    }

    fn answer(&mut self, around: Around, names: &[&str]) -> Outcome<()> {
        let mut seen = vec![json!({}); names.len()];
        let result = self.whole_answer(around, names, &mut seen);
        let kit = result.as_ref().err().map(why);
        for (name, seen) in names.iter().zip(&mut seen) {
            seen["kit"] = json!(kit);
            keep(name, seen)?;
        }
        result
    }

    fn whole_answer(&mut self, around: Around, names: &[&str], seen: &mut [Value]) -> Outcome<()> {
        self.line(format!("\nCase {}", names.join(", ")))?;
        let end = Instant::now() + CASE;
        guard::surroundings(&self.facts(end)).map_err(Stop::Refused)?;
        let mail = MailOfAddress::in_apple_mail(ADDRESS).map_err(Stop::Failed)?;
        let replies = Replies::in_apple_mail(&mail).map_err(Stop::Failed)?;
        let listed = mail.read("messages.list", &json!({"limit": 50}));
        let listed = listed.map_err(Stop::Failed)?.reply;
        let mut cases = Vec::new();
        for (name, seen) in names.iter().zip(&mut *seen) {
            let case = Case::read(name)?;
            let Some((id, number)) = case.find(&listed) else {
                return Err(not_listed(name, &listed));
            };
            seen["read_before"] = self.read_state(number);
            cases.push((case, id, number));
        }
        let other = match around {
            Around::OpenMessage => {
                let id = self.open_message(end)?;
                seen[0]["other_before"] = self.whole_message(id, end);
                Some(id)
            }
            _ => None,
        };

        let before = arrived()?;
        let mut may_have_left = 0;
        let mut issued = Instant::now();
        for ((case, id, number), seen) in cases.iter().zip(&mut *seen) {
            let left_inbox = Arc::new(AtomicBool::new(false));
            let at_card: Box<dyn FnOnce(&Value) -> bool + Send> = match around {
                Around::Move => {
                    let (mut twin, left_inbox) = (self.twin()?, Arc::clone(&left_inbox));
                    let (message_id, number) = (case.message_id.clone(), *number);
                    Box::new(move |_: &Value| {
                        let left = twin.move_out(message_id, number).unwrap_or(false);
                        left_inbox.store(left, Ordering::Release);
                        left
                    })
                }
                _ => Box::new(|_: &Value| true),
            };
            // The same check as before every other sending of this program. It
            // is the last thing before the event, when nothing changes any more.
            let twin = self.twin()?;
            let check = Box::new(move |message| {
                let end = Instant::now() + 2 * QUESTION;
                twin.permit(message, end).map(drop)
            });
            let answered = replies.answer(id, &case.text, at_card, check);
            let (answered, in_mail) = answered.map_err(Stop::Failed)?;
            issued = Instant::now();
            for event in &in_mail.events {
                self.line(format!("  command, {event}"))?;
            }
            self.line(format!(
                "  messages.reply after {:.1} s, {:.1} s of them in Mail: {}",
                answered.took.as_secs_f64(),
                in_mail.time.as_secs_f64(),
                answered.reply
            ))?;
            let status = answered.reply["result"]["status"].as_str();
            may_have_left += usize::from(matches!(status, Some("sent" | "uncertain")));
            seen["reply"] = answered.reply.clone();
            if let Some(card) = answered.card {
                self.line(format!("  the card besides the email: {}", card["facts"]))?;
            }
            seen["took_ms"] = json!(answered.took.as_millis() as u64);
            seen["mail_ms"] = json!(in_mail.time.as_millis() as u64);
            seen["files"] = json!(in_mail.files);
            if around == Around::Move {
                seen["left_inbox"] = json!(left_inbox.load(Ordering::Acquire));
            }
        }
        if may_have_left > 0 {
            self.wait_for_arrival(before + may_have_left - 1, issued, ARRIVAL, end)?;
        }

        let left = temporary_signatures();
        self.line(format!("  temporary signatures left: {left:?}"))?;
        for ((_, _, number), seen) in cases.iter().zip(&mut *seen) {
            seen["read_after"] = self.read_state(*number);
        }
        if let Some(id) = other {
            seen[0]["other_after"] = self.whole_message(id, end);
            // The later cases must not depend on it.
            self.act("close the other message", Change::Close(id), end)?;
        }
        Ok(())
    }

    /// Another `Probe` for the same Mail and report, for another thread.
    fn twin(&self) -> Outcome<Self> {
        Ok(Self {
            process: self.process,
            report: self.report.try_clone()?,
        })
    }

    /// Asked without the reader, so that its own answer doesn't have to be
    /// believed. Null if Mail didn't say.
    fn read_state(&self, number: i32) -> Value {
        let field = ReceivedField::Read;
        match self.process.received(ONLY_INBOX, number, field, QUESTION) {
            Ok(ReceivedValue::Flag(read)) => json!(read),
            _ => Value::Null,
        }
    }

    fn open_message(&mut self, end: Instant) -> Outcome<i32> {
        let id = self.new_message("make another message", Change::Make, QUESTION, end)?;
        for (what, change) in [
            ("its subject", Change::Subject(id, OPEN)),
            ("its recipient", Change::AddTo(id, "open@example.com")),
            ("its content", Change::Content(id, "Not finished yet.")),
        ] {
            if let Some(error) = self.act(what, change, end)?.failed {
                return failed(format!("the other message has not {what}: {error:?}"));
            }
        }
        Ok(id)
    }

    /// Everything a person would see of an outgoing message, or null if Mail
    /// didn't say one of it.
    fn whole_message(&self, id: i32, end: Instant) -> Value {
        let fields = [
            ("sender", OutgoingField::Sender),
            ("To", OutgoingField::To),
            ("Cc", OutgoingField::Cc),
            ("Bcc", OutgoingField::Bcc),
            ("subject", OutgoingField::Subject),
            ("content", OutgoingField::Content),
            ("visible", OutgoingField::Visible),
        ];
        let read = fields.into_iter().map(|(name, field)| {
            let value = self.known(Reading::Outgoing(id, field), end)?;
            Some((name.to_owned(), json!(describe::value(&value))))
        });
        let read: Option<serde_json::Map<_, _>> = read.collect();
        read.map_or(Value::Null, Value::Object)
    }

    /// Let the server move a mail to another folder, and wait until Mail no
    /// longer has it in the inbox. Says whether that happened.
    fn move_out(&mut self, message_id: Option<String>, number: i32) -> Outcome<bool> {
        let Some(message_id) = message_id else {
            return failed("the mail to move has no Message-ID");
        };
        ask_server(&json!({"command": "move-out", "message_id": message_id}))?;
        let started = Instant::now();
        while started.elapsed() < MOVED {
            if self.in_inbox(number) == Some(false) {
                let time = started.elapsed().as_secs_f64();
                self.line(format!("  the mail left Mail's inbox after {time:.1} s"))?;
                return Ok(true);
            }
            sleep(Duration::from_secs(1));
        }
        self.line("  Mail did NOT notice that the mail left the inbox")?;
        Ok(false)
    }

    fn in_inbox(&self, number: i32) -> Option<bool> {
        let count = self.inbox_count().ok()?;
        let all = Question::Inbox(Mails::Every, MailField::Id);
        let numbers = decode::mail_ids(&self.get(all).ok()?, count).ok()?;
        Some(numbers.contains(&number))
    }

    fn after_the_answers(&mut self) -> Outcome<()> {
        let mail = MailOfAddress::in_apple_mail(ADDRESS).map_err(Stop::Failed)?;
        // Counted first, because the replies' own clean-up starts with them.
        let left = temporary_signatures();
        let replies = Replies::in_apple_mail(&mail).map_err(Stop::Failed)?;
        let noted = replies.noted();
        self.line(format!(
            "\nAfter all replies: temporary signatures left: {left:?}; answered emails noted: {noted:?}"
        ))?;
        if left.as_ref().is_ok_and(|left| *left > 0) {
            replies.remove_left_signatures();
            let now = temporary_signatures();
            self.line(format!("  after the clean-up, signatures left: {now:?}"))?;
        }
        keep("end", &json!({"left": left.ok(), "noted": noted.ok()}))
    }
}
