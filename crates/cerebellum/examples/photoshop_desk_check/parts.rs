//! The parts of the run that are about the two commands: what each asks
//! Photoshop, and what must come back.

use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use cerebellum_macos::photoshop::{
    DeskInput, DeskScript, Dialogs, ExportFormat, Reason, RecordedEnd, RequestTime,
};
use cerebellum_macos::process_window_counts;
use serde_json::json;

use crate::{
    actions::OWN_SET,
    documents::{
        changed_files, write_all, Shown, ARTBOARDS, MULTICHANNEL, SAME_NAME, SLICES, TRANSPARENT,
        UNSAVED, WRITTEN,
    },
    own::{Left, State},
    report::{describe, describe_end, has_number, number, Ends},
    run::{end_run, stop, Check, Known, Outcome, READ_TIME},
};

/// Photoshop's numbers that the reply table gives a meaning.
const NO_SUCH_OBJECT: i32 = -1728;
const NO_USER_INTERACTION: i32 = -1713;
const NOT_AVAILABLE: i32 = 8800;

/// For what nobody has tried yet while Photoshop may not show windows. If one
/// opens all the same, there is no use in waiting longer.
const UNTRIED_TIME: Duration = Duration::from_secs(10);
/// How long the setting for dialogs may take to go back at the end.
const LAST_TIME: Duration = Duration::from_secs(4);
/// The script that keeps Photoshop busy takes 20 seconds.
const BUSY_SCRIPT_TIME: Duration = Duration::from_secs(40);
/// How long the person has to open a dialog, and to close it again.
const DIALOG_TIME: Duration = Duration::from_secs(60);

fn read_time() -> RequestTime {
    RequestTime::until(Instant::now() + 2 * READ_TIME)
}

// Photoshop can put up a dialog even with displayDialogs set to never. In
// particular, 8007 arrives *after* the person dismisses one. Only count a
// normal result or an understood refusal, not just any numeric status.
fn check_export(what: &str, ends: &Ends) -> Outcome {
    match ends.as_slice() {
        [("export", RecordedEnd::Result(shape))]
            if shape == "null" || shape == "no result (-1701)" =>
        {
            Ok(())
        }
        [("export", RecordedEnd::ReplyError(NOT_AVAILABLE | -120))] => Ok(()),
        _ => end_run(format!(
            "Export {what} was interrupted ({}). No more exports will be attempted.",
            describe(ends)
        )),
    }
}

impl Check {
    pub fn none_open(&mut self) -> Outcome {
        let (numbers, ends) = self.ask("the numbers of no document", |app| {
            app.document_numbers(read_time(), || true)
        })?;
        if numbers.as_ref().is_ok_and(|numbers| !numbers.is_empty()) {
            return Ok(self.report.not_measured(
                "the answers without an open document",
                "the person has a document open",
            )?);
        }
        self.row(
            numbers == Ok(Vec::new()),
            "without a document, the list is empty or refused with -1728",
            &ends,
        )?;
        let (current, ends) = self.ask("no current document", |app| {
            app.current_document(read_time(), || true)
        })?;
        self.row(
            current == Ok(None) && has_number(&ends, NO_SUCH_OBJECT),
            "without a document, the current one is refused with -1728",
            &ends,
        )?;
        let called = self.call("documents, none open", "documents", json!({}))?;
        Ok(self.report.check(
            called.answer["result"] == json!({"documents": [], "more": false}),
            "no open document is an empty list",
        )?)
    }

    /// Without knowing what was there before, nothing can be put back, so
    /// nothing is opened either.
    fn remember_open(&mut self) -> Outcome {
        let (numbers, _) = self.ask("the numbers before", |app| {
            app.document_numbers(read_time(), || true)
        })?;
        let (front, _) = self.ask("the front document before", |app| {
            app.current_document(read_time(), || true)
        })?;
        let (Ok(numbers), Ok(front)) = (numbers, front) else {
            return end_run("Photoshop doesn't say which documents are open");
        };
        self.report
            .note(&format!("{} documents were open before", numbers.len()))?;
        self.open_before = Some(numbers);
        self.own.remember_front(front);
        Ok(())
    }

