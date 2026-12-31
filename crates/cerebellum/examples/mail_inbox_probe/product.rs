//! Lets the code of `create_draft` and `send` make the message, with their
//! limits, their lock and their temporary signature. Only a test Mac runs it.
//! `mail_lab.py product-table` judges what arrives.

use std::time::{Duration, Instant};

use cerebellum::mail_desk::{temporary_signatures, CommandMessage, Email, SignatureNamed};

use crate::guard::{self, ADDRESS};
use crate::reply::{mails_in, private_folder, Outgoing};
use crate::run::{failed, Outcome, Probe, Stop};
use crate::text::{ARRIVAL, DRAFT};
use crate::text_cases::{subject, RECIPIENT};

/// The most time one case gets.
const CASE: Duration = Duration::from_secs(120);

impl Probe {
    pub fn measure_limit(&mut self, full: bool) -> Outcome<()> {
        use cerebellum_macos::apple_mail::EventWindow;

        guard::surroundings(&self.facts(Instant::now() + CASE)).map_err(Stop::Refused)?;
        let process = self.process.never_asking();
        let smtp_before = mails_in("sent")?;
        for _ in 0..64 {
            let made = cerebellum::mail_desk::made_by_programs(&process)
                .map_err(|_| Stop::Failed("could not count the messages made in Mail".into()))?;
            if made.messages >= 48 || made.used_up {
                self.check_limited_commands()?;
                if !full || made.used_up {
                    if smtp_before != mails_in("sent")? {
                        return failed("sending was not expected");
                    }
                    return self.line(format!(
                        "limit: made={} used_up={}",
                        made.messages, made.used_up
                    ));
                }
            }
            let limit = Duration::from_secs(2);
            let mut time = EventWindow::new(Instant::now() + limit, limit);
            let _ = process.make(&mut time);
        }
        failed("the Mail limit was not reached")
    }

    fn check_limited_commands(&self) -> Outcome<()> {
        for send in [false, true] {
            let email = Email {
                from: ADDRESS,
                to: &[RECIPIENT.into()],
                subject: "desk limit",
                body: "Synthetic test message.",
                send,
            };
            let mut message = CommandMessage::new(&email).map_err(Stop::Failed)?;
            if message.build().is_ok()
                || message.refusal().is_none()
                || !message.events().is_empty()
            {
                return failed("a limited command did not refuse before asking Mail");
            }
        }
        Ok(())
    }

    /// Everything the commands do before they send or save. The message is also
    /// returned after a failure, because Mail has it then.
    pub fn command_message(
        &mut self,
        subject: &str,
        text: &str,
        send: bool,
    ) -> (Option<Outgoing>, Outcome<()>) {
        let email = Email {
            from: ADDRESS,
            to: &[RECIPIENT.to_owned()],
            subject,
            body: text,
            send,
        };
        let mut message = match CommandMessage::new(&email) {
            Ok(message) => message,
            Err(why) => return (None, failed(why)),
        };
        let ready = message.build().and_then(|()| message.complete());
        let told = self.tell_events(&mut message);
        let result = told.and_then(|()| match ready {
            Ok(()) => Ok(()),
            Err(why) => failed(format!("the command would refuse: {why}")),
        });
        let message = message.id().map(|id| Outgoing::Product {
            id,
            message: Box::new(message),
        });
        (message, result)
    }

    pub fn tell_events(&mut self, message: &mut CommandMessage) -> Outcome<()> {
        message
            .events()
            .iter()
            .try_for_each(|event| self.line(format!("  command, {event}")))
    }

    pub fn save_as_the_command(&mut self, message: &mut CommandMessage) -> Outcome<()> {
        let saved = message.save();
        self.tell_events(message)?;
        saved.or_else(|why| failed(format!("save: {why}")))
    }

    /// One text of `mail_lab.py product-texts`, sent, or saved when the name
    /// ends in `-draft`.
    pub fn product_case(&mut self, name: &str) -> Outcome<()> {
        let (mut named, mut copy) = (SignatureNamed::NotRead, false);
        let result = self.whole_product_case(name, &mut named, &mut copy);
        let signature = match named {
            SignatureNamed::NotRead => "not read".to_owned(),
            SignatureNamed::None => "none".to_owned(),
            SignatureNamed::Temporary => "temporary".to_owned(),
            SignatureNamed::Other(name) => format!("OTHER: {name}"),
        };
        let left = temporary_signatures();
        self.line(format!(
            "  the message's signature after the deletion: {signature}; temporary ones left: {left:?}"
        ))?;
        let why = match &result {
            Ok(()) => "",
            Err(Stop::Failed(why) | Stop::Refused(why) | Stop::UsedUp(why)) => why,
            Err(Stop::PermissionAsked) => "macOS asks for permission",
        };
        let path = private_folder()?.join(format!("seen-{name}.json"));
        let seen = serde_json::json!({
            "why": why,
            "signature": signature,
            "copy_to_sender": copy,
            "left": left.ok(),
        });
        std::fs::write(path, seen.to_string())?;
        result
    }

    fn whole_product_case(
        &mut self,
        name: &str,
        named: &mut SignatureNamed,
        copy: &mut bool,
    ) -> Outcome<()> {
        self.line(format!("\nCase {name}"))?;
        let text = std::fs::read_to_string(private_folder()?.join(format!("text-{name}.txt")))?;
        let end = Instant::now() + CASE;
        let send = !name.ends_with("-draft");
        // The mails of the earlier cases stay there until all are judged.
        let before = mails_in(if send { "sent" } else { "drafts" })?;
        let (message, ready) = self.command_message(&subject(name), &text, send);
        if let Some(Outgoing::Product { message, .. }) = &message {
            *named = message.signature_after_deletion();
            *copy = message.copy_to_sender();
        }
        ready?;
        let Some(mut message) = message else {
            return failed("the command has no message");
        };
        let came = if send {
            let issued = self.checked_send(&mut message, end)?;
            self.wait_for_arrival(before, issued, ARRIVAL, end)?
        } else {
            guard::surroundings(&self.facts(end)).map_err(Stop::Refused)?;
            let issued = Instant::now();
            if let Outgoing::Product { message, .. } = &mut message {
                self.save_as_the_command(message)?;
            }
            self.wait_for_draft(before, issued, end.min(issued + DRAFT))?
        };
        if came {
            Ok(())
        } else {
            failed("nothing arrived")
        }
    }
}
