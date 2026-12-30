//! The steps, and what every step needs: the approval, the running Photoshop, a
//! host that calls the two commands, and the log.

use std::{
    env, fs, io,
    os::unix::fs::DirBuilderExt,
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};

use cerebellum::{desk_probe::photoshop_desk, mail_desk};
use cerebellum_macos::{
    apple_mail::open_events_for_attended_check,
    frontmost_process_id,
    photoshop::{
        send_without_question_for_attended_check, take_recorded_ends, AutomationState, DeskInput,
        DeskScript, Dialogs, PhotoshopError, PhotoshopProcess, Reason, RecordedEnd, RequestTime,
    },
};
use serde_json::{json, Value};

use crate::{
    documents::Written,
    order::{whole_run, Part, Run, Stop},
    own::{Input, OwnDocuments, Photoshop, Script},
    report::{describe, describe_end, has_number, Ends, Report},
    watch::FrontWatch,
};

const NOT_PERMITTED: i32 = -1743;
const WOULD_REQUIRE_CONSENT: i32 = -1744;

pub const READ_TIME: Duration = Duration::from_secs(5);
/// How long the person has to answer macOS.
const PERSON_TIME: Duration = Duration::from_secs(120);

const NOT_ALLOWED: &str = "automation_permission_required";

#[derive(Clone, Copy)]
enum Step {
    /// Everything that needs no more of a person than one click.
    All,
    /// A person opens a dialog in Photoshop.
    Busy,
    /// Nobody answers macOS.
    Question,
    /// The person clicks "Don't Allow".
    Refused,
}

impl Step {
    const ALL: [(&'static str, Self); 4] = [
        ("all", Self::All),
        ("busy", Self::Busy),
        ("question", Self::Question),
        ("refused", Self::Refused),
    ];
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self {
            why: format!("a file of the check failed: {error}"),
            whole_run: true,
        }
    }
}

pub type Outcome<T = ()> = Result<T, Stop>;

/// End only this part.
pub fn stop<T>(why: impl Into<String>) -> Outcome<T> {
    Err(Stop {
        why: why.into(),
        whole_run: false,
    })
}

/// End the run, because nothing after this makes sense.
pub fn end_run<T>(why: impl Into<String>) -> Outcome<T> {
    Err(Stop {
        why: why.into(),
        whole_run: true,
    })
}

pub fn run() -> ExitCode {
    let refused = ExitCode::from(2);
    if !mail_desk::attended_run_ready() || !photoshop_desk::commands_in_this_build() {
        return refused;
    }
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [mode, pid] = &args[..] {
        if mode == "verify-cleanup" {
            if let Some(pid) = pid.to_str().and_then(|n| n.parse().ok()) {
                return verify_cleanup(pid).unwrap_or(ExitCode::FAILURE);
            }
        }
        return refused;
    }
    let [arg] = &args[..] else {
        return refused;
    };
    let Some((name, step)) = Step::ALL.into_iter().find(|(name, _)| arg == name) else {
        return refused;
    };
    let Some(scratch) = env::var_os("XDG_DATA_HOME").map(PathBuf::from) else {
        return refused;
    };
    let Ok(report) = Report::new(name, &scratch) else {
        return refused;
    };
    match perform(step, scratch, report) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) | Err(_) => ExitCode::FAILURE,
    }
}

/// A delayed error can outlast cleanup. Read back the counts and the dialog
/// setting independently, without a new prompt or any further export.
fn verify_cleanup(pid: i32) -> Option<ExitCode> {
    let scratch = fs::canonicalize(env::var_os("XDG_DATA_HOME")?).ok()?;
    let output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(scratch.join("cleanup-status.txt"))
        .ok()?;
    open_events_for_attended_check();
    send_without_question_for_attended_check(true);
    let deadline = Instant::now() + READ_TIME;
    let app = PhotoshopProcess::running(deadline).ok()?;
    if pid != app.pid() || frontmost_process_id() == Some(pid) {
        return None;
    }
    let permission = app.automation(deadline).ok()?;
    use std::io::Write;
    let mut output = output;
    writeln!(output, "Automation: {permission:?}").ok()?;
    if permission != AutomationState::Allowed {
        return None;
    }
    let time = || RequestTime::until(Instant::now() + READ_TIME);
    let behind = || frontmost_process_id().is_some_and(|front| front != pid);
    let dialogs = app.dialogs(time(), behind).ok()?;
    let open = app.document_numbers(time(), behind).ok()?.len();
    writeln!(output, "Documents: {open}; dialogs: {dialogs:?}").ok()?;
    if !behind() {
        return None;
    }
    let answer = app
        .run_desk_script(
            DeskScript::CleanupStatus,
            DeskInput {
                folder: &scratch,
                made: &[],
                about: "",
            },
            READ_TIME,
        )
        .ok()?;
    let [documents, sets, actions, own] = crate::actions::read_numbers(answer.text.as_deref()?)?;
    writeln!(
        output,
        "Documents: {documents}; sets: {sets}; Actions: {actions}; test sets: {own}"
    )
    .ok()?;
    Some(ExitCode::SUCCESS)
}