    fn documents_folder(&self) -> PathBuf {
        self.scratch.join("documents")
    }

    pub fn documents(&mut self) -> Outcome {
        self.remember_open()?;
        write_all(&self.documents_folder())?;
        let mut failed = Vec::new();
        for written in WRITTEN {
            self.go_on()?;
            let file = format!("{}/{}", written.folder, written.name);
            let (own, mut sender) = self.own();
            match own.open(&mut sender, &file) {
                Ok(id) => self.known.push(Known {
                    id,
                    name: written.name,
                    file: Some(written),
                }),
                Err(why) => failed.push(format!("{file}: {why}")),
            }
            unless_many_failed(&failed)?;
        }
        for (name, parts, least) in [
            (UNSAVED, "", 0),
            (ARTBOARDS, "artboards", 2),
            (SLICES, "slices", 1),
        ] {
            self.go_on()?;
            let (own, mut sender) = self.own();
            match own.make(&mut sender, name) {
                Ok((id, count)) => {
                    self.known.push(Known {
                        id,
                        name,
                        file: None,
                    });
                    let expected = format!("{name} has at least {least} {parts}");
                    if count < 0 {
                        self.report
                            .not_measured(&expected, "Photoshop doesn't say how many")?;
                    } else if least > 0 {
                        let seen = count.to_string();
                        self.report.row(count >= least, &expected, &seen)?;
                    }
                }
                Err(why) => failed.push(format!("{name}: {why}")),
            }
            unless_many_failed(&failed)?;
        }
        let all = WRITTEN.len() + 3;
        self.report.row(
            failed.is_empty(),
            &format!("{all} test documents open without a dialog"),
            &format!("{} are open. {}", self.known.len(), failed.join("; ")),
        )?;
        Ok(())
    }

    /// The check's documents that the command lists, each with whether it is in
    /// front. Those of the person are counted, but their names go nowhere.
    fn list(&mut self) -> Outcome<(Vec<(Known, bool)>, Ends)> {
        let called = self.call("documents", "documents", json!({}))?;
        let Some(listed) = called.answer["result"]["documents"].as_array() else {
            return stop(format!("the documents can't be listed: {}", called.seen()));
        };
        let mut own = Vec::new();
        for known in &self.known {
            let mut found = listed.iter().filter(|one| one["id"] == known.id);
            if let (Some(one), None) = (found.next(), found.next()) {
                let right_name = one["name"].as_str() == Some(known.name);
                self.report
                    .check(right_name, &format!("{} has its own name", known.name))?;
                own.push((*known, one["front"] == true));
            }
        }
        self.report.note(&format!(
            "{} documents are listed, {} of them for this check; more: {}",
            listed.len(),
            own.len(),
            called.answer["result"]["more"]
        ))?;
        Ok((own, called.ends))
    }

    pub fn state(&mut self) -> Outcome<State> {
        self.go_on()?;
        let (own, mut sender) = self.own();
        own.state(&mut sender).or_else(|why| {
            stop(format!(
                "Photoshop doesn't tell the documents' state: {why}"
            ))
        })
    }

    pub fn exports(&mut self) -> Outcome {
        let before = self.state()?;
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
        self.report.check(
            open.len() == self.known.len(),
            "the command lists every test document once",
        )?;

        let mut same = Vec::new();
        for (document, _) in &open {
            if document.name == MULTICHANNEL {
                continue; // It has a part of its own, near the end.
            }
            for format in ["png", "jpeg"] {
                let right = self.export_one(document, format)?;
                if document.name == SAME_NAME && format == "png" {
                    same.push(right);
                }
            }
        }
        self.row_same_name(&same)?;
        let saved = self.saved.take();
        self.row(
            saved.is_some(),
            "Photoshop accepts a file URL as the place for the picture",
            &saved.unwrap_or_default(),
        )?;
        self.not_open()?;

        self.setting_comes_back()?;

        let after = self.state()?;
        for (expected, same) in before.comparisons(&after) {
            self.report.check(same, expected)?;
        }
        if before != after {
            self.report.note(&format!(
                "Test documents before: {before:?}; after: {after:?}"
            ))?;
        }
        self.report.look(format!(
            "are the pictures in {} right, also their transparency and colours?",
            self.scratch.join("home/Pictures/Alfonso").display()
        ));
        Ok(())
    }

