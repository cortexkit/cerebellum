//! Chooses signatures in Mail's settings and sends messages that the commands
//! didn't make, to see which signature Mail adds by itself. Only a test Mac runs
//! it, and `mail_signatures.py` judges what arrives.

use std::thread::sleep;
use std::time::{Duration, Instant};

use cerebellum_macos::apple_mail::inbox_probe::{MailField, Mails, Question};
use cerebellum_macos::apple_mail::reply_probe::{Change, OutgoingField, Reading, Setting};
use cerebellum_macos::apple_mail::MailError;
use serde_json::{json, Value};

use crate::decode;
use crate::guard::{self, ADDRESS};
use crate::reply::{arrived, left, private_folder, Outgoing};
use crate::run::{failed, reply as copy, Outcome, Probe, Stop};
use crate::source_calls::simple_name;
use crate::text::ARRIVAL;
use crate::text_cases::{subject, RECIPIENT};

/// The most time one step gets.
const STEP: Duration = Duration::from_secs(120);
/// The person's own signatures, and an old one of ours. `mail_signatures.py`
/// tells them apart by their texts.
const OWN: [(&str, &str); 2] = [
    ("Own A", "Greetings from the own signature A"),
    ("Own B", "Greetings from the own signature B"),
];
const OLD: (&str, &str) = (
    "Alfonso temporary text 0f1e2d3c-4b5a-4678-9a0b-c1d2e3f40516",
    "SECRET TEXT OF ANOTHER EMAIL",
);
const NONE: &str = "none";
const RANDOM: &str = "randomly";
/// Holds what has to be put back. The run script looks for this name.
const BEFORE: &str = "signatures-before";

