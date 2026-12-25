//! Lets programs make messages in Mail until it answers no program any more, and
//! asks the commands and the reader for one address what they say near the limit
//! and at it. Only a test Mac runs it. Mail has to be started again afterwards,
//! which `run-mail-limit.sh` does.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cerebellum::mail_address_desk::{notes, MailOfAddress};
use cerebellum::mail_desk::{made_by_programs, CommandMessage, Email, Made, Replies};
use cerebellum_macos::apple_mail::{inbox_probe::Question, reply_probe::Change};
use serde_json::json;

use crate::answers::{not_listed, Case, THROWN_AWAY};
use crate::describe;
use crate::guard::{self, ADDRESS};
use crate::limit_case::{Asked, Seen, NEARLY};
use crate::reply::{arrived, timed_out, why};
use crate::run::{failed, reply as copy, Outcome, Probe, Stop};
use crate::text_cases::RECIPIENT;

/// The most time the whole case gets.
const CASE: Duration = Duration::from_secs(15 * 60);
/// Mail may need this long for its first message.
const EVENT: Duration = Duration::from_secs(30);
/// More messages than Mail can make in one run.
const MOST: usize = 80;

/// The calls that are made near the limit and again at it.
struct Calls<'a> {
    mail: &'a MailOfAddress,
    replies: &'a Replies,
    /// The mail to answer and to read.
    id: &'a str,
    text: &'a str,
}

impl Probe {
    /// `name` is a case of `mail_answers.py`, whose mail is read and answered.
    pub fn limit_case(&mut self, name: &str) -> Outcome<()> {
        let mut seen = Seen::default();
        let result = self.whole_limit_case(name, &mut seen);
        self.line("\nWhat has to be true and is not:")?;
        let problems = seen.problems();
        for problem in &problems {
            self.line(format!("  {problem}"))?;
        }
        if problems.is_empty() {
            self.line("  nothing")?;
        }
        result?;
        if problems.is_empty() {
            Ok(())
        } else {
            failed("Mail's limit is not dealt with as it has to be")
        }
    }

    fn whole_limit_case(&mut self, name: &str, seen: &mut Seen) -> Outcome<()> {
        self.line("\nMail near and at the limit of messages that programs make")?;
        let end = Instant::now() + CASE;
        guard::surroundings(&self.facts(end)).map_err(Stop::Refused)?;
        let mail = MailOfAddress::in_apple_mail(ADDRESS).map_err(Stop::Failed)?;
        let replies = Replies::in_apple_mail(&mail).map_err(Stop::Failed)?;
        let listed = mail.read("messages.list", &json!({"limit": 50}));
        let listed = listed.map_err(Stop::Failed)?.reply;
        let case = Case::read(name)?;
        let Some((id, _)) = case.find(&listed) else {
            return Err(not_listed(name, &listed));
        };
        let calls = Calls {
            mail: &mail,
            replies: &replies,
            id: &id,
            text: &case.text,
        };

        let sent = arrived()?;
        self.make_until(end, |made| made.messages >= NEARLY)?;
        let (made, outgoing) = (self.made()?, self.outgoing_ids(end));
        self.line(format!("  near the limit, {} messages:", made.messages))?;
        self.ask_for_emails(&calls, &mut seen.nearly)?;
        let now = (self.made()?, self.outgoing_ids(end));
        seen.made = Some((made.messages as usize, now.0.messages as usize));
        seen.outgoing = outgoing.zip(now.1).map(|(old, now)| (old.len(), now.len()));

        self.make_until_silent(end)?;
        self.line("  at the limit:")?;
        self.ask_for_emails(&calls, &mut seen.used_up)?;
        self.read_mail(&calls, &mut seen.used_up)?;
        seen.sent = Some((sent, arrived()?));
        Ok(())
    }

    pub fn made(&self) -> Outcome<Made> {
        let made = made_by_programs(&self.process);
        made.or_else(|tried| {
            failed(format!(
                "macOS didn't tell Mail's worker threads in {} ms of trying",
                tried.as_millis()
            ))
        })
    }