    /// Export a document without giving a name. True for a PNG that shows the
    /// file the check wrote.
    fn export_one(&mut self, document: &Known, format: &str) -> Outcome<bool> {
        let name = document.name;
        let what = format!("export {name} as {format}");
        let input = json!({"document": document.id, "format": format});
        let called = self.call(&what, "export", input)?;
        let outcome = called.outcome();
        if ["expired", "photoshop_busy"].contains(&outcome) {
            // It would be the same for every other document.
            return end_run(format!("Photoshop doesn't answer: {}", called.seen()));
        }
        self.report.check(
            called.answer["message"].is_null() || outcome != "ok",
            &format!("{what}: no restoration warning on success"),
        )?;
        if name == SLICES {
            self.report.row(
                outcome == "export_several_files",
                &format!("{what}: a document with slices is refused"),
                &called.seen(),
            )?;
            return Ok(false);
        }
        if outcome != "ok" {
            self.report.row(
                false,
                &format!("{what}: a picture is saved"),
                &called.seen(),
            )?;
            return Ok(false);
        }
        self.report
            .check(true, &format!("{what}: a picture is saved"))?;
        if self.saved.is_none() {
            self.saved = Some(called.ends.clone());
        }
        let result = &called.answer["result"];
        let Some(file) = result["file"].as_str() else {
            self.report
                .check(false, &format!("{what}: the answer names the file"))?;
            return Ok(false);
        };
        self.report.note(&format!(
            "  {} by {} pixels, {} bytes: {file}",
            result["width"], result["height"], result["bytes"]
        ))?;
        if format == "jpeg" {
            if let Some(own) = document.file {
                let right_size = result["width"] == own.width && result["height"] == own.height;
                self.report
                    .check(right_size, &format!("{what}: the size is right"))?;
            }
            return Ok(false);
        }
        let shown = match Shown::read(Path::new(file)) {
            Ok(shown) => shown,
            Err(why) => {
                self.report.check(false, &format!("{what}: {why}"))?;
                return Ok(false);
            }
        };
        // Not judged: the person's settings decide whether a document made in
        // Photoshop has a profile, and the check's own files have none.
        let profile = if shown.has_profile { "a" } else { "no" };
        self.report
            .note(&format!("  the PNG has {profile} colour profile"))?;
        let Some(own) = document.file else {
            return Ok(false);
        };
        let right = shown.is_of(own);
        if right {
            self.report
                .check(true, &format!("{what}: size, colours and opacity match"))?;
        } else {
            self.report.row(false, &what, &shown.difference(own))?;
        }
        Ok(right)
    }

    /// Both documents with the same name must give their own picture.
    fn row_same_name(&mut self, right: &[bool]) -> Outcome {
        Ok(self.report.row(
            right == [true, true],
            "two documents with the same name give their own pictures",
            &format!(
                "{} of 2 right",
                right.iter().filter(|right| **right).count()
            ),
        )?)
    }

    /// A number that no document has, the person's included.
    fn free_number(&mut self) -> Outcome<i32> {
        let (numbers, _) = self.ask("the numbers of all documents", |app| {
            app.document_numbers(read_time(), || true)
        })?;
        match numbers {
            Ok(numbers) => Ok(numbers.into_iter().max().unwrap_or(0) + 1_000),
            Err(_) => stop("Photoshop doesn't say which documents are open"),
        }
    }

    fn not_open(&mut self) -> Outcome {
        let free = self.free_number()?;
        let input = json!({"document": free, "format": "png"});
        let called = self.call("a number that isn't open", "export", input)?;
        self.report.row(
            called.outcome() == "document_not_open"
                && matches!(&called.ends[..], [("document numbers", _)]),
            "a document that isn't in the list is refused, and Photoshop isn't asked for it",
            &called.seen(),
        )?;
        let (name, ends) = self.ask("the name of a number that isn't open", |app| {
            app.document_name(free, read_time(), || true)
        })?;
        self.row(
            name.is_err_and(|error| error.reason == Reason::NotAvailable(NOT_AVAILABLE)),
            "8800 answers for the name of a document that isn't open",
            &ends,
        )
    }

