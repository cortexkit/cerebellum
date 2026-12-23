//! The steps: what each asks Photoshop, and what must come back.

use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use cerebellum::{desk_probe::photoshop_desk, mail_desk};
use cerebellum_macos::{
    apple_mail::open_events_for_attended_check,
    frontmost_process_id,
    photoshop::{
        send_without_question_for_attended_check, take_recorded_ends, AutomationState,
        ExportFormat, PhotoshopError, PhotoshopProcess, Reason, RecordedEnd, RequestTime,
    },
};
use serde_json::{json, Value};

use crate::{
    documents::{
        changed_files, write_all, Shown, Written, ARTBOARDS, MULTICHANNEL, SAME_NAME, SLICES,
        TRANSPARENT, UNSAVED, WRITTEN,
    },
    report::{describe, has_number, number, Ends, Report},
};

/// macOS's and Photoshop's numbers that the reply table gives a meaning.
const NO_SUCH_OBJECT: i32 = -1728;
const NO_USER_INTERACTION: i32 = -1713;
const NOT_PERMITTED: i32 = -1743;
const WOULD_REQUIRE_CONSENT: i32 = -1744;

const READ_TIME: Duration = Duration::from_secs(5);
const EXPORT_TIME: Duration = Duration::from_secs(60);
/// How long the person has to answer macOS.
const PERSON_TIME: Duration = Duration::from_secs(120);

const NOT_ALLOWED: &str = "automation_permission_required";

#[derive(Clone, Copy)]
enum Step {
    Question,
    Refused,
    NoneOpen,
    Make,
    Exports,
    Front,
    Busy,
    Folders,
}

impl Step {
    const ALL: [(&'static str, Self); 8] = [
        ("question", Self::Question),
        ("refused", Self::Refused),
        ("none-open", Self::NoneOpen),
        ("make", Self::Make),
        ("exports", Self::Exports),
        ("front", Self::Front),
        ("busy", Self::Busy),
        ("folders", Self::Folders),
    ];
}

/// Why a step ended early.
struct Stop(String);

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self(format!("a file of the check failed: {error}"))
    }
}

type Outcome<T = ()> = Result<T, Stop>;

fn stop<T>(why: impl Into<String>) -> Outcome<T> {
    Err(Stop(why.into()))
}

pub fn run() -> ExitCode {
    let refused = ExitCode::from(2);
    if !mail_desk::attended_run_ready() || !photoshop_desk::commands_in_this_build() {
        return refused;
    }
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [arg] = &args[..] else {
        return refused;
    };
    let Some((name, step)) = Step::ALL.into_iter().find(|(name, _)| arg == name) else {
        return refused;
    };
    let Some(scratch) = env::var_os("XDG_DATA_HOME").map(PathBuf::from) else {
        return refused;
    };
    let Ok(report) = Report::new(name) else {
        return refused;
    };
    match perform(step, scratch, report) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) | Err(_) => ExitCode::FAILURE,
    }
}

fn perform(step: Step, scratch: PathBuf, mut report: Report) -> io::Result<bool> {
    let documents = scratch.join("documents");
    if matches!(step, Step::Make) {
        let made = write_all(&documents);
        report.check(made.is_ok(), "the test documents are written")?;
        return report.end();
    }
    let mut check = match Check::start(scratch, report) {
        Ok(check) => check,
        Err((mut report, Stop(why))) => {
            report.check(false, &format!("stopped: {why}"))?;
            return report.end();
        }
    };
    let result = match step {
        Step::Question => check.question(),
        Step::Refused => check.refused(),
        Step::NoneOpen => check.none_open(),
        Step::Make => Ok(()),
        Step::Exports => check.exports(&documents),
        Step::Front => check.front(),
        Step::Busy => check.busy(),
        Step::Folders => check.folders(),
    };
    if let Err(Stop(why)) = result {
        check.report.check(false, &format!("stopped: {why}"))?;
    }
    check.finish()
}

/// Looks again and again at which program has the front window.
struct FrontWatch {
    over: Arc<AtomicBool>,
    /// How often it could look, and whether Photoshop was ever in front.
    looking: JoinHandle<(u32, bool)>,
}

