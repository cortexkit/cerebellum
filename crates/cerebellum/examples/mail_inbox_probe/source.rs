//! Lets the reader for one mail address ask Mail, as its three operations do.
//! Only a test Mac runs it, and `mail_source.py` judges the answers.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use cerebellum::mail_address_desk::{Answer, MailOfAddress};
use cerebellum_macos::apple_mail::inbox_probe::{MailField, Mails, Question};
use cerebellum_macos::apple_mail::{ReceivedField, ReceivedValue};
use serde_json::{json, Value};

use crate::decode;
use crate::guard::ADDRESS;
use crate::run::{failed, Outcome, Probe, Stop};
use crate::source_calls::{after_check, after_page, line, page_input, Ask, Next, Source};

/// More calls than any inbox here needs, against a list or check without an end.
const MOST_CALLS: usize = 5_000;
/// For the questions that aren't part of the check.
const PATIENT: Duration = Duration::from_secs(120);
/// Mail lists the inbox of its only account first.
const ONLY_INBOX: i32 = 1;

struct Calls<'a> {
    label: &'a str,
    file: File,
    mail: MailOfAddress,
}

fn open(path: &Path) -> Outcome<File> {
    Ok(OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?)
}

impl<'a> Calls<'a> {
    fn new(label: &'a str, path: &Path) -> Outcome<Self> {
        Ok(Self {
            label,
            file: open(path)?,
            mail: MailOfAddress::in_apple_mail(ADDRESS).map_err(Stop::Failed)?,
        })
    }

    fn keep(&mut self, operation: &str, input: &Value, answer: Answer) -> Outcome<Value> {
        let timing = Some((answer.took, answer.pauses));
        let line = line(self.label, operation, input, &answer.reply, timing);
        writeln!(self.file, "{line}")?;
        Ok(answer.reply)
    }

    fn read(&mut self, operation: &str, input: &Value) -> Outcome<Value> {
        let answer = self.mail.read(operation, input).map_err(Stop::Failed)?;
        self.keep(operation, input, answer)
    }

    fn check(&mut self, cursor: Option<&str>) -> Outcome<Value> {
        let answer = self.mail.check(cursor);
        let input = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
        self.keep("mail_address_new", &input, answer)
    }

    /// Calls until the answers say that nothing is left.
    fn all(
        &mut self,
        mut cursor: Option<String>,
        ask: impl Fn(&mut Self, Option<&str>) -> Outcome<(Value, Next)>,
    ) -> Outcome<()> {
        for _ in 0..MOST_CALLS {
            let (reply, next) = ask(self, cursor.as_deref())?;
            match next {
                Next::Ended => return Ok(()),
                Next::From(next) => cursor = Some(next),
                Next::Stuck(why) => {
                    return failed(format!("{why}: {} {}", reply["outcome"], reply["reason"]))
                }
            }
        }
        failed("the calls did not come to an end")
    }

    fn list(&mut self) -> Outcome<()> {
        self.all(None, |calls, cursor| {
            let reply = calls.read("messages.list", &page_input(cursor))?;
            let next = after_page(cursor, &reply);
            Ok((reply, next))
        })
    }

    fn checks(&mut self, cursor: Option<&str>) -> Outcome<()> {
        self.all(cursor.map(str::to_owned), |calls, cursor| {
            let reply = calls.check(cursor)?;
            let next = after_check(&reply);
            Ok((reply, next))
        })
    }

    fn get(&mut self, id: &str) -> Outcome<()> {
        self.read("messages.get", &json!({"id": id})).map(drop)
    }
}

/// The three calls while no Mail runs. Nothing here may start one.
pub fn with_mail_closed(source: &Source<'_>, path: &Path) -> Outcome<()> {
    let Ask::Closed(id) = source.ask else {
        return failed("Mail is not running");
    };
    let mut calls = Calls::new(source.label, path)?;
    calls.read("messages.list", &page_input(None))?;
    calls.get(id)?;
    calls.check(None).map(drop)
}

impl Probe {
    pub fn read_for_one_address(&mut self, source: &Source<'_>, path: &Path) -> Outcome<()> {
        let label = source.label;
        match &source.ask {
            Ask::List => Calls::new(label, path)?.list(),
            Ask::Get(ids) => {
                let mut calls = Calls::new(label, path)?;
                ids.iter().try_for_each(|id| calls.get(id))
            }
            Ask::Check(cursor) => Calls::new(label, path)?.checks(*cursor),
            Ask::ReadStates(wanted) => {
                let states = self.read_states(wanted)?;
                let line = line(label, "read-state", &json!({}), &states, None);
                Ok(writeln!(open(path)?, "{line}")?)
            }
            Ask::Closed(_) => failed("Mail still runs"),
        }
    }

    /// Asks Mail about each mail without the reader, so that the reader's own
    /// answer doesn't have to be believed. A mail that can't be asked is null.
    fn read_states(&self, wanted: &[&str]) -> Outcome<Value> {
        let count = self.inbox_count()?;
        let all = |field| self.get(Question::Inbox(Mails::Every, field));
        let numbers = decode::mail_ids(&all(MailField::Id)?, count).map_err(Stop::Failed)?;
        let names = decode::texts(&all(MailField::MessageId)?, count).map_err(Stop::Failed)?;
        let state = |wanted: &str| {
            let bare = |name: &String| name.trim().trim_matches(['<', '>']) == wanted;
            let number = numbers[names.iter().position(bare)?];
            let asked = self
                .process
                .received(ONLY_INBOX, number, ReceivedField::Read, PATIENT);
            match asked {
                Ok(ReceivedValue::Flag(read)) => Some(read),
                _ => None,
            }
        };
        Ok(wanted
            .iter()
            .map(|wanted| ((*wanted).to_owned(), json!(state(wanted))))
            .collect::<serde_json::Map<_, _>>()
            .into())
    }
}