    /// Make one message to throw away. False if Mail gave no answer.
    fn throw_away(&mut self) -> Outcome<bool> {
        let made = self.process.change(Change::Make, EVENT);
        let raw = match made.result {
            Ok(raw) => raw,
            Err(failure) if timed_out(failure.error) => return Ok(false),
            Err(failure) => return failed(format!("make a message: {}", why(&failure))),
        };
        // Mail keeps it as a draft at the made-up server, where its subject says
        // whose it is. Without an id it stays without one.
        let id = raw.and_then(|raw| describe::outgoing_id(&copy(raw)));
        for change in id
            .into_iter()
            .flat_map(|id| [Change::Subject(id, THROWN_AWAY), Change::Close(id)])
        {
            if self
                .process
                .change(change, EVENT)
                .result
                .is_err_and(|failure| timed_out(failure.error))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn make_until(&mut self, end: Instant, enough: impl Fn(&Made) -> bool) -> Outcome<()> {
        for _ in 0..MOST {
            if enough(&self.made()?) {
                return Ok(());
            }
            if Instant::now() >= end {
                return failed("the case's time was over");
            }
            if !self.throw_away()? {
                // Mail may only have been slow.
                self.wait_for_mail(Instant::now() + EVENT)?;
            }
        }
        // Mail on macOS 15 and 26 doesn't keep a worker thread for each message.
        let counted = self.made()?.messages;
        if self.process.ask(Question::AppName, EVENT).result.is_err() {
            return failed("Mail stopped answering");
        }
        failed(format!(
            "Mail made {MOST} messages and still answers, and only {counted} of them count"
        ))
    }

    fn make_until_silent(&mut self, end: Instant) -> Outcome<()> {
        for made in 0..MOST {
            if Instant::now() >= end {
                return failed("the case's time was over");
            }
            if self.throw_away()? {
                continue;
            }
            let now = self.made()?;
            if now.used_up {
                return self.line(format!(
                    "  Mail answers nothing after {made} more, with {} blocked threads",
                    now.messages
                ));
            }
            self.wait_for_mail(Instant::now() + EVENT)?;
        }
        failed(format!("Mail still answers after {MOST} more messages"))
    }

    fn ask_for_emails(&mut self, calls: &Calls<'_>, seen: &mut Vec<Asked>) -> Outcome<()> {
        // The notes of earlier calls aren't about these.
        drop(notes());
        for (what, send) in [("create_draft", false), ("send", true)] {
            let email = Email {
                from: ADDRESS,
                to: &[RECIPIENT.to_owned()],
                subject: "Kit message that must not be made",
                body: "Kit message that must not be made",
                send,
            };
            let mut message = CommandMessage::new(&email).map_err(Stop::Failed)?;
            // Never sent or saved here, whatever came of it.
            let built = message.build();
            let events = message.events();
            let reply = match message.refusal() {
                Some(reply) => reply.clone(),
                None => json!({"kit": format!("{built:?}, and a message may be made")}),
            };
            self.keep(
                seen,
                Asked {
                    what,
                    reply,
                    events: events.len(),
                    card: false,
                },
            )?;
        }
        let shown = Arc::new(AtomicBool::new(false));
        let at_card = Arc::clone(&shown);
        let answered = calls.replies.answer(
            calls.id,
            calls.text,
            Box::new(move |_| {
                at_card.store(true, Ordering::Release);
                false
            }),
            Box::new(|_| Err("no reply may leave in this case".into())),
        );
        let (answered, in_mail) = answered.map_err(Stop::Failed)?;
        let asked = Asked {
            what: "messages.reply",
            reply: answered.reply,
            events: in_mail.events.len(),
            card: answered.card.is_some() || shown.load(Ordering::Acquire),
        };
        self.keep(seen, asked)
    }

    fn read_mail(&mut self, calls: &Calls<'_>, seen: &mut Vec<Asked>) -> Outcome<()> {
        let one = json!({"id": calls.id});
        for (what, answer) in [
            (
                "messages.list",
                calls.mail.read("messages.list", &json!({"limit": 5})),
            ),
            ("messages.get", calls.mail.read("messages.get", &one)),
            ("mail_address_new", Ok(calls.mail.check(None))),
        ] {
            let answer = answer.map_err(Stop::Failed)?;
            self.line(format!(
                "    {what} took {:.1} s",
                answer.took.as_secs_f64()
            ))?;
            self.keep(
                seen,
                Asked {
                    what,
                    reply: answer.reply,
                    events: 0,
                    card: false,
                },
            )?;
        }
        Ok(())
    }

    fn keep(&mut self, seen: &mut Vec<Asked>, asked: Asked) -> Outcome<()> {
        self.line(format!("    {}: {}", asked.what, asked.reply))?;
        let notes = notes();
        for note in &notes {
            self.line(format!("      {note}"))?;
        }
        if !notes.iter().any(|note| note.contains("worker threads")) {
            self.line("      Mail's worker threads: not read")?;
        }
        seen.push(asked);
        Ok(())
    }
}
