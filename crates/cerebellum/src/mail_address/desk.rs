//! Lets an attended program on a test Mac ask the real Mail with the code, the
//! limits and the time of a call, and get the JSON that the call would return.
//!
//! What a call does around the reading is left out: there is no saved permission,
//! no journal and no daemon. So only a program that has made sure that all mail
//! on the computer is made up may use this.

pub mod assigned;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use cerebellum_ability::package::{parse_builtin, Package, HOST_BUILTINS, MAIL_ADDRESS};
use serde_json::{json, Value};

use super::{
    cursor::GrantDigest,
    id::MailId,
    notice,
    reads::{Limits, Reader, Request},
    Lookup, MailWorker,
};
use crate::budgets::{BROWSER_ENVELOPE_MS, MAIL_ADDRESS_NEW_ENVELOPE_MS};

pub struct Answer {
    /// What the caller of the operation would get.
    pub reply: Value,
    #[cfg_attr(
        test,
        allow(dead_code, reason = "only the check with the real Mail shows it")
    )]
    pub took: Duration,
    /// How often Mail was left alone since the start because it didn't answer.
    pub pauses: u64,
}

/// How the calls since the last time found out about Mail: whether macOS told the
/// permission, which events got no answer, and each reading of Mail's worker
/// threads.
#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub fn notes() -> Vec<String> {
    crate::mail_threads::take_notes()
}

/// The number that Mail had for a mail when the reader made this id for it.
pub fn number(id: &str) -> Option<u64> {
    match MailId::parse(id)?.by_number() {
        Lookup::Number { number, .. } => Some(number),
        Lookup::MessageId { .. } => None,
    }
}

/// The mail for one address.
pub struct MailOfAddress {
    worker: Arc<MailWorker>,
    runtime: tokio::runtime::Runtime,
    package: Package,
    address: String,
    grant: GrantDigest,
}

impl MailOfAddress {
    #[cfg(all(feature = "desk-probe", target_os = "macos"))]
    pub fn in_apple_mail(address: &str) -> Result<Self, String> {
        let worker = MailWorker::for_apple_mail()
            .map_err(|error| format!("the thread for Mail didn't start: {error:?}"))?;
        Self::new(worker, address)
    }

    pub(crate) fn new(worker: MailWorker, address: &str) -> Result<Self, String> {
        let builtin = HOST_BUILTINS
            .iter()
            .find(|builtin| builtin.name == MAIL_ADDRESS)
            .ok_or("this build has no such ability")?;
        Ok(Self {
            worker: Arc::new(worker),
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .map_err(|error| error.to_string())?,
            package: parse_builtin(builtin.manifest).map_err(|error| format!("{error:?}"))?,
            address: address.to_owned(),
            // Always the same, so that a later run of the program can go on with
            // the cursor of an earlier one.
            grant: GrantDigest::new("desk-probe", address, 1),
        })
    }

    /// A module has only one worker for Mail, which reads and replies share.
    #[cfg(mail_address_reviewed)]
    pub(crate) fn worker(&self) -> Arc<MailWorker> {
        Arc::clone(&self.worker)
    }

    #[cfg(mail_address_reviewed)]
    pub(crate) fn address(&self) -> &str {
        &self.address
    }

