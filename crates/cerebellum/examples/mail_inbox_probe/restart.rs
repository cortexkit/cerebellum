//! Fills Mail up to the number of messages at which the commands stop, lets
//! `messages.reply` answer a made-up mail with a yes on its card, and looks
//! whether the module restarted Mail for it. Only a test Mac runs it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cerebellum::mail_address_desk::MailOfAddress;
use cerebellum::mail_desk::Replies;
use cerebellum_macos::apple_mail::reply_probe::Change;
use cerebellum_macos::apple_mail::{
    EventWindow, MailContents, MailError, MailProcess, CONTENTS_TIMEOUT,
};
use serde_json::json;

use crate::answers::{not_listed, Case as Mail, THROWN_AWAY};
use crate::guard::{self, ADDRESS};
use crate::limit_case::NEARLY;
use crate::reply::{arrived, Outgoing};
use crate::restart_case::{Case, Contents, Seen};
use crate::run::{failed, Outcome, Probe, Stop};
use crate::text::ARRIVAL;
use crate::text_cases::RECIPIENT;

/// The most time one case gets.
const CASE: Duration = Duration::from_secs(12 * 60);
const EVENT: Duration = Duration::from_secs(30);
/// The time since a person's last input can't be made up. So the module counts
/// less of it here than its five minutes.
const NOBODY_THERE: Duration = Duration::from_secs(5);
/// A second copy of the email would have come by then.
const ONLY_ONE: Duration = Duration::from_secs(20);
/// How long an email that can't leave gets to show in the outbox.
const IN_OUTBOX: Duration = Duration::from_secs(60);

impl Probe {
    /// `name` is a case of `mail_answers.py`, whose mail is answered.
    pub fn restart_case(&mut self, name: &str, case: Case) -> Outcome<()> {
        self.line(format!(
            "\nMail at its limit and an allowed email: {case:?}"
        ))?;
        let mut seen = Seen::default();
        let result = self.whole_restart_case(name, case, &mut seen);
        let problems = seen.problems(case);
        self.line("  What has to be true and is not:")?;
        for problem in &problems {
            self.line(format!("    {problem}"))?;
        }
        if problems.is_empty() {
            self.line("    nothing")?;
        }
        result?;
        if problems.is_empty() {
            Ok(())
        } else {
            failed("the restart of Mail is not as it has to be")
        }
    }