    /// For the length of one ordinary export, Photoshop has the setting that it
    /// starts with, and not the one that the check needs.
    fn setting_comes_back(&mut self) -> Outcome {
        let document = self.id_of(TRANSPARENT)?;
        let (set, _) = self.ask("dialogs for errors", |app| {
            app.set_dialogs(Dialogs::Errors, read_time(), || true)
        })?;
        if set.is_err() {
            return stop("Photoshop doesn't change its setting for dialogs");
        }
        let input = json!({"document": document, "format": "png", "name": "desk-setting"});
        let called = self.call("export with dialogs for errors", "export", input)?;
        let (after, _) = self.ask("the setting afterwards", |app| {
            app.dialogs(read_time(), || true)
        })?;
        let changes = called.ends.iter();
        let changes = changes.filter(|(request, _)| *request == "set dialogs");
        self.report.row(
            called.outcome() == "ok" && changes.count() == 2 && after == Ok(Dialogs::Errors),
            "an export turns dialogs off and puts the setting back",
            &format!("{after:?}; {}", called.seen()),
        )?;
        self.require_no_windows()
    }

    /// Export both documents that share a name, with each of them in front.
    pub fn front(&mut self) -> Outcome {
        let (before, _) = self.list()?;
        let ids = |open: &[(Known, bool)]| -> Vec<i32> {
            let mut ids: Vec<_> = open.iter().map(|(open, _)| open.id).collect();
            ids.sort_unstable();
            ids
        };
        let known = self.known.iter();
        let same: Vec<_> = known
            .filter(|known| known.name == SAME_NAME)
            .copied()
            .collect();
        if same.len() != 2 {
            return stop(format!("both documents called {SAME_NAME} must be open"));
        }
        for (wanted, which) in same.iter().zip(["first", "second"]) {
            self.go_on()?;
            let (own, mut sender) = self.own();
            own.to_front(&mut sender, wanted.id).or_else(stop)?;
            let (open, _) = self.list()?;
            let front: Vec<_> = open.iter().filter(|(_, front)| *front).collect();
            let right = matches!(front[..], [(front, _)] if front.id == wanted.id);
            self.report.row(
                right,
                &format!("the list says that the {which} {SAME_NAME} is in front"),
                if right { "it does" } else { "it doesn't" },
            )?;
            self.report.check(
                ids(&open) == ids(&before),
                "every document kept its number while another one came to the front",
            )?;
            let mut right = Vec::new();
            for document in &same {
                right.push(self.export_one(document, "png")?);
            }
            self.row_same_name(&right)?;
            let (open, _) = self.list()?;
            self.report.check(
                open.iter()
                    .all(|(one, front)| *front == (one.id == wanted.id)),
                &format!("the {which} {SAME_NAME} is still in front after both exports"),
            )?;
        }
        Ok(())
    }

    /// Requests while a script of the check keeps Photoshop busy.
    pub fn script(&mut self) -> Outcome {
        let document = self.id_of(TRANSPARENT)?;
        self.go_on()?;
        let (app, folder) = (self.app, self.documents_folder());
        let began = Instant::now();
        let busy = std::thread::spawn(move || {
            let input = DeskInput {
                folder: &folder,
                made: &[],
                about: "",
            };
            app.run_desk_script(DeskScript::Busy, input, BUSY_SCRIPT_TIME)
        });
        // Long enough for the script to begin first.
        std::thread::sleep(Duration::from_millis(500));
        let asked = self.ask_while_busy(document);
        // Also after a failure, so that the next part doesn't meet the script.
        let script = busy.join();
        asked?;
        let seen = match &script {
            Ok(Ok(answer)) => describe_end(&answer.end),
            Ok(Err(reason)) => format!("{reason:?}"),
            Err(_) => "nothing".to_owned(),
        };
        let took = began.elapsed().as_secs_f32();
        self.report.row(
            matches!(&script, Ok(Ok(answer)) if matches!(answer.end, RecordedEnd::Result(_))),
            "the script answers when it is over, after 20 s",
            &format!("{seen} at most {took:.0} s after it began"),
        )?;
        // By now Photoshop has also carried out the requests that had no answer.
        let input = json!({"document": document, "format": "png", "name": "desk-after"});
        let after = self.call("export after the script", "export", input)?;
        Ok(self.report.row(
            after.outcome() == "ok" && after.answer["message"].is_null(),
            "after the script, an export saves again",
            &after.seen(),
        )?)
    }

