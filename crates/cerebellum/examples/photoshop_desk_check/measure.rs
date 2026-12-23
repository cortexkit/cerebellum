//! What a later command that runs an Action could rely on: how the person's
//! Actions are listed, and what Photoshop answers when it is told to run one.
//! Actions run only in a test document, and only Adobe's own ones do.

use std::time::{Duration, Instant};

use cerebellum_macos::{
    frontmost_process_id,
    photoshop::{DeskAction, RecordedEnd, RequestTime},
};

use crate::{
    actions::{read_found, Counted, Found},
    documents::UNSAVED,
    own::Script,
    report::describe_end,
    run::{stop, Check, Outcome, READ_TIME},
};

/// Reading every step of a few hundred Actions may take a while.
const LIST_TIME: Duration = Duration::from_secs(120);
const REFUSAL_TIME: Duration = Duration::from_secs(10);
const RUN_TIME: Duration = Duration::from_secs(60);
/// Photoshop would wait for the person for ever.
const DIALOG_TIME: Duration = Duration::from_secs(15);

const RUNS: &str = "an Action's event ends only when the Action has ended";
const RETURNS: &str = "an Action that ran has no result";
const MISSING_SET: &str = "a set that doesn't exist is an error, and nothing runs";
const MISSING_ACTION: &str = "an Action that doesn't exist is an error, and nothing runs";
const WRONG_CASE: &str = "the right name in the wrong case is an error, and nothing runs";
const DIALOG: &str = "a step that wants a dialog is an error instead of a wait";

/// How a run of an Action ended.
struct Ran {
    end: RecordedEnd,
    took: Duration,
    /// The entries of the test document's history before and after.
    history: [i64; 2],
}

impl Ran {
    fn seen(&self) -> String {
        format!(
            "{} after {:.1} s; history {} to {}",
            describe_end(&self.end),
            self.took.as_secs_f32(),
            self.history[0],
            self.history[1]
        )
    }
}

impl Check {
    pub fn actions(&mut self) -> Outcome {
        let document = self.id_of(UNSAVED)?;
        self.count_actions()?;

        self.refused_action(document, DeskAction::MissingSet, MISSING_SET)?;
        let (sets, found) = match self.find_actions()? {
            Ok(found) => found,
            Err(why) => {
                for expected in [MISSING_ACTION, WRONG_CASE, RUNS, RETURNS, DIALOG] {
                    self.report.not_measured(expected, &why)?;
                }
                return Ok(());
            }
        };
        let [without_input, with_dialog] = found;
        if sets == 1 {
            self.refused_action(document, DeskAction::MissingAction, MISSING_ACTION)?;
        } else {
            let why = "there isn't one set called Default Actions";
            self.report.not_measured(MISSING_ACTION, why)?;
        }
        if let Some(why) = without_input.against_running(sets) {
            for expected in [WRONG_CASE, RUNS, RETURNS] {
                self.report.not_measured(expected, why)?;
            }
        } else {
            // If Photoshop ran it in spite of its name, it would be an Action
            // that may run.
            self.refused_action(document, DeskAction::WrongCase, WRONG_CASE)?;
            self.run_action(document)?;
        }
        match with_dialog.against_dialog(sets) {
            Some(why) => Ok(self.report.not_measured(DIALOG, why)?),
            None => self.action_with_dialog(document),
        }
    }

    fn open_and_front(&mut self) -> Outcome<(Option<Vec<i32>>, Option<i32>)> {
        let time = || RequestTime::until(Instant::now() + 2 * READ_TIME);
        let (numbers, _) = self.ask("the open documents", |app| {
            app.document_numbers(time(), || true)
        })?;
        let (front, _) = self.ask("the front document", |app| {
            app.current_document(time(), || true)
        })?;
        Ok((numbers.ok(), front.ok().flatten()))
    }

    fn count_actions(&mut self) -> Outcome {
        let before = self.open_and_front()?;
        let began = Instant::now();
        let (own, mut sender) = self.own();
        let answer = own.run(&mut sender, Script::CountActions, "", LIST_TIME);
        let took = began.elapsed().as_secs_f32();
        let after = self.open_and_front()?;

        let read = "one script reads all sets, Actions and steps in the background";
        let counted = answer.and_then(|answer| {
            Counted::read(&answer).ok_or_else(|| "an unreadable answer".to_owned())
        });
        let counted = match counted {
            Ok(counted) => counted,
            Err(why) => return Ok(self.report.row(false, read, &why)?),
        };
        self.report.row(
            counted.unread == 0,
            read,
            &format!(
                "{} sets, {} Actions, {} steps in {took:.1} s, {} ms of it in the script; {} \
                 unreadable; the longest name has {} characters; two Actions with the same set \
                 and name: {}",
                counted.sets,
                counted.actions,
                counted.steps,
                counted.milliseconds,
                counted.unread,
                counted.longest_name,
                if counted.same_name_twice { "yes" } else { "no" },
            ),
        )?;
        let flags = "each step says whether it is on and stops for a dialog";
        if counted.steps == 0 {
            self.report.not_measured(flags, "there is no step")?;
        } else {
            self.report.row(
                counted.on_unread == 0 && counted.dialog_unread == 0,
                flags,
                &format!(
                    "{} off, {} don't say it; {} stop for a dialog, {} don't say it. A step has: {}",
                    counted.steps_off,
                    counted.on_unread,
                    counted.steps_with_dialog,
                    counted.dialog_unread,
                    counted.properties.join(" "),
                ),
            )?;
        }
        Ok(self.report.row(
            before == after && before.0.is_some(),
            "listing opens nothing and leaves the same document in front",
            if before == after {
                "all the same"
            } else {
                "not the same"
            },
        )?)
    }