/// One step of `run-mail-signatures.sh`.
pub enum Signatures<'a> {
    Begin,
    /// The name that Mail's setting gets.
    Choose(&'static str),
    Plant,
    Message(&'a str),
    Reply(&'a str),
    Back,
}

impl<'a> Signatures<'a> {
    pub fn read(args: &[&'a str]) -> Option<Self> {
        match args {
            ["begin"] => Some(Self::Begin),
            ["choose", "none"] => Some(Self::Choose(NONE)),
            ["choose", "own"] => Some(Self::Choose(OWN[0].0)),
            ["choose", "random"] => Some(Self::Choose(RANDOM)),
            ["plant"] => Some(Self::Plant),
            ["message", name] if simple_name(name) => Some(Self::Message(name)),
            ["reply", name] if simple_name(name) => Some(Self::Reply(name)),
            ["back"] => Some(Self::Back),
            _ => None,
        }
    }
}

fn read_json(name: &str) -> Outcome<Value> {
    let bytes = std::fs::read(private_folder()?.join(name))?;
    serde_json::from_slice(&bytes).map_err(|error| Stop::Failed(format!("{name}: {error}")))
}

impl Probe {
    pub fn signatures(&mut self, step: &Signatures<'_>) -> Outcome<()> {
        let end = Instant::now() + STEP;
        guard::surroundings(&self.facts(end)).map_err(Stop::Refused)?;
        match step {
            Signatures::Begin => self.begin_signatures(end),
            Signatures::Choose(name) => self.choose_signature(name, end),
            Signatures::Plant => self.plant_old_signature(end),
            Signatures::Message(name) => self.plain_message(name, None, end),
            Signatures::Reply(name) => {
                let original = self.mail_to_answer(name)?;
                self.plain_message(name, Some(original), end)
            }
            Signatures::Back => self.put_signatures_back(end),
        }
    }

    fn signature_names(&self, end: Instant) -> Outcome<Vec<String>> {
        let Some(time) = left(end) else {
            return failed("no time was left for reading Mail's signatures");
        };
        let names = match self.process.read(Reading::EverySignature, time).result {
            // Mail says that it can't find them when there is none.
            Err(failure) if failure.error == MailError::ObjectGone => Some(Vec::new()),
            Ok(Some(raw)) => match copy(raw).value() {
                decode::Value::List(names) => names.iter().map(decode::text).collect(),
                _ => None,
            },
            _ => None,
        };
        names.map_or_else(|| failed("Mail's signatures could not be read"), Ok)
    }

    fn chosen_signature(&self, end: Instant) -> Outcome<String> {
        let chosen = self.known(Reading::Setting(Setting::SelectedSignature), end);
        chosen
            .as_ref()
            .and_then(decode::text)
            .map_or_else(|| failed("the chosen signature could not be read"), Ok)
    }

    /// Change something of Mail's settings, where a failure ends the step.
    fn must(&mut self, what: &str, change: Change<'_>, end: Instant) -> Outcome<()> {
        match self.act(what, change, end)?.failed {
            Some(error) => failed(format!("{what}: {error:?}")),
            None => Ok(()),
        }
    }

    fn begin_signatures(&mut self, end: Instant) -> Outcome<()> {
        let (names, chosen) = (self.signature_names(end)?, self.chosen_signature(end)?);
        self.line(format!(
            "\nSignatures before: {names:?}; chosen for new messages: {chosen}"
        ))?;
        if OWN
            .iter()
            .any(|(own, _)| names.iter().any(|name| name == own))
        {
            return failed("signatures of an earlier run are still there");
        }
        // Written first, so that the run script can put it back if this program
        // ends in between.
        let path = private_folder()?.join(BEFORE);
        std::fs::write(path, json!({"chosen": chosen}).to_string())?;
        for (name, text) in OWN {
            self.must("make a signature", Change::MakeSignature(name, text), end)?;
        }
        let now = self.signature_names(end)?;
        self.line(format!("  signatures now: {now:?}"))
    }

    fn choose_signature(&mut self, name: &str, end: Instant) -> Outcome<()> {
        self.line(format!("\nSignature for new messages: {name}"))?;
        self.must("choose it", Change::SelectedSignature(name), end)?;
        let now = self.chosen_signature(end)?;
        self.line(format!("  Mail says: {now}"))?;
        // Mail writes its own words with a capital letter.
        if now.eq_ignore_ascii_case(name) {
            Ok(())
        } else {
            failed(format!("Mail did not take the choice {name}"))
        }
    }

    fn plant_old_signature(&mut self, end: Instant) -> Outcome<()> {
        self.delete_signatures(OLD.0, end)?;
        self.must(
            "make an old temporary signature",
            Change::MakeSignature(OLD.0, OLD.1),
            end,
        )?;
        if self.signature_names(end)?.iter().any(|name| name == OLD.0) {
            Ok(())
        } else {
            failed("the old temporary signature is not in the list")
        }
    }

    /// Mail may have several with one name.
    fn delete_signatures(&mut self, name: &str, end: Instant) -> Outcome<()> {
        let names = self.signature_names(end)?;
        for _ in names.iter().filter(|other| *other == name) {
            self.act("delete a signature", Change::DeleteSignature(name), end)?;
        }
        Ok(())
    }

    fn put_signatures_back(&mut self, end: Instant) -> Outcome<()> {
        let path = private_folder()?.join(BEFORE);
        if !path.exists() {
            return Ok(());
        }
        let before = read_json(BEFORE)?;
        let Some(chosen) = before["chosen"].as_str() else {
            return failed("the remembered choice is not readable");
        };
        // Mail writes its own words with a capital letter and takes them without.
        let chosen = match chosen.to_ascii_lowercase() {
            word if [NONE, RANDOM, "sequentially"].contains(&word.as_str()) => word,
            _ => chosen.to_owned(),
        };
        self.line("\nPutting the signatures back")?;
        self.act("the choice", Change::SelectedSignature(&chosen), end)?;
        for (name, _) in OWN.iter().chain([&OLD]) {
            self.delete_signatures(name, end)?;
        }
        let (names, now) = (self.signature_names(end)?, self.chosen_signature(end)?);
        self.line(format!(
            "  signatures now: {names:?}; chosen for new messages: {now}"
        ))?;
        let left = OWN.iter().chain([&OLD]);
        let left = left.filter(|(name, _)| names.iter().any(|other| other == name));
        if left.count() > 0 || !now.eq_ignore_ascii_case(&chosen) {
            return failed("the signatures could NOT be put back");
        }
        Ok(std::fs::remove_file(path)?)
    }

    /// Mail's number for the mail that this case answers.
    fn mail_to_answer(&self, name: &str) -> Outcome<i32> {
        let case = read_json(&format!("answer-{name}.json"))?;
        let Some(wanted) = case["message_id"].as_str() else {
            return failed(format!("the case {name} names no mail"));
        };
        let count = self.inbox_count()?;
        let read = |field| self.get(Question::Inbox(Mails::Every, field));
        let ids = decode::mail_ids(&read(MailField::Id)?, count).map_err(Stop::Failed)?;
        let names = decode::texts(&read(MailField::MessageId)?, count).map_err(Stop::Failed)?;
        // Mail may leave out the angle brackets.
        let bare = |id: &str| id.trim_matches(['<', '>']).to_owned();
        let mut found = names.iter().zip(ids);
        found.find(|(id, _)| bare(id) == bare(wanted)).map_or_else(
            || failed("the mail to answer is not in the inbox"),
            |(_, id)| Ok(id),
        )
    }

    /// Make a message with the steps of the commands, but without any text, and
    /// send it. What it says then was added by Mail.
    fn plain_message(&mut self, name: &str, original: Option<i32>, end: Instant) -> Outcome<()> {
        self.line(format!("\nCase {name}, made without the commands"))?;
        let mut signature = Value::Null;
        let result = self.whole_plain_message(name, original, &mut signature, end);
        let why = match &result {
            Ok(()) => None,
            Err(Stop::Failed(why) | Stop::Refused(why) | Stop::UsedUp(why)) => Some(why.as_str()),
            Err(Stop::PermissionAsked) => Some("macOS asks for permission"),
        };
        let seen = json!({"signature": signature, "why": why});
        let path = private_folder()?.join(format!("seen-{name}.json"));
        std::fs::write(path, seen.to_string())?;
        result
    }

    fn whole_plain_message(
        &mut self,
        name: &str,
        original: Option<i32>,
        signature: &mut Value,
        end: Instant,
    ) -> Outcome<()> {
        let make = match original {
            Some(original) => Change::Reply {
                original,
                window: false,
            },
            None => Change::Make,
        };
        let id = self.new_message("make it", make, Duration::ZERO, end)?;
        let subject = subject(name);
        self.must("set the sender", Change::Sender(id, ADDRESS), end)?;
        if original.is_none() {
            self.must("set the subject", Change::Subject(id, &subject), end)?;
            self.must("add the recipient", Change::AddTo(id, RECIPIENT), end)?;
        }
        // Mail may add a signature only after its reply.
        sleep(Duration::from_secs(1));
        let named = self.known(Reading::Outgoing(id, OutgoingField::Signature), end);
        *signature = json!(named.as_ref().and_then(decode::text));
        self.line(format!("  the message names the signature {signature}"))?;
        let before = arrived()?;
        let issued = self.checked_send(&mut Outgoing::Id(id), end)?;
        if self.wait_for_arrival(before, issued, ARRIVAL, end)? {
            Ok(())
        } else {
            failed("nothing arrived")
        }
    }
}