    fn ask_while_busy(&mut self, document: i32) -> Outcome {
        let listed = self.call("documents during a script", "documents", json!({}))?;
        self.report.row(
            listed.outcome() == "photoshop_busy",
            "during a script, the list is refused as busy",
            &listed.seen(),
        )?;
        let export = json!({"document": document, "format": "png"});
        let export = self.call("export during a script", "export", export)?;
        Ok(self.report.row(
            export.outcome() == "photoshop_busy" && export.ends.len() <= 1,
            "during a script, an export is refused as busy after one request",
            &export.seen(),
        )?)
    }

    /// Do not try another format after a cancelled or unanswered export.
    pub fn other_mode(&mut self) -> Outcome {
        let document = self.id_of(MULTICHANNEL)?;
        let folder = self.new_folder(&self.scratch, "other-mode")?;
        for (format, called) in [
            (ExportFormat::Png, "png"),
            (ExportFormat::Jpeg { quality: 80 }, "jpeg"),
        ] {
            let what = format!("{MULTICHANNEL} as {called}");
            let ends = self.export_directly(document, format, &what, &folder)?;
            let size = fs::metadata(folder.join(format.file_name())).map_or(0, |file| file.len());
            self.report.row(
                true,
                &format!("a multichannel export finishes without interruption ({called})"),
                &format!("{}; a file of {size} bytes", describe(&ends)),
            )?;
        }
        Ok(())
    }

    /// The commands never ask for a number that isn't in the list. This is about
    /// a document that is closed directly after the list was read.
    pub fn wrong_number(&mut self) -> Outcome {
        let free = self.free_number()?;
        let front = |check: &mut Self| {
            check.ask("the document in front", |app| {
                app.current_document(read_time(), || true)
            })
        };
        let (before, _) = front(self)?;
        let (_, ends) = self.ask("bring a number to the front that isn't open", |app| {
            app.set_current_document(
                free,
                RequestTime::until(Instant::now() + UNTRIED_TIME),
                || true,
            )
        })?;
        let answered = matches!(
            ends.as_slice(),
            [(_, RecordedEnd::ReplyError(NOT_AVAILABLE))]
        );
        self.row(
            answered,
            "Photoshop refuses a nonexistent document with error 8800",
            &ends,
        )?;
        if !answered {
            return end_run("Unexpected document reply. No more exports will be attempted.");
        }
        let (after, _) = front(self)?;
        self.report.check(
            before.is_ok() && before == after,
            "the same document is in front afterwards",
        )?;
        Ok(())
    }