impl FrontWatch {
    fn start(photoshop: i32) -> Self {
        let over = Arc::new(AtomicBool::new(false));
        let until = Arc::clone(&over);
        let looking = std::thread::spawn(move || {
            let (mut looks, mut in_front) = (0, false);
            loop {
                // Read first, so that the last look comes after the last request.
                let last = until.load(Ordering::Acquire);
                if let Some(front) = frontmost_process_id() {
                    looks += 1;
                    in_front |= front == photoshop;
                }
                if last {
                    return (looks, in_front);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Self { over, looking }
    }

    fn end(self) -> (u32, bool) {
        self.over.store(true, Ordering::Release);
        self.looking.join().unwrap_or((0, true))
    }
}

/// The answer to one call of a command.
struct Called {
    answer: Value,
    ends: Ends,
}

impl Called {
    /// `ok`, `uncertain` or the code of the refusal.
    fn outcome(&self) -> &str {
        self.answer["outcome"]
            .as_str()
            .or(self.answer["result"]["status"].as_str())
            .unwrap_or("ok")
    }
}

/// An open test document. The step `exports` saves them for later steps.
#[derive(Clone, Debug, PartialEq)]
struct Open {
    id: i64,
    name: String,
    front: bool,
}

struct Check {
    report: Report,
    scratch: PathBuf,
    app: PhotoshopProcess,
    watch: FrontWatch,
    runtime: tokio::runtime::Runtime,
    host: photoshop_desk::Host,
    /// The requests of the first export that saved a picture.
    saved: Option<Ends>,
}

impl Check {
    fn start(scratch: PathBuf, report: Report) -> Result<Self, (Report, Stop)> {
        // `run` has checked the person's approval before it calls this.
        open_events_for_attended_check();
        let prepared = (|| {
            let app = PhotoshopProcess::running(Instant::now() + READ_TIME)
                .map_err(|error| Stop(format!("no Photoshop to ask ({:?})", error.reason)))?;
            if frontmost_process_id() == Some(app.pid()) {
                return stop("Photoshop is in front. Bring another program to the front first");
            }
            let home = scratch.join("home");
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(home.join("Pictures"))?;
            if !photoshop_desk::save_pictures_in(home) {
                return stop("the folder for pictures was already chosen");
            }
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            Ok((app, runtime))
        })();
        match prepared {
            Err(why) => Err((report, why)),
            Ok((app, runtime)) => {
                let host = {
                    let _entered = runtime.enter();
                    photoshop_desk::Host::default()
                };
                Ok(Self {
                    report,
                    scratch,
                    app,
                    watch: FrontWatch::start(app.pid()),
                    runtime,
                    host,
                    saved: None,
                })
            }
        }
    }

    fn finish(self) -> io::Result<bool> {
        let Self {
            mut report,
            watch,
            runtime,
            ..
        } = self;
        let (looks, in_front) = watch.end();
        report.check(
            looks > 0 && !in_front,
            &format!("Photoshop stayed behind the other windows ({looks} looks)"),
        )?;
        // A hanging request must not keep the program from ending.
        runtime.shutdown_background();
        report.end()
    }

    fn automation(&self) -> Outcome<AutomationState> {
        self.app
            .automation(Instant::now() + READ_TIME)
            .map_err(|error| Stop(format!("Photoshop is gone ({:?})", error.reason)))
    }

    fn require_permission(&self) -> Outcome {
        match self.automation()? {
            AutomationState::Allowed => Ok(()),
            state => stop(format!(
                "macOS must allow this program to control Photoshop first ({state:?})"
            )),
        }
    }

    /// One call of `documents` or `export`, the way an agent makes it.
    fn call(&mut self, what: &str, action: &str, input: Value) -> Outcome<Called> {
        take_recorded_ends();
        let started = Instant::now();
        let answer = self.runtime.block_on(self.host.call(action, input));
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
        Ok(called)
    }

    /// One request of the adapter itself, without a command around it.
    fn ask<T>(
        &mut self,
        what: &str,
        request: impl FnOnce(&PhotoshopProcess) -> Result<T, PhotoshopError>,
    ) -> Outcome<(Result<T, PhotoshopError>, Ends)> {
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

    fn row(&mut self, confirmed: bool, assumption: &str, ends: &Ends) -> Outcome {
        Ok(self.report.row(confirmed, assumption, &describe(ends))?)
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
        )?;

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
            .look("Did macOS's question name this program and Photoshop?")?;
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

    fn none_open(&mut self) -> Outcome {
        self.require_permission()?;
        let time = || RequestTime::until(Instant::now() + 2 * READ_TIME);
        let (numbers, ends) = self.ask("the numbers of no document", |app| {
            app.document_numbers(time(), || true)
        })?;
        if numbers.as_ref().is_ok_and(|numbers| !numbers.is_empty()) {
            return stop("a document is open. Close all of them for this step");
        }
        self.row(
            numbers == Ok(Vec::new()),
            "without a document, the list is empty or refused with -1728",
            &ends,
        )?;
        let (current, ends) = self.ask("no current document", |app| {
            app.current_document(time(), || true)
        })?;
        self.row(
            current == Ok(None) && has_number(&ends, NO_SUCH_OBJECT),
            "without a document, the current one is refused with -1728",
            &ends,
        )?;
        let called = self.call("documents, none open", "documents", json!({}))?;
        self.report.check(
            called.answer["result"] == json!({"documents": [], "more": false}),
            "no open document is an empty list",
        )?;
        Ok(())
    }

    /// The open test documents, in Photoshop's order. The others are counted,
    /// but their names go nowhere.
    fn list(&mut self) -> Outcome<(Vec<Open>, Ends)> {
        let called = self.call("documents", "documents", json!({}))?;
        let Some(listed) = called.answer["result"]["documents"].as_array() else {
            return stop("the documents can't be listed");
        };
        let ours: Vec<_> = listed
            .iter()
            .filter_map(|document| {
                Some(Open {
                    id: document["id"].as_i64()?,
                    name: document["name"].as_str()?.to_owned(),
                    front: document["front"].as_bool()?,
                })
            })
            .filter(|open| {
                [UNSAVED, ARTBOARDS, SLICES].contains(&open.name.as_str())
                    || WRITTEN.iter().any(|written| written.name == open.name)
            })
            .collect();
        self.report.note(&format!(
            "{} documents are open, {} of them for this check; more: {}",
            listed.len(),
            ours.len(),
            called.answer["result"]["more"]
        ))?;
        Ok((ours, called.ends))
    }

    fn exports(&mut self, files: &Path) -> Outcome {
        self.require_permission()?;
        let (open, ends) = self.list()?;
        let numbers = ends
            .iter()
            .find(|(request, _)| *request == "document numbers");
        self.row(
            open.len() > 1
                && numbers.is_some_and(|(_, end)| {
                    matches!(end, RecordedEnd::Result(shape) if shape.starts_with("list of "))
                }),
            "the numbers of all documents are one list",
            &numbers.cloned().into_iter().collect(),
        )?;
        let mut expected: Vec<_> = WRITTEN.iter().map(|document| document.name).collect();
        expected.extend([UNSAVED, ARTBOARDS, SLICES]);
        expected.sort_unstable();
        let mut found: Vec<_> = open.iter().map(|open| open.name.as_str()).collect();
        found.sort_unstable();
        self.report.check(
            found == expected,
            &format!(
                "every test document is open once; found: {}",
                found.join(", ")
            ),
        )?;
        self.save_open(&open)?;

        let mut same = Vec::new();
        for document in &open {
            for format in ["png", "jpeg"] {
                let shown = self.export_one(document, format)?;
                if document.name == SAME_NAME && format == "png" {
                    same.push(shown);
                }
            }
        }
        self.check_same_name(&same)?;
        let saved = self.saved.take();
        self.row(
            saved.is_some(),
            "Photoshop accepts a file URL as the place for the picture",
            &saved.unwrap_or_default(),
        )?;
        self.not_open(&open)?;

        let (after, _) = self.list()?;
        self.report.check(
            after == open,
            "the same documents are open and the same one is in front as before",
        )?;
        let changed = changed_files(files);
        self.report.check(
            changed.is_empty(),
            &format!("the documents' files are unchanged {}", changed.join(", ")),
        )?;
        for question in [
            "Is every picture in home/Pictures/Alfonso right, also its transparency and colours?",
            "Does no document's tab show an asterisk that wasn't there before?",
            "Does no document's History panel have a new entry?",
        ] {
            self.report.look(question)?;
        }
        Ok(())
    }

    /// Export a document without giving a name. Returns the PNG's document if
    /// it is one of the check's own files.
    fn export_one(&mut self, open: &Open, format: &str) -> Outcome<Option<&'static Written>> {
        let name = open.name.as_str();
        let what = format!("export {name} as {format}");
        let input = json!({"document": open.id, "format": format});
        let called = self.call(&what, "export", input)?;
        let outcome = called.outcome();
        if name == SLICES {
            self.report.check(
                outcome == "export_several_files",
                &format!("{what}: a document with slices is refused"),
            )?;
            return Ok(None);
        }
        if name == MULTICHANNEL && outcome != "ok" {
            let export = called.ends.last();
            self.row(
                outcome == "photoshop_failed"
                    && export.is_some_and(|(_, end)| matches!(end, RecordedEnd::ReplyError(_))),
                "a mode that save for web doesn't take is an error with a number",
                &called.ends,
            )?;
            return Ok(None);
        }
        self.report
            .check(outcome == "ok", &format!("{what}: a picture is saved"))?;
        if outcome == "ok" && self.saved.is_none() {
            self.saved = Some(called.ends.clone());
        }
        let result = &called.answer["result"];
        let Some(file) = result["file"].as_str() else {
            return Ok(None);
        };
        self.report.note(&format!(
            "  {} by {} pixels, {} bytes: {file}",
            result["width"], result["height"], result["bytes"]
        ))?;
        let own: Vec<_> = WRITTEN
            .iter()
            .filter(|document| document.name == name)
            .collect();
        if format == "jpeg" {
            let right_size = own.is_empty()
                || own.iter().any(|document| {
                    result["width"] == document.width && result["height"] == document.height
                });
            self.report
                .check(right_size, &format!("{what}: the size is right"))?;
            return Ok(None);
        }
        let shown = match Shown::read(Path::new(file)) {
            Ok(shown) => shown,
            Err(why) => {
                self.report.check(false, &format!("{what}: {why}"))?;
                return Ok(None);
            }
        };
        // Not judged: the person's settings decide whether a document made in
        // Photoshop has a profile, and the check's own files have none.
        let profile = if shown.has_profile { "a" } else { "no" };
        self.report
            .note(&format!("  the PNG has {profile} colour profile"))?;
        let person_made = own.is_empty();
        let is_of = own.into_iter().find(|document| shown.is_of(document));
        if !person_made {
            self.report.check(
                is_of.is_some(),
                &format!("{what}: size, fields and transparency are right"),
            )?;
        }
        Ok(is_of)
    }

    /// Both documents with the same name must give their own picture.
    fn check_same_name(&mut self, shown: &[Option<&Written>]) -> Outcome {
        let folders: Vec<_> = shown.iter().flatten().map(|found| found.folder).collect();
        Ok(self.report.check(
            matches!(folders[..], [first, second] if first != second),
            "the two documents with the same name gave two different pictures",
        )?)
    }

    fn not_open(&mut self, open: &[Open]) -> Outcome {
        let free = open.iter().map(|open| open.id).max().unwrap_or(0) + 1_000;
        // Without a name, the first request reads the document's own. With
        // one, the first request is the export itself.
        for (request, input) in [
            ("document name", json!({"document": free, "format": "png"})),
            (
                "export",
                json!({"document": free, "format": "png", "name": "desk-not-open"}),
            ),
        ] {
            let called = self.call(
                &format!("a number that isn't open, {request}"),
                "export",
                input,
            )?;
            self.report.check(
                called.outcome() == "document_not_open",
                "a document that isn't open is refused as that",
            )?;
            self.row(
                called.ends.len() == 1 && has_number(&called.ends, NO_SUCH_OBJECT),
                &format!("-1728 means that no document has this number ({request})"),
                &called.ends,
            )?;
        }
        Ok(())
    }

    /// The person has brought one of the documents that share a name to the
    /// front since `exports`, and does the same with the other one after this.
    fn front(&mut self) -> Outcome {
        self.require_permission()?;
        let saved = self.saved_open()?;
        let (open, _) = self.list()?;
        let numbers = |open: &[Open]| -> Vec<i64> { open.iter().map(|open| open.id).collect() };
        let mut sorted = [numbers(&saved), numbers(&open)];
        sorted
            .iter_mut()
            .for_each(|numbers| numbers.sort_unstable());
        self.report.check(
            sorted[0] == sorted[1],
            "every document kept its number while another one came to the front",
        )?;
        let same: Vec<_> = open.iter().filter(|open| open.name == SAME_NAME).collect();
        if !same.iter().any(|open| open.front) {
            return stop(format!("bring a window of {SAME_NAME} to the front first"));
        }
        let mut shown = Vec::new();
        for document in same {
            let picture = self.export_one(document, "png")?;
            if let (true, Some(picture)) = (document.front, picture) {
                self.report.look(&format!(
                    "Is the {SAME_NAME} in front {} pixels wide and {} high?",
                    picture.width, picture.height
                ))?;
            }
            shown.push(picture);
        }
        self.check_same_name(&shown)
    }

    /// The person has opened a dialog or left an edit unfinished.
    fn busy(&mut self) -> Outcome {
        self.require_permission()?;
        let document = self.saved_id(TRANSPARENT)?;
        let listed = self.call("documents while busy", "documents", json!({}))?;
        self.report.check(
            ["ok", "photoshop_busy"].contains(&listed.outcome()),
            "the list is answered, or refused as busy",
        )?;
        let export = json!({"document": document, "format": "png", "name": "desk-busy"});
        let export = self.call("export while busy", "export", export)?;
        self.report.check(
            export.outcome() == "photoshop_busy",
            "an export is refused as busy",
        )?;
        let mut ends = listed.ends;
        ends.extend(export.ends);
        self.row(
            has_number(&ends, NO_USER_INTERACTION),
            "-1713 means that Photoshop waits for the person",
            &ends,
        )?;
        self.report
            .look("Were the dialog or the unfinished edit still there afterwards?")?;
        Ok(())
    }

    fn folders(&mut self) -> Outcome {
        self.require_permission()?;
        let document = self.saved_id(TRANSPARENT)?;

        let read_only = self.new_folder(&self.scratch, "read-only")?;
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o500))?;
        let exported = self.export_into(document, "a read-only folder", &read_only);
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o700))?;
        exported?;

        let disk = self.scratch.join("full");
        // Filling anything but the small disk image would fill the person's disk.
        let own_disk = fs::symlink_metadata(&disk).is_ok_and(|full| {
            full.is_dir()
                && fs::metadata(&self.scratch).is_ok_and(|scratch| scratch.dev() != full.dev())
        });
        if !own_disk {
            return stop("mount the small disk image at `full` in the scratch folder first");
        }
        let full = self.new_folder(&disk, "export")?;
        if !fill(&disk.join("filler"))? {
            return stop("the disk image is too large to fill");
        }
        self.export_into(document, "a full disk", &full)
    }