fn perform(step: Step, scratch: PathBuf, report: Report) -> io::Result<bool> {
    let mut check = match Check::start(scratch, report) {
        Ok(check) => check,
        Err(ended) => {
            let (mut report, stop) = *ended;
            report.row(false, "the check can start", &stop.why)?;
            return report.end();
        }
    };
    let (case, one_step): (_, fn(&mut Check) -> Outcome) = match step {
        Step::All => {
            whole_run(&mut check);
            return check.finish();
        }
        Step::Busy => ("dialog", Check::dialog),
        Step::Question => ("question", Check::question),
        Step::Refused => ("refused", Check::refused),
    };
    check.begin_case(case);
    let ended = catch_unwind(AssertUnwindSafe(|| one_step(&mut check)));
    let failed = || end_run("the check itself failed");
    if let Err(stop) = ended.unwrap_or_else(|_| failed()) {
        check.ended_early_with(&stop.why);
    }
    check.clean_up();
    check.finish()
}

/// The answer to one call of a command.
pub struct Called {
    pub answer: Value,
    pub ends: Ends,
}

impl Called {
    /// `ok`, `uncertain` or the code of the refusal.
    pub fn outcome(&self) -> &str {
        self.answer["outcome"]
            .as_str()
            .or(self.answer["result"]["status"].as_str())
            .unwrap_or("ok")
    }

    /// The outcome, and how the requests ended.
    pub fn seen(&self) -> String {
        format!("{}; {}", self.outcome(), describe(&self.ends))
    }
}

/// An open document of the check. Its id came from the check's own script.
#[derive(Clone, Copy)]
pub struct Known {
    pub id: i32,
    pub name: &'static str,
    /// The file that the check wrote, unless Photoshop made the document.
    pub file: Option<&'static Written>,
}

pub struct Check {
    pub report: Report,
    pub scratch: PathBuf,
    pub app: PhotoshopProcess,
    watch: FrontWatch,
    runtime: tokio::runtime::Runtime,
    host: photoshop_desk::Host,
    pub own: OwnDocuments,
    pub known: Vec<Known>,
    /// The ids of all documents that were open before the check.
    pub open_before: Option<Vec<i32>>,
    /// Whether Photoshop showed windows to programs before the check. During it,
    /// the setting is `never`.
    pub dialogs_before: Option<Dialogs>,
    /// The requests of the first export that saved a picture.
    pub saved: Option<Ends>,
    /// The first error of writing the log. Nothing else could report it.
    log_failed: Option<io::Error>,
}

/// Sends the fixed scripts, and logs how each of them ended.
pub struct Sender<'a> {
    app: PhotoshopProcess,
    report: &'a mut Report,
}