    /// Look for the two Actions of Adobe's that the check may run.
    fn find_actions(&mut self) -> Outcome<Result<(i64, [Found; 2]), String>> {
        self.go_on()?;
        let (set, without_input) = DeskAction::WithoutInput.names();
        let (_, with_dialog) = DeskAction::WithDialog.names();
        let about = [set, without_input, with_dialog].join("\n");
        let (own, mut sender) = self.own();
        let answer = own.run(&mut sender, Script::FindActions, &about, LIST_TIME);
        Ok(answer.and_then(|answer| {
            let found = read_found(&answer);
            found
                .and_then(|(sets, found)| Some((sets, found.try_into().ok()?)))
                .ok_or_else(|| "an unreadable answer".to_owned())
        }))
    }

    /// Run an Action in the test document, which it can change as it likes.
    fn act(&mut self, document: i32, action: DeskAction, time: Duration) -> Outcome<Ran> {
        let before = self.history(document)?;
        self.go_on()?;
        // An Action works on the document in front. If the person is just using
        // Photoshop, that can change at any moment.
        if frontmost_process_id() == Some(self.app.pid()) {
            return stop("Photoshop came to the front, so a person may be using it");
        }
        let (own, mut sender) = self.own();
        own.to_front(&mut sender, document).or_else(stop)?;
        let began = Instant::now();
        let answer = self.app.run_desk_action(action, time);
        let took = began.elapsed();
        let end = match answer {
            Ok(answer) => answer.end,
            Err(reason) => return stop(format!("the Action wasn't sent: {reason:?}")),
        };
        self.report.note(&format!(
            "{action:?}: {} after {:.1} s",
            describe_end(&end),
            took.as_secs_f32()
        ))?;
        // During a dialog there is no use in asking anything.
        let after = if end == RecordedEnd::TimedOut {
            -1
        } else {
            self.history(document)?
        };
        Ok(Ran {
            end,
            took,
            history: [before, after],
        })
    }

    /// How many entries the document's history has, or -1.
    fn history(&mut self, document: i32) -> Outcome<i64> {
        let state = self.state()?;
        let own = state.own.iter().find(|own| own.id == document);
        Ok(own.map_or(-1, |own| own.history))
    }

    fn refused_action(&mut self, document: i32, action: DeskAction, expected: &str) -> Outcome {
        let ran = self.act(document, action, REFUSAL_TIME)?;
        let [before, after] = ran.history;
        let refused = matches!(ran.end, RecordedEnd::ReplyError(_));
        Ok(self
            .report
            .row(refused && before == after, expected, &ran.seen())?)
    }

    fn run_action(&mut self, document: i32) -> Outcome {
        let ran = self.act(document, DeskAction::WithoutInput, RUN_TIME)?;
        std::thread::sleep(Duration::from_secs(1));
        let later = self.history(document)?;
        let [before, after] = ran.history;
        let answered = matches!(ran.end, RecordedEnd::Result(_));
        self.report.row(
            answered && before >= 0 && after > before && later == after,
            RUNS,
            &format!("{}, and {later} a second later", ran.seen()),
        )?;
        let no_result =
            matches!(&ran.end, RecordedEnd::Result(shape) if shape.starts_with("no result"));
        Ok(self
            .report
            .row(no_result, RETURNS, &describe_end(&ran.end))?)
    }

    fn action_with_dialog(&mut self, document: i32) -> Outcome {
        let ran = self.act(document, DeskAction::WithDialog, DIALOG_TIME)?;
        let seen = match &ran.end {
            RecordedEnd::TimedOut => format!(
                "no reply within {} s, so Photoshop waits. A dialog may be left open: cancel it",
                DIALOG_TIME.as_secs()
            ),
            RecordedEnd::Result(_) => format!("it ran without a dialog: {}", ran.seen()),
            _ => ran.seen(),
        };
        let refused = matches!(ran.end, RecordedEnd::ReplyError(_));
        Ok(self.report.row(refused, DIALOG, &seen)?)
    }
}