    pub fn read_only(&mut self) -> Outcome {
        let document = self.id_of(TRANSPARENT)?;
        let folder = self.new_folder(&self.scratch, "read-only")?;
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o500))?;
        let exported = self.export_into(document, "a read-only folder", &folder);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700))?;
        exported
    }

    pub fn full_disk(&mut self) -> Outcome {
        let disk = self.scratch.join("full");
        // Filling anything but the small disk image would fill the person's disk.
        let own_disk = fs::symlink_metadata(&disk).is_ok_and(|full| {
            full.is_dir()
                && fs::metadata(&self.scratch).is_ok_and(|scratch| scratch.dev() != full.dev())
        });
        if !own_disk {
            return Ok(self.report.not_measured(
                "a full disk is noticed without a window",
                "the small disk image couldn't be made",
            )?);
        }
        let document = self.id_of(TRANSPARENT)?;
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

    /// Only the adapter, with a short time limit and a folder of the check. A
    /// command always makes its own folder.
    fn export_directly(
        &mut self,
        document: i32,
        format: ExportFormat,
        what: &str,
        folder: &Path,
    ) -> Outcome<Ends> {
        self.go_on()?;
        let (own, mut sender) = self.own();
        own.to_front(&mut sender, document).or_else(stop)?;
        let time = RequestTime::until(Instant::now() + UNTRIED_TIME);
        let (_, ends) = self.ask(&format!("export {what}"), |app| {
            app.export(document, format, folder, time, || true)
        })?;
        check_export(what, &ends)?;
        Ok(ends)
    }

    fn export_into(&mut self, document: i32, place: &str, folder: &Path) -> Outcome {
        let png = ExportFormat::Png;
        let what = format!("into {place}");
        let ends = self.export_directly(document, png, &what, folder)?;
        // An answer without an error is fine as long as there is no whole picture.
        // The command looks at the file and refuses it then.
        let whole = Shown::read(&folder.join(png.file_name())).is_ok();
        let seen = if whole {
            "a whole picture"
        } else {
            "no whole picture"
        };
        self.report.row(
            !whole,
            &format!("Photoshop answers without interruption and writes no picture to {place}"),
            &format!("{}; {seen}", describe(&ends)),
        )?;
        Ok(())
    }

    pub fn id_of(&self, name: &str) -> Outcome<i32> {
        match self.known.iter().find(|known| known.name == name) {
            Some(known) => Ok(known.id),
            None => stop(format!("{name} isn't open")),
        }
    }

    /// A step of its own: a person opens a dialog in Photoshop during it.
    pub fn dialog(&mut self) -> Outcome {
        self.require_permission()?;
        if !self.show_no_windows()? {
            return stop("Photoshop doesn't answer");
        }
        self.remember_open()?;
        write_all(&self.documents_folder())?;
        let file = format!("one/{TRANSPARENT}");
        let (own, mut sender) = self.own();
        let document = own.open(&mut sender, &file).or_else(stop)?;
        // The document's own window may need a moment.
        std::thread::sleep(Duration::from_secs(1));
        let windows = self.windows();
        // The script that started the check then asks the person for a dialog.
        fs::write(self.scratch.join("ready"), "")?;
        if !self.wait_until(|now| now > windows)? {
            return Ok(self.report.not_measured(
                "the answers while a dialog is open",
                "no dialog was opened within a minute",
            )?);
        }
        let listed = self.call("documents during a dialog", "documents", json!({}))?;
        self.report.row(
            ["ok", "photoshop_busy"].contains(&listed.outcome()),
            "during a dialog, the list is answered or refused as busy",
            &listed.seen(),
        )?;
        let export = json!({"document": document, "format": "png", "name": "desk-busy"});
        let export = self.call("export during a dialog", "export", export)?;
        self.report.row(
            export.outcome() == "photoshop_busy",
            "during a dialog, an export is refused as busy",
            &export.seen(),
        )?;
        let mut ends = listed.ends;
        ends.extend(export.ends);
        let expected = "-1713 means that Photoshop waits for the person";
        if ends.iter().any(|(_, end)| number(end).is_some()) {
            self.row(has_number(&ends, NO_USER_INTERACTION), expected, &ends)?;
        } else {
            self.report.not_measured(expected, &describe(&ends))?;
        }
        self.report.check(
            self.windows() > windows,
            "the dialog is still there afterwards",
        )?;
        fs::write(self.scratch.join("dialog-over"), "")?;
        // Nothing can be closed before the dialog is gone.
        self.wait_until(|now| now <= windows)?;
        Ok(())
    }

    /// How many windows Photoshop shows, dialogs and panels included.
    fn windows(&self) -> usize {
        u32::try_from(self.app.pid())
            .ok()
            .and_then(|pid| process_window_counts(pid).on_screen_windows)
            .unwrap_or(0)
    }

    /// Wait for a number of windows that stays for two seconds. An open menu is a
    /// window too, but a person doesn't keep one open for long.
    fn wait_until(&self, wanted: impl Fn(usize) -> bool) -> Outcome<bool> {
        let deadline = Instant::now() + DIALOG_TIME;
        let mut since = None;
        while Instant::now() < deadline {
            self.go_on()?;
            if wanted(self.windows()) {
                let since = *since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_secs(2) {
                    return Ok(true);
                }
            } else {
                since = None;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(false)
    }

    /// Remove the check's documents and Actions, put the setting for dialogs back,
    /// and say from Photoshop's own answers what is as before. If it doesn't
    /// answer, this gives up within a minute. What was sent is then still carried
    /// out once its window is closed.
    pub fn remove_everything(&mut self) -> io::Result<()> {
        let (own, mut sender) = self.own();
        let closed = own.close_all(&mut sender);
        // Last, because an error of the requests above must not open a window. Not
        // through `ask`, which ends after a Ctrl-C.
        let last = || RequestTime::until(Instant::now() + LAST_TIME);
        let dialogs = self.dialogs_before.map(|before| {
            let set = self.app.set_dialogs(before, last(), || true);
            (before, set.and_then(|()| self.app.dialogs(last(), || true)))
        });
        if let Some((before, after)) = &dialogs {
            let seen = match after {
                Ok(after) => format!("{before:?} before, {after:?} after"),
                Err(error) => format!("{before:?} before; now {:?}", error.reason),
            };
            self.report.row(
                after.as_ref() == Ok(before),
                "the setting for dialogs is what it was",
                &seen,
            )?;
        }
        let Some(closed) = closed else {
            return self
                .report
                .note("nothing was opened or loaded, so nothing is removed");
        };
        let seen = match closed.left {
            Some(Left { documents, .. }) => {
                format!("{} closed, {documents} still open", closed.closed)
            }
            None => "Photoshop doesn't answer".to_owned(),
        };
        let left = closed.left.unwrap_or(Left {
            documents: 1,
            sets: 1,
        });
        self.report.row(
            left.documents == 0,
            "every document of the check is closed without saving",
            &seen,
        )?;
        let seen = match closed.left {
            Some(Left { sets, .. }) => format!("{sets} sets called {OWN_SET}"),
            None => "Photoshop doesn't answer".to_owned(),
        };
        self.report
            .row(left.sets == 0, "no Action of the check is left", &seen)?;
        if left != Left::default() {
            self.report.add_task(format!(
                "if Photoshop shows a window, close it, and if a document whose name begins with \
                 “desk-” or the set “{OWN_SET}” in the Actions panel is still there after that, \
                 close the document without saving and delete the set."
            ));
        }
        // The files can be compared even when a dialog blocked the cleanup script.
        let changed = changed_files(&self.documents_folder());
        self.report.check(
            changed.is_empty(),
            &format!("the documents' files are unchanged {}", changed.join(", ")),
        )?;
        if closed.left.is_none() {
            return Ok(());
        }
        self.report.row(
            closed.front_restored,
            "the document that was in front is in front again",
            if closed.front_restored {
                "it is"
            } else {
                "it isn't"
            },
        )?;
        let after = self.app.document_numbers(read_time(), || true);
        if let (Some(before), Ok(after)) = (&self.open_before, &after) {
            self.report.row(
                before == after,
                "exactly the documents from before are open",
                &format!("{} before, {} after", before.len(), after.len()),
            )?;
        }
        Ok(())
    }
}

#[test]
fn interrupted_exports_never_count_as_an_answer_without_a_dialog() {
    use RecordedEnd::*;

    assert!(check_export("missing", &vec![]).unwrap_err().whole_run);
    for (end, expected) in [
        (ReplyError(8007), false),
        (ReplyError(-1713), false),
        (ReplyError(1), false),
        (SendError(8800), false),
        (Closed, false),
        (TimedOut, false),
        (Result("not a readable reply".into()), false),
        (ReplyError(8800), true),
        (ReplyError(-120), true),
        (Result("null".into()), true),
    ] {
        let mut ends = vec![("export", end)];
        let outcome = check_export("test", &ends);
        assert_eq!(outcome.is_ok(), expected, "{ends:?}");
        if let Err(stop) = outcome {
            assert!(stop.whole_run);
            assert!(stop.why.contains(&describe(&ends)));
        }
        ends.push(("export", Result("null".into())));
        assert!(check_export("repeated", &ends).unwrap_err().whole_run);
    }
}

/// Two documents that don't open mean that no more will, for example because a
/// dialog is open. Each try can take half a minute.
fn unless_many_failed(failed: &[String]) -> Outcome {
    if failed.len() > 1 {
        return end_run(format!("test documents don't open: {}", failed.join("; ")));
    }
    Ok(())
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