impl Photoshop for Sender<'_> {
    fn run(&mut self, script: Script, input: &Input, time: Duration) -> Result<String, String> {
        let sent = match script {
            Script::Make => DeskScript::Make,
            Script::Open => DeskScript::Open,
            Script::State => DeskScript::State,
            Script::Front => DeskScript::Front,
            Script::Close => DeskScript::Close,
            Script::CountActions => DeskScript::CountActions,
            Script::LoadActions => DeskScript::LoadActions,
            Script::OwnActions => DeskScript::OwnActions,
        };
        let input = DeskInput {
            folder: input.folder,
            made: input.made,
            about: input.about,
        };
        let began = Instant::now();
        let answer = self.app.run_desk_script(sent, input, time);
        let ended = match &answer {
            Ok(answer) => describe_end(&answer.end),
            Err(reason) => format!("{reason:?}"),
        };
        let took = began.elapsed().as_secs_f32();
        self.report
            .note(&format!("script {script:?}: {ended} after {took:.1} s"))
            .map_err(|error| error.to_string())?;
        answer.ok().and_then(|answer| answer.text).ok_or(ended)
    }

    fn wait(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

impl Check {
    fn start(scratch: PathBuf, report: Report) -> Result<Self, Box<(Report, Stop)>> {
        // `run` has checked the person's approval before it calls this.
        open_events_for_attended_check();
        let prepared = (|| {
            let app = PhotoshopProcess::running(Instant::now() + READ_TIME).or_else(|error| {
                end_run(format!("there is no Photoshop to ask ({:?})", error.reason))
            })?;
            if frontmost_process_id() == Some(app.pid()) {
                return end_run("Photoshop is in front. Bring another program to the front first");
            }
            // macOS says /private/tmp where the person says /tmp.
            let scratch = fs::canonicalize(&scratch)?;
            let home = scratch.join("home");
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(home.join("Pictures"))?;
            if !photoshop_desk::save_pictures_in(home) {
                return end_run("the folder for pictures was already chosen");
            }
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            Ok((app, runtime, scratch))
        })();
        match prepared {
            Err(why) => Err(Box::new((report, why))),
            Ok((app, runtime, scratch)) => {
                let host = {
                    let _entered = runtime.enter();
                    photoshop_desk::Host::default()
                };
                Ok(Self {
                    report,
                    app,
                    watch: FrontWatch::start(app.pid()),
                    runtime,
                    host,
                    own: OwnDocuments::new(scratch.join("documents")),
                    scratch,
                    known: Vec::new(),
                    open_before: None,
                    dialogs_before: None,
                    saved: None,
                    log_failed: None,
                })
            }
        }
    }

    fn finish(self) -> io::Result<bool> {
        let Self {
            mut report,
            watch,
            runtime,
            log_failed,
            ..
        } = self;
        let seen = watch.end();
        report.begin("front window")?;
        // The person goes on working, so a change alone is no failure. Only
        // Photoshop has to stay behind.
        for change in &seen.changes {
            report.note(&format!(
                "FRONT {} after {:.1} s, during {}",
                change.application,
                change.after.as_secs_f32(),
                change.during
            ))?;
        }
        report.row(
            seen.looks > 0 && !seen.photoshop,
            "Photoshop never comes to the front",
            &format!("{} looks", seen.looks),
        )?;
        // A hanging request must not keep the program from ending.
        runtime.shutdown_background();
        let passed = report.end()?;
        log_failed.map_or(Ok(passed), Err)
    }

    fn begin_case(&mut self, case: &'static str) {
        self.watch.begin(case);
        let begun = self.report.begin(case);
        self.keep(begun);
    }

    /// Remember that the log couldn't be written where nothing can stop.
    pub fn keep(&mut self, written: io::Result<()>) {
        if let Err(error) = written {
            self.log_failed.get_or_insert(error);
        }
    }

    fn ended_early_with(&mut self, why: &str) {
        // What the person stopped has shown nothing for or against Photoshop.
        let written = if self.stop_wanted() {
            self.report.not_measured("the rest of this part", why)
        } else {
            self.report.row(false, "the rest of this part", why)
        };
        self.keep(written);
    }

    /// The scripts about the check's documents, and what sends them.
    pub fn own(&mut self) -> (&mut OwnDocuments, Sender<'_>) {
        let sender = Sender {
            app: self.app,
            report: &mut self.report,
        };
        (&mut self.own, sender)
    }

    /// Ctrl-C ends the run before the next request. What is under way ends first.
    pub fn go_on(&self) -> Outcome {
        if self.stop_wanted() {
            return end_run("the person stopped the check");
        }
        Ok(())
    }

    fn automation(&self) -> Outcome<AutomationState> {
        self.app
            .automation(Instant::now() + READ_TIME)
            .or_else(|error| end_run(format!("Photoshop is gone ({:?})", error.reason)))
    }

    pub fn require_permission(&self) -> Outcome {
        match self.automation()? {
            AutomationState::Allowed => Ok(()),
            state => end_run(format!(
                "macOS must allow this program to control Photoshop first ({state:?})"
            )),
        }
    }

    /// One call of `documents` or `export`, the way an agent makes it.
    pub fn call(&mut self, what: &str, action: &str, input: Value) -> Outcome<Called> {
        self.call_in(what, action, input, None)
    }

    pub fn call_in(
        &mut self,
        what: &str,
        action: &str,
        input: Value,
        temporary: Option<PathBuf>,
    ) -> Outcome<Called> {
        self.go_on()?;
        take_recorded_ends();
        let started = Instant::now();
        let answer = match temporary {
            Some(folder) => self.runtime.block_on(self.host.export_in(input, folder)),
            None => self.runtime.block_on(self.host.call(action, input)),
        };
        let called = Called {
            answer,
            ends: take_recorded_ends(),
        };
        let number = &called.answer["error"];
        let number = number.as_i64().map(|number| format!(" ({number})"));
        self.report.note(&format!(
            "{what}: {}{} after {:.1} s; {}",
            called.outcome(),
            number.unwrap_or_default(),
            started.elapsed().as_secs_f32(),
            describe(&called.ends),
        ))?;
        if called.ends.iter().any(|(name, end)| {
            *name == "export"
                && matches!(end, RecordedEnd::TimedOut | RecordedEnd::ReplyError(8007))
        }) {
            return end_run(format!("{what} was interrupted: {}", called.seen()));
        }
        Ok(called)
    }

    /// One request of the adapter itself, without a command around it.
    pub fn ask<T>(
        &mut self,
        what: &str,
        request: impl FnOnce(&PhotoshopProcess) -> Result<T, PhotoshopError>,
    ) -> Outcome<(Result<T, PhotoshopError>, Ends)> {
        self.go_on()?;
        take_recorded_ends();
        let result = request(&self.app);
        let ends = take_recorded_ends();
        let meaning = match &result {
            Ok(_) => "answered".to_owned(),
            Err(error) => format!("{:?}, {:?}", error.reason, error.ended),
        };
        self.report
            .note(&format!("{what}: {meaning}; {}", describe(&ends)))?;
        Ok((result, ends))
    }

    pub fn row(&mut self, confirmed: bool, expected: &str, ends: &Ends) -> Outcome {
        Ok(self.report.row(confirmed, expected, &describe(ends))?)
    }

    /// Make sure that Photoshop shows no window for an error, and remember how the
    /// person has this set. False if Photoshop doesn't answer.
    pub fn show_no_windows(&mut self) -> Outcome<bool> {
        let time = || RequestTime::until(Instant::now() + 2 * READ_TIME);
        let (dialogs, _) = self.ask("the setting for dialogs", |app| {
            app.dialogs(time(), || true)
        })?;
        let Ok(dialogs) = dialogs else {
            return Ok(false);
        };
        self.dialogs_before.get_or_insert(dialogs);
        if dialogs == Dialogs::Never {
            return Ok(true);
        }
        let (set, _) = self.ask("no dialogs from now on", |app| {
            app.set_dialogs(Dialogs::Never, time(), || true)
        })?;
        Ok(set.is_ok())
    }

    pub fn require_no_windows(&mut self) -> Outcome {
        if self.show_no_windows()? {
            return Ok(());
        }
        end_run("Photoshop doesn't let the check turn its dialogs off")
    }

    /// What macOS says without asking, before the first real request.
    fn would_ask(&mut self) -> Outcome {
        send_without_question_for_attended_check(true);
        let asked = self.ask("a request that may not show macOS's question", |app| {
            app.document_numbers(RequestTime::until(Instant::now() + 2 * READ_TIME), || true)
        });
        send_without_question_for_attended_check(false);
        let (result, ends) = asked?;
        self.row(
            has_number(&ends, WOULD_REQUIRE_CONSENT)
                && result.is_err_and(|error| error.reason == Reason::AutomationRefused),
            "-1744 means that macOS would have to ask",
            &ends,
        )
    }

    /// Make macOS ask, and wait for the person's click.
    fn permission(&mut self) -> Outcome {
        match self.automation()? {
            AutomationState::Allowed => {
                self.report.not_measured(
                    "-1744 means that macOS would have to ask",
                    "macOS has allowed this program already",
                )?;
                return Ok(());
            }
            AutomationState::Undecided => {}
            state => {
                return end_run(format!(
                    "macOS doesn't let this program control Photoshop ({state:?}). Turn it on in \
                     System Settings > Privacy & Security > Automation, then start again"
                ))
            }
        }
        self.would_ask()?;
        let (app, began) = (self.app, Instant::now());
        // On a thread of its own, so that Ctrl-C ends the waiting.
        let asking = std::thread::spawn(move || {
            let time = RequestTime::while_macos_asks(Instant::now() + PERSON_TIME);
            let _ = app.document_numbers(time, || true);
        });
        while !asking.is_finished() {
            self.go_on()?;
            std::thread::sleep(Duration::from_millis(100));
        }
        let state = self.automation()?;
        if state != AutomationState::Allowed {
            return end_run(format!("nobody clicked \"Allow\" ({state:?})"));
        }
        let waited = began.elapsed().as_secs();
        Ok(self.report.row(
            true,
            "one click allows the check to control Photoshop",
            &format!("allowed after {waited} s"),
        )?)
    }

    /// Nobody may answer macOS during this step.
    fn question(&mut self) -> Outcome {
        let state = self.automation()?;
        if state != AutomationState::Undecided {
            return stop(format!(
                "macOS has already decided about this copy of the program ({state:?}). \
                 Only a new copy in a new folder is asked about again"
            ));
        }
        self.would_ask()?;
        let called = self.call(
            "documents, macOS's question unanswered",
            "documents",
            json!({}),
        )?;
        self.report.check(
            called.outcome() == NOT_ALLOWED,
            "an unanswered question is refused with the Automation sentence",
        )?;
        self.report.check(
            called
                .ends
                .iter()
                .all(|(_, end)| *end == RecordedEnd::TimedOut)
                && called.ends.len() <= 1,
            "at most one request was sent, and it had no reply",
        )?;
        let state = self.automation()?;
        // While the question is on the screen, macOS may not answer the read.
        self.report.check(
            !matches!(state, AutomationState::Allowed | AutomationState::Refused),
            &format!("nobody has answered macOS ({state:?})"),
        )?;
        self.report
            .look("Did macOS's question name this program and Photoshop?".to_owned());
        Ok(())
    }

    /// The person clicks "Don't Allow", now or before.
    fn refused(&mut self) -> Outcome {
        let time = match self.automation()? {
            AutomationState::Refused => RequestTime::until(Instant::now() + READ_TIME),
            AutomationState::Undecided => {
                RequestTime::while_macos_asks(Instant::now() + PERSON_TIME)
            }
            state => {
                return stop(format!(
                    "this step is about a refusal, but macOS says {state:?}"
                ))
            }
        };
        let (result, ends) = self.ask("a request without permission", |app| {
            app.document_numbers(time, || true)
        })?;
        self.row(
            has_number(&ends, NOT_PERMITTED)
                && result.is_err_and(|error| error.reason == Reason::AutomationRefused),
            "-1743 means that macOS doesn't allow it",
            &ends,
        )?;
        let state = self.automation()?;
        if state != AutomationState::Refused {
            return stop(format!("macOS wasn't answered with a refusal ({state:?})"));
        }
        for (action, input) in [
            ("documents", json!({})),
            ("export", json!({"document": 1, "format": "png"})),
        ] {
            let called = self.call(&format!("{action} without permission"), action, input)?;
            self.report.check(
                called.outcome() == NOT_ALLOWED && called.ends.is_empty(),
                &format!("{action} is refused and asks Photoshop nothing"),
            )?;
        }
        Ok(())
    }
}

impl Run for Check {
    /// The script that started the check makes this file when it gets a Ctrl-C.
    fn stop_wanted(&self) -> bool {
        fs::symlink_metadata(self.scratch.join("stop")).is_ok()
    }

    fn begin(&mut self, part: Part) {
        self.begin_case(part.name());
    }

    fn part(&mut self, part: Part) -> Outcome {
        self.go_on()?;
        if part > Part::Permission && !self.show_no_windows()? {
            // An earlier part has its row about that already.
            return Ok(self
                .report
                .not_measured("the whole part", "Photoshop doesn't answer any more")?);
        }
        match part {
            Part::Permission => {
                self.permission()?;
                self.require_no_windows()
            }
            Part::NoneOpen => self.none_open(),
            Part::Documents => self.documents(),
            Part::Exports => self.exports(),
            Part::Front => self.front(),
            Part::Script => self.script(),
            Part::Actions => self.actions(),
            Part::OtherMode => self.other_mode(),
            Part::WrongNumber => self.wrong_number(),
            Part::ReadOnly => self.read_only(),
            Part::FullDisk => self.full_disk(),
        }
    }

    fn ended_early(&mut self, _: Part, why: &str) {
        self.ended_early_with(why);
    }

    fn not_reached(&mut self, part: Part, why: &str) {
        self.begin_case(part.name());
        let written = self.report.not_measured("the whole part", why);
        self.keep(written);
    }

    fn clean_up(&mut self) {
        self.begin_case("clean up");
        let written = self.remove_everything();
        self.keep(written);
    }
}
