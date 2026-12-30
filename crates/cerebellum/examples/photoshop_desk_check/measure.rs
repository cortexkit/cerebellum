//! What a later command that runs an Action could rely on: how Actions are
//! listed, and what Photoshop answers when it is told to run one. The check runs
//! only Actions that it has loaded itself, and only in a test document.

use std::{
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};

use cerebellum_macos::{
    frontmost_process_id,
    photoshop::{DeskAction, RecordedEnd, RequestTime},
};
use serde_json::json;

use crate::{
    actions::{actions_file, own_actions, Counted, ACTIONS_FILE},
    documents::{Shown, UNSAVED},
    own::Script,
    report::{describe_end, number},
    run::{end_run, stop, Check, Outcome, READ_TIME},
};

/// Reading every step of a few hundred Actions may take a while.
const LIST_TIME: Duration = Duration::from_secs(120);
const REFUSAL_TIME: Duration = Duration::from_secs(10);
const RUN_TIME: Duration = Duration::from_secs(60);
/// Photoshop's number for a set or an Action that isn't there.
const NOT_AVAILABLE: i32 = 8800;

/// How a run of an Action ended.
struct Ran {
    end: RecordedEnd,
    took: Duration,
}

impl Ran {
    fn answered(&self) -> bool {
        matches!(self.end, RecordedEnd::Result(_))
    }

    fn seen(&self) -> String {
        let took = self.took.as_millis();
        format!("{} after {took} ms", describe_end(&self.end))
    }
}

impl Check {
    pub fn actions(&mut self) -> Outcome {
        let document = self.id_of(UNSAVED)?;
        let before = self.open_and_front()?;
        self.count_actions()?;
        self.load_actions()?;
        let after = self.open_and_front()?;
        self.report.row(
            before == after && before.0.is_some(),
            "loading and listing open no document and leave the same one in front",
            if before == after {
                "all the same"
            } else {
                "not the same"
            },
        )?;

        let made = self.colour(document)?;
        for (action, expected) in [
            (DeskAction::MissingSet, "a set that doesn't exist"),
            (DeskAction::MissingAction, "an Action that doesn't exist"),
            (DeskAction::WrongCase, "a name in the wrong case"),
        ] {
            let ran = self.act(document, action, REFUSAL_TIME)?;
            self.report.row(
                number(&ran.end) == Some(NOT_AVAILABLE),
                &format!("{expected} is error 8800 without a window"),
                &ran.seen(),
            )?;
        }
        let refused = self.colour(document)?;
        self.report.row(
            refused == made,
            "none of these three requests ran an Action",
            &format!("the strongest colour was {made:?} and is {refused:?}"),
        )?;

        let short = self.act(document, DeskAction::OneStep, RUN_TIME)?;
        let inverted = self.colour(document)?;
        self.report.row(
            short.answered() && inverted.is_some() && inverted != made,
            "an Action runs in the document in front and answers",
            &format!("{}; the strongest colour is {inverted:?}", short.seen()),
        )?;
        let RecordedEnd::Result(shape) = &short.end else {
            return Ok(());
        };
        self.report.row(
            shape == "null" || shape.starts_with("no result"),
            "an Action that ran has no result",
            &describe_end(&short.end),
        )?;

        let long = self.act(document, DeskAction::ManySteps, RUN_TIME)?;
        let same = self.colour(document)?;
        self.report.row(
            // An even number of inversions changes nothing.
            long.answered() && long.took > short.took && same == inverted,
            "an Action with 400 steps answers only after its last step",
            &format!("{}; the strongest colour is {same:?}", long.seen()),
        )?;
        Ok(())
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
        self.go_on()?;
        let began = Instant::now();
        let (own, mut sender) = self.own();
        let answer = own.run(&mut sender, Script::CountActions, "", LIST_TIME);
        let took = began.elapsed().as_secs_f32();
        let read = "one script reads all sets, Actions and steps in the background";
        let counted = answer.and_then(|answer| {
            Counted::read(&answer).ok_or_else(|| "an unreadable answer".to_owned())
        });
        let counted = match counted {
            Ok(counted) => counted,
            Err(why) => return Ok(self.report.row(false, read, &why)?),
        };
        Ok(self.report.row(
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
        )?)
    }

    /// Bring along the Actions that the check runs, and list them.
    fn load_actions(&mut self) -> Outcome {
        self.go_on()?;
        let file = self.scratch.join("documents").join(ACTIONS_FILE);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(file)?
            .write_all(&actions_file())?;
        let (own, mut sender) = self.own();
        let loaded = own.load_actions(&mut sender);
        self.report.row(
            loaded == Ok(1),
            "the check's own Actions are loaded without a window",
            &match &loaded {
                Ok(sets) => format!("{sets} set"),
                Err(why) => why.clone(),
            },
        )?;
        if loaded != Ok(1) {
            return stop("without its own Actions the check runs none");
        }
        let (own, mut sender) = self.own();
        let listed = own.run(&mut sender, Script::OwnActions, "", LIST_TIME);
        // Only the check's own names are in it, so they can be in the log.
        let seen = match &listed {
            Ok(listed) => listed.replace('\n', "; ").replace('\t', ", "),
            Err(why) => why.clone(),
        };
        Ok(self.report.row(
            listed == Ok(own_actions()),
            "Actions and the names of their steps are listed in their order",
            &seen,
        )?)
    }

    /// The strongest colour in the upper left of the document, from a picture of
    /// it. Photoshop doesn't tell whether an Action has run.
    fn colour(&mut self, document: i32) -> Outcome<Option<usize>> {
        let input = json!({"document": document, "format": "png", "name": "desk-action"});
        let called = self.call("a picture for the Actions", "export", input)?;
        let Some(file) = called.answer["result"]["file"].as_str() else {
            return stop(format!("there is no picture to look at: {}", called.seen()));
        };
        Shown::read(Path::new(file))
            .map(|shown| shown.first_colour())
            .or_else(stop)
    }

    /// Run an Action in the test document, which it can change as it likes.
    fn act(&mut self, document: i32, action: DeskAction, time: Duration) -> Outcome<Ran> {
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
        let ran = Ran { end, took };
        self.report.note(&format!("{action:?}: {}", ran.seen()))?;
        if ran.end == RecordedEnd::TimedOut {
            return end_run(format!("Photoshop doesn't answer after {action:?}"));
        }
        Ok(ran)
    }
}