    fn whole_restart_case(&mut self, name: &str, case: Case, seen: &mut Seen) -> Outcome<()> {
        let end = Instant::now() + CASE;
        guard::surroundings(&self.facts(end)).map_err(Stop::Refused)?;
        let mail = MailOfAddress::in_apple_mail(ADDRESS).map_err(Stop::Failed)?;
        let replies = Replies::in_apple_mail(&mail).map_err(Stop::Failed)?;
        replies.may_restart_mail(NOBODY_THERE);
        let listed = mail.read("messages.list", &json!({"limit": 50}));
        let listed = listed.map_err(Stop::Failed)?.reply;
        let answered = Mail::read(name)?;
        let Some((id, _)) = answered.find(&listed) else {
            return Err(not_listed(name, &listed));
        };

        self.make_until(end, |made| made.messages >= NEARLY)?;
        match case {
            Case::Window => self.open_unsaved_message(end)?,
            Case::Outbox => self.fill_outbox(end)?,
            Case::Works | Case::Front => {}
        }
        let before = (self.process, self.contents(), arrived()?);
        let in_front = cerebellum_macos::frontmost_process_id();
        self.line(format!(
            "  windows, main windows, outbox: {:?}; Mail is in front: {}",
            before.1,
            in_front == i32::try_from(self.process.pid()).ok()
        ))?;
        // Shows whether the ids of the windows can be compared at all.
        self.line(format!("  the module reads: {:?}", self.readings()))?;
        seen.unmet = replies.why_no_restart();
        self.line(format!("  why no restart: {:?}", seen.unmet))?;

        let shown = Arc::new(AtomicBool::new(false));
        let at_card = Arc::clone(&shown);
        let report = self.report.try_clone()?;
        let check = Box::new(move |message| {
            // The reply is made in the new Mail, so that one is asked.
            let end = Instant::now() + EVENT;
            let process = running(end).map_err(|_| "Mail is not running".to_owned())?;
            let report = report.try_clone().map_err(|error| error.to_string())?;
            let now = Self { process, report };
            now.permit(message, end).map(drop)
        });
        let yes = Box::new(move |_: &serde_json::Value| {
            at_card.store(true, Ordering::Release);
            true
        });
        let issued = Instant::now();
        let answer = replies.answer(&id, &answered.text, yes, check);
        let (answer, in_mail) = answer.map_err(Stop::Failed)?;
        for event in &in_mail.events {
            self.line(format!("  command, {event}"))?;
        }
        self.line(format!(
            "  messages.reply after {:.1} s: {}",
            answer.took.as_secs_f64(),
            answer.reply
        ))?;
        seen.reply = answer.reply;
        seen.card = answer.card.is_some() && shown.load(Ordering::Acquire);
        self.process = running(end)?;
        seen.same_mail = Some(self.process == before.0);
        if case == Case::Works {
            self.wait_for_arrival(before.2, issued, ARRIVAL + CASE, Instant::now() + ARRIVAL)?;
            sleep(ONLY_ONE);
        }
        // The row is written after the call has its answer.
        seen.rows = replies.restarts().map_err(Stop::Failed)?;
        if self.process != before.0 {
            seen.away_ms = replies
                .away_ms(self.process.started())
                .map_err(Stop::Failed)?;
        }
        self.line(format!("  restart time in ms: {:?}", seen.away_ms))?;
        self.line(format!("  rows in the activity log: {:?}", seen.rows))?;
        seen.sent = Some((before.2, arrived()?));
        seen.contents = before.1.zip(self.contents());
        seen.in_front = in_front.zip(cerebellum_macos::frontmost_process_id());
        seen.made = Some(self.made()?.messages);
        Ok(())
    }

    fn readings(&self) -> Result<MailContents, MailError> {
        let end = Instant::now() + CONTENTS_TIMEOUT;
        let mut window = EventWindow::new(end, CONTENTS_TIMEOUT);
        self.process.contents(&mut window)
    }

    fn contents(&self) -> Option<Contents> {
        let contents = self.readings().ok()?;
        let main = contents.viewer_windows.unwrap_or_default().len();
        Some([contents.window_count, main, contents.outbox])
    }

    /// As when a person began to write.
    fn open_unsaved_message(&mut self, end: Instant) -> Outcome<()> {
        let message = Change::MakeWith {
            subject: THROWN_AWAY,
            content: "Nobody saved this text.",
            visible: true,
        };
        self.new_message("make a visible message", message, EVENT, end)
            .map(drop)
    }

    /// The script has switched the made-up server off, so the email stays here.
    fn fill_outbox(&mut self, end: Instant) -> Outcome<()> {
        let id = self.new_message("make a message", Change::Make, EVENT, end)?;
        for (what, change) in [
            ("its sender", Change::Sender(id, ADDRESS)),
            ("its subject", Change::Subject(id, THROWN_AWAY)),
            ("its recipient", Change::AddTo(id, RECIPIENT)),
        ] {
            self.act(what, change, end)?;
        }
        self.checked_send(&mut Outgoing::Id(id), end)?;
        let waits = Instant::now() + IN_OUTBOX;
        while self.contents().is_none_or(|[.., outbox]| outbox == 0) {
            if Instant::now() >= waits {
                return failed("the email is not in the outbox");
            }
            sleep(Duration::from_millis(500));
        }
        Ok(())
    }
}

fn running(end: Instant) -> Outcome<MailProcess> {
    MailProcess::running(end)
        .map_err(|error| Stop::Failed(format!("Mail could not be identified: {error:?}")))
}