    fn new_folder(&self, parent: &Path, name: &str) -> Outcome<PathBuf> {
        let folder = parent.join(format!("{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&folder)?;
        Ok(folder)
    }

    /// Only the adapter, because a command always makes its own folder.
    fn export_into(&mut self, document: i32, place: &str, folder: &Path) -> Outcome {
        let (result, ends) = self.ask(&format!("export into {place}"), |app| {
            app.export(
                document,
                ExportFormat::Png,
                folder,
                RequestTime::until(Instant::now() + EXPORT_TIME),
                || true,
            )
        })?;
        let seen = ends.last().and_then(|(_, end)| number(end));
        self.row(
            seen.is_some() && result.is_err_and(|error| error.reason == Reason::Failed(seen)),
            &format!("{place} is an error with a number of its own"),
            &ends,
        )
    }

    fn saved_file(&self) -> PathBuf {
        self.scratch.join("open.json")
    }

    fn save_open(&self, open: &[Open]) -> Outcome {
        let open: Vec<_> = open
            .iter()
            .map(|open| json!([open.id, open.name]))
            .collect();
        Ok(fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(self.saved_file())?
            .write_all(json!(open).to_string().as_bytes())?)
    }

    /// The test documents that were open during `exports`.
    fn saved_open(&self) -> Outcome<Vec<Open>> {
        let saved = fs::read(self.saved_file())
            .ok()
            .and_then(|saved| serde_json::from_slice::<Vec<(i64, String)>>(&saved).ok());
        let Some(saved) = saved else {
            return stop("run the step `exports` first");
        };
        let open = |(id, name)| Open {
            id,
            name,
            front: false,
        };
        Ok(saved.into_iter().map(open).collect())
    }

    fn saved_id(&self, name: &str) -> Outcome<i32> {
        let saved = self.saved_open()?;
        let found = saved.iter().find(|open| open.name == name);
        match found.and_then(|open| i32::try_from(open.id).ok()) {
            Some(id) => Ok(id),
            None => stop(format!("{name} wasn't open during `exports`")),
        }
    }
}

/// Write until nothing more fits, but at most 32 MiB. True if the disk is full.
fn fill(filler: &Path) -> io::Result<bool> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(filler)?;
    let mut written = 0;
    // Smaller and smaller, so that no gap is left for a small picture.
    for size in [64 * 1024, 4 * 1024, 512] {
        let block = vec![1; size];
        loop {
            if written >= 32 * 1024 * 1024 {
                return Ok(false);
            }
            match file.write_all(&block).and_then(|()| file.sync_data()) {
                Ok(()) => written += size,
                Err(error) if error.kind() == io::ErrorKind::StorageFull => break,
                Err(error) => return Err(error),
            }
        }
    }
    Ok(true)
}