    fn reader(&self, envelope_ms: u64, limits: Limits) -> Reader<'_> {
        Reader {
            worker: &self.worker,
            guard: None,
            address: &self.address,
            grant: self.grant.clone(),
            call_end: Some(Instant::now() + Duration::from_millis(envelope_ms)),
            limits,
        }
    }

    fn timed(&self, ask: impl std::future::Future<Output = Value>) -> Answer {
        let started = Instant::now();
        let reply = self.runtime.block_on(ask);
        Answer {
            reply,
            took: started.elapsed(),
            pauses: self.worker.pauses(),
        }
    }

    /// `messages.list` or `messages.get`. An error means that `input` isn't what
    /// the operation takes, with every member given.
    pub fn read(&self, operation: &str, input: &Value) -> Result<Answer, String> {
        let schemas = self
            .package
            .operation_schemas(operation)
            .ok_or("there is no such operation")?;
        schemas
            .input()
            .validate(input, None)
            .map_err(|error| format!("{error:?}"))?;
        let request = Request::from_checked(operation, input).ok_or("the input is incomplete")?;
        let reader = self.reader(BROWSER_ENVELOPE_MS, Limits::default());
        Ok(self.timed(async {
            match request.run(&reader).await {
                Err(error) => error.reply(),
                Ok(reply) => match schemas.output().validate(&reply, None) {
                    Ok(()) => reply,
                    // A call never lets such a result out either.
                    Err(_) => json!({"outcome": "ability_output_invalid"}),
                },
            }
        }))
    }

    /// The check for new mail that automations make.
    pub fn check(&self, cursor: Option<&str>) -> Answer {
        let second = (crate::wall_clock_ms() / 1_000)
            .try_into()
            .unwrap_or(i64::MAX);
        let reader = self.reader(MAIL_ADDRESS_NEW_ENVELOPE_MS, Limits::of_a_check());
        self.timed(async {
            match notice::check(&reader, cursor, second).await {
                Ok(new) => json!(new),
                Err(error) => error.reply(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            fake::{FakeMail, Message},
            State,
        },
        *,
    };

    const ADDRESS: &str = "billing@example.com";

    fn mail_of(fake: &FakeMail) -> MailOfAddress {
        MailOfAddress::new(MailWorker::start(fake.clone()).unwrap(), ADDRESS).unwrap()
    }

    #[test]
    fn it_answers_with_the_json_of_a_call_and_goes_on_with_an_earlier_cursor() {
        let now = i64::try_from(crate::wall_clock_ms() / 1_000).unwrap();
        let mail = |number, second| Message::new("account-a", number, second, ADDRESS);
        let mut messages = vec![mail(1, now - 60), mail(2, now - 30)];
        let fake = FakeMail::new(messages.clone());
        let first = mail_of(&fake);

        let page = first.read("messages.list", &json!({"limit": 1})).unwrap();
        assert_eq!(page.pauses, 0);
        assert_eq!(page.reply["items"][0]["subject"], "Fictional subject 2");
        let next = json!({"limit": 1, "cursor": page.reply["next_cursor"]});
        let page = first.read("messages.list", &next).unwrap().reply;
        assert_eq!(page["items"][0]["subject"], "Fictional subject 1");
        let id = &page["items"][0]["id"];
        assert_eq!(number(id.as_str().unwrap()), Some(1));
        assert_eq!(number("made-up"), None);
        let one = first.read("messages.get", &json!({"id": id})).unwrap();
        assert_eq!(one.reply["item"]["body"], "Fictional text.");
        let cursor = first.check(None).reply;
        assert_eq!(cursor["count"], 0);

        messages.push(mail(3, now - 10));
        fake.replace(messages);
        // The probe is started again for each step.
        let second = mail_of(&fake);
        let new = second.check(cursor["cursor"].as_str()).reply;
        assert_eq!(new["count"], 1);
        assert!(new.get("reset").is_none(), "{new}");
    }

    #[test]
    fn it_answers_as_a_call_when_there_is_nothing_to_read() {
        let fake = FakeMail::new(vec![]);
        let mail = mail_of(&fake);
        let made_up = json!({"id": "made-up"});
        let reply = mail.read("messages.get", &made_up).unwrap().reply;
        assert_eq!(reply, json!({"outcome": "mail_not_found"}));

        fake.set_state(State::NotRunning);
        let list = json!({"limit": 50});
        for reply in [
            mail.read("messages.list", &list).unwrap().reply,
            mail.read("messages.get", &made_up).unwrap().reply,
            mail.check(None).reply,
        ] {
            assert_eq!(reply["outcome"], "mail_unavailable");
            assert_eq!(reply["reason"], "not_running");
        }
    }

    #[test]
    fn it_refuses_an_input_that_a_call_could_not_have() {
        let mail = mail_of(&FakeMail::new(vec![]));
        for (operation, input) in [
            ("messages.delete", json!({})),
            ("messages.list", json!({})),
            ("messages.list", json!({"limit": 51})),
            ("messages.get", json!({})),
        ] {
            assert!(mail.read(operation, &input).is_err(), "{operation} {input}");
        }
    }
}
