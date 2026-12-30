use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cerebellum_ability::notes::{
    change_field, read_field, AddedAs, Change, ChangeResult, DeskError, ListKind, NotesDesk,
    PlanError, WriteMethod, UNNAMED_FIELD,
};
use cerebellum_macos::apple_notes::{self, Container, Folder, NotesError, NotesProcess};

use super::desk::NativeDesk;

const CHECKLIST: &str = "cereb shopping\nmilk\napples";
const SAME: &str = "cereb twins\nidentical";
const RICH: &str = "<h1>cereb formats</h1><div>😀 é left <b>bold-token</b> right</div><div>remove-this</div><div>tail</div><table><tr><td>red</td><td>blue</td></tr></table>";

const ROWS: &[&str] = &[
    "Background selection and exact selection id",
    "Field text and plaintext agree",
    "Field identifier and duplicate note texts",
    "Range then selected text in a hidden window",
    "Append, preserving checked and unchecked items",
    "Insertion inside a list adds an unchecked item",
    "Replacement in bold text after emoji",
    "Delete an exact line",
    "Mixed formatting refused before writing",
    "Table and attachment stay",
    "Picture stays",
    "Background checklist press does not tick",
    "Undo unavailable in background",
    "Saved text after ending and reopening Notes",
    "Not running: starts hidden with a window",
    "Running without a window: reopens behind the front app",
    "Caret and selection restored",
    "Nested destination and duplicate folder names",
    "Folder facts and plaintext in bulk",
    "200 kB plaintext and body",
    "Create title, folder and escaped text",
    "Unknown id replies -1728",
    "What tells a tick in English",
    "What tells a tick in German",
    "Recently Deleted in English",
    "Recently Deleted in German",
    "Deleted note by recorded id",
    "One-step range replacement advertised",
    "One-step range replacement changes text",
    "One-step range replacement preserves runs",
    "Locked note answers",
    "Shared note answers",
    "No Notes activation while watching",
    "Fixture cleanup",
];

struct Report(BTreeMap<&'static str, (&'static str, String)>);

impl Report {
    fn new() -> Self {
        Self(
            ROWS.iter()
                .map(|row| (*row, ("not measured", String::new())))
                .collect(),
        )
    }

    fn result(&mut self, row: &'static str, good: bool, detail: impl Into<String>) {
        self.0.insert(
            row,
            (
                if good { "confirmed" } else { "not confirmed" },
                detail.into(),
            ),
        );
    }

    fn print(&self) {
        println!("Result | Check | Evidence");
        for row in ROWS {
            let (result, detail) = &self.0[row];
            println!("{result} | {row} | {detail}");
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Failed {
    Notes(NotesError),
    UnsafeInventory,
    Files,
    Ui,
    Foreground,
    Stopped,
}

impl From<NotesError> for Failed {
    fn from(error: NotesError) -> Self {
        Self::Notes(error)
    }
}

impl std::fmt::Display for Failed {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Notes(error) => write!(out, "Notes returned {error:?}"),
            other => write!(out, "{other:?}"),
        }
    }
}

pub(super) fn main() -> ExitCode {
    let Some(scratch) = approved_scratch() else {
        return ExitCode::from(2);
    };
    let Ok(ui) = std::env::current_exe().map(|exe| exe.with_file_name("notes-ui")) else {
        return ExitCode::from(2);
    };
    if !ui.is_file() || !cerebellum_macos::accessibility_is_permitted() {
        println!("The signed check needs Accessibility permission and its Notes UI companion.");
        return ExitCode::from(2);
    }
    apple_notes::open_events_for_attended_check();
    let mut report = Report::new();
    let mut kit = match Kit::new(scratch, ui) {
        Ok(kit) => kit,
        Err(error) => {
            println!("Refused: {error}");
            return ExitCode::from(2);
        }
    };
    let run = kit.run(&mut report);
    let cleaned = kit.cleanup(&mut report);
    let front = kit.finish_watch(&mut report);
    report.print();
    if let Err(error) = run {
        println!("Check stopped: {error}");
    }
    if run.is_err() || !cleaned || !front {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn approved_scratch() -> Option<PathBuf> {
    if std::env::var("CK_DESK_PROBE_APPROVED").ok().as_deref() != Some("1") {
        return None;
    }
    let path = PathBuf::from(std::env::var_os("XDG_DATA_HOME")?);
    let root = Path::new("/tmp/cereb-desk");
    let check = |path: &Path| {
        fs::symlink_metadata(path).is_ok_and(|m| {
            m.is_dir()
                && m.mode() & 0o7777 == 0o700
                && m.uid() == cerebellum_macos::effective_user_id()
        })
    };
    let canonical_root = root.canonicalize().ok()?;
    let real = path.canonicalize().ok()?;
    if path == root || real.parent()? != canonical_root || !check(root) || !check(&path) {
        return None;
    }
    Some(real)
}

struct Kit {
    scratch: PathBuf,
    ui: PathBuf,
    ledger: File,
    folders: Vec<String>,
    notes: Vec<String>,
    deleted: Vec<String>,
    issued_delete: Vec<String>,
    watch: Option<Child>,
    nonce: String,
}

impl Kit {
    fn new(scratch: PathBuf, ui: PathBuf) -> Result<Self, Failed> {
        let ledger = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(scratch.join("notes-ids"))
            .map_err(|_| Failed::Files)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Failed::Files)?;
        Ok(Self {
            scratch,
            ui,
            ledger,
            folders: Vec::new(),
            notes: Vec::new(),
            deleted: Vec::new(),
            issued_delete: Vec::new(),
            watch: None,
            nonce: format!("cereb-{}-{}", std::process::id(), stamp.as_secs()),
        })
    }

    fn run(&mut self, report: &mut Report) -> Result<(), Failed> {
        if !matches!(NotesProcess::running(wait()), Err(NotesError::NotRunning)) {
            println!("Quit Notes before starting the check so it owns the windows it opens.");
            return Err(Failed::UnsafeInventory);
        }
        let mut notes = NotesProcess::running_with_window(wait())?;
        let account = inventory(&notes)?;
        let folder = self.folder(&notes, &account, &self.nonce.clone())?;
        let subname = format!("{}-nested", self.nonce);
        let nested = self.folder(&notes, &Container::Folder(folder.clone()), &subname)?;
        let same_name = self.folder(&notes, &account, &subname)?;
        let first = self.note(&notes, &nested, SAME, false)?;
        let second = self.note(&notes, &folder, SAME, false)?;
        let checklist = self.note(&notes, &folder, CHECKLIST, false)?;
        let rich = self.note(&notes, &folder, RICH, true)?;
        let single = self.note(
            &notes,
            &folder,
            &RICH.replacen("cereb formats", "cereb single", 1),
            true,
        )?;
        let large_text = format!("cereb large\n{}", "z".repeat(200_000));
        let big = self.note(&notes, &folder, &large_text, false)?;
        let escape = self.note(&notes, &folder, "cereb special\n& < > \" '", false)?;
        let trash = self.note(&notes, &folder, "cereb trash\nowned", false)?;

        let displaced = notes.folders(Some(&Container::Folder(folder.clone())), wait())?;
        report.result(
            "Nested destination and duplicate folder names",
            nested != same_name && displaced.iter().any(|f| {
                f.id == nested
                    && f.name == subname
                    && f.container == Some(Container::Folder(folder.clone()))
                    && matches!(&account, Container::Account(id) if f.account.as_ref() == Some(id))
            })
                && notes.note_container(&first, wait())? == Some(Container::Folder(nested)),
            "same folder name, different ids; note made in the nested folder",
        );

        // Only preparation may bring Notes forward. The UI companion verifies
        // the fixture's exact text before pressing the menu item.
        notes.set_selection(std::slice::from_ref(&checklist), wait())?;
        let made_checklist = self.ui("checklist", &[&notes.pid().to_string()]).is_ok();
        self.guard()?;
        notes.set_selection(std::slice::from_ref(&rich), wait())?;
        let picture_path = self.scratch.join("cereb-notes-picture.png");
        let made_picture = picture_path.to_str().is_some_and(|path| {
            self.ui("attach-picture", &[&notes.pid().to_string(), path])
                .is_ok()
        });
        self.ui("finder", &[])?;
        self.start_watch()?;
        self.guard()?;

        let started = Instant::now();
        notes.set_selection(std::slice::from_ref(&first), wait())?;
        let selected = notes.selection(wait())? == [first.clone()];
        report.result(
            "Background selection and exact selection id",
            selected,
            format!("{} ms", started.elapsed().as_millis()),
        );
        let mut desk = NativeDesk(&notes);
        let shown = desk.shown(wait());
        let plain = notes.plaintext(&first, wait())?;
        report.result(
            "Field text and plaintext agree",
            shown.as_ref().is_ok_and(|shown| {
                shown.as_ref().is_some_and(|shown| {
                    shown.field.text.trim_end_matches('\n') == plain.trim_end_matches('\n')
                })
            }),
            match &shown {
                Ok(Some(shown)) => format!(
                    "field {} UTF-16 units, ends with a break: {}; plaintext {}, {}",
                    shown.field.text.encode_utf16().count(),
                    shown.field.text.ends_with('\n'),
                    plain.encode_utf16().count(),
                    plain.ends_with('\n')
                ),
                Ok(None) => format!(
                    "no field; {}",
                    ui_answer(&self.ui, &["shape", &notes.pid().to_string()])
                        .unwrap_or_default()
                        .replace('\n', " | ")
                ),
                Err(error) => format!("{error:?}"),
            },
        );
        let field_one = read_field(&mut desk, &first);
        let field_two = read_field(&mut desk, &second);
        report.result(
            "Field identifier and duplicate note texts",
            match (&field_one, &field_two) {
                (Ok(a), Ok(b)) => a.identifier != b.identifier && a.text == b.text,
                // Nothing tells the two notes apart, so the second one is refused.
                (Ok(a), Err(DeskError::FieldNotFound)) => a.identifier == UNNAMED_FIELD,
                _ => false,
            },
            format!(
                "same title and plaintext in two fixture folders; {:?} {:?}",
                field_one.as_ref().err(),
                field_two.as_ref().err()
            ),
        );

        self.guard()?;
        let attachments_before = attachments(&mut desk, &rich);
        let before = desk.position(wait()).ok().flatten();
        let changed = edit(
            &mut desk,
            &rich,
            "bold-token",
            "bold-updated",
            WriteMethod::SelectedText,
        );
        let after = desk.position(wait()).ok().flatten();
        let bold_preserved = field_styles(&mut desk, &rich, "bold-updated").is_some_and(|s| {
            s.iter()
                .any(|(_, value)| value.to_ascii_lowercase().contains("bold"))
        });
        report.result(
            "Replacement in bold text after emoji",
            done(&changed) && bold_preserved,
            format!("UTF-16 range and bold run read back; {changed:?}"),
        );
        report.result(
            "Caret and selection restored",
            notes.selection(wait())? == [first.clone()]
                && before.zip(after).is_some_and(|(a, b)| {
                    a.identifier == b.identifier && a.caret.is_some() && a.caret == b.caret
                }),
            "previous note id and range",
        );
        let mixed = edit(
            &mut desk,
            &rich,
            "left bold-updated",
            "mixed",
            WriteMethod::SelectedText,
        );
        report.result(
            "Mixed formatting refused before writing",
            mixed == Err(DeskError::Change(PlanError::MixedFormatting)),
            format!("plain and bold in one match; {mixed:?}"),
        );
        report.result(
            "Delete an exact line",
            done(&edit(
                &mut desk,
                &rich,
                "remove-this\n",
                "",
                WriteMethod::SelectedText,
            )),
            "one deletion",
        );

        self.guard()?;
        if made_checklist {
            let checked = list_count(&mut desk, &checklist, true);
            let previous = notes.selection(wait())?;
            notes.set_selection(std::slice::from_ref(&checklist), wait())?;
            let pressed = self
                .ui("tick-background", &[&notes.pid().to_string()])
                .is_ok();
            notes.set_selection(&previous, wait())?;
            let unchanged_ticks = list_count(&mut desk, &checklist, true);
            report.result(
                "Background checklist press does not tick",
                pressed && checked != 0 && checked == unchanged_ticks,
                "tick count before and after the background press",
            );
            let added = change_field(
                &mut desk,
                &checklist,
                Change::Append("bread"),
                WriteMethod::SelectedText,
                || true,
            );
            report.result(
                "Append, preserving checked and unchecked items",
                added == Ok(ChangeResult::Done(AddedAs::UncheckedItem))
                    && list_count(&mut desk, &checklist, true) == checked,
                format!("old ticks remain; new item is unchecked; {added:?}"),
            );
            let inserted = edit(
                &mut desk,
                &checklist,
                "apples",
                "apples\npears",
                WriteMethod::SelectedText,
            );
            report.result(
                "Insertion inside a list adds an unchecked item",
                inserted == Ok(ChangeResult::Done(AddedAs::UncheckedItem)),
                format!("list runs and text read back; {inserted:?}"),
            );
        }

        self.guard()?;
        self.measure_single(&notes, &single, report)?;
        self.measure_events(&notes, &folder, &big, &large_text, &escape, report)?;
        let hidden = self.ui("hide", &[&notes.pid().to_string()]).is_ok();
        let hidden_edit = edit(
            &mut desk,
            &rich,
            "tail",
            "saved in background",
            WriteMethod::SelectedText,
        );
        report.result(
            "Range then selected text in a hidden window",
            hidden && done(&hidden_edit),
            format!("hidden {hidden}; {hidden_edit:?}"),
        );
        let attachments_after = attachments(&mut desk, &rich);
        report.result(
            "Table and attachment stay",
            done(&changed)
                && done(&hidden_edit)
                && attachments_before.as_ref().is_some_and(|a| {
                    a.iter()
                        .any(|a| a.cells.as_ref().is_some_and(|rows| !rows.is_empty()))
                })
                && attachments_before == attachments_after,
            "table cells and attachment readings before and after",
        );
        report.result(
            "Picture stays",
            made_picture
                && done(&changed)
                && done(&hidden_edit)
                && attachments_before.as_ref().is_some_and(|attachments| {
                    attachments.iter().any(|a| {
                        a.kind == "AXImage" || a.kind.to_ascii_lowercase().contains("image")
                    })
                })
                && attachments_before == attachments_after,
            "an image attachment is present on both field reads",
        );
        report.result(
            "Undo unavailable in background",
            self.ui("undo-disabled", &[&notes.pid().to_string()])
                .is_ok(),
            "Undo menu state; never pressed",
        );

        self.guard()?;
        self.delete(&notes, &trash)?;
        let (answered, detail) = deleted_answers(&notes, &trash);
        report.result("Deleted note by recorded id", answered, detail);
        measure_items(
            &self.ui,
            &notes,
            &checklist,
            "What tells a tick in English",
            report,
        )?;
        measure_deleted_ui(&self.ui, notes.pid(), "en", report);
        self.guard()?;
        let closed = self
            .ui("close-windows", &[&notes.pid().to_string()])
            .is_ok();
        let absent = closed && !notes.has_window(wait())?;
        notes = NotesProcess::running_with_window(wait())?;
        report.result(
            "Running without a window: reopens behind the front app",
            absent && notes.has_window(wait())?,
            "window count before and after reopening",
        );
        wait_for_exit(&notes)?;
        let not_running = matches!(NotesProcess::running(wait()), Err(NotesError::NotRunning));
        notes = NotesProcess::running_with_window(wait())?;
        report.result(
            "Not running: starts hidden with a window",
            not_running
                && notes.has_window(wait())?
                && cerebellum_macos::application_is_hidden(notes.pid()) == Some(true),
            "hidden launch after a confirmed exit",
        );
        let saved = notes
            .plaintext(&rich, wait())
            .is_ok_and(|text| text.contains("saved in background"));
        report.result(
            "Saved text after ending and reopening Notes",
            saved,
            "read by the same Apple Events id",
        );

        self.guard()?;
        wait_for_exit(&notes)?;
        notes = NotesProcess::start_in_german_for_probe(wait())?;
        measure_items(
            &self.ui,
            &notes,
            &checklist,
            "What tells a tick in German",
            report,
        )?;
        measure_deleted_ui(&self.ui, notes.pid(), "de", report);
        self.guard()
    }
}

impl Kit {
    fn folder(
        &mut self,
        notes: &NotesProcess,
        parent: &Container,
        name: &str,
    ) -> Result<String, Failed> {
        self.guard()?;
        let id = notes.make_fixture_folder(parent, name, wait())?;
        self.folders.push(id.clone());
        self.record("folder", &id)?;
        Ok(id)
    }

    fn note(
        &mut self,
        notes: &NotesProcess,
        folder: &str,
        text: &str,
        rich: bool,
    ) -> Result<String, Failed> {
        self.guard()?;
        let id = if rich {
            notes.make_rich_fixture(folder, text, wait())?
        } else {
            notes.make_note(folder, text, wait())?
        };
        self.notes.push(id.clone());
        self.record("note", &id)?;
        Ok(id)
    }

    fn record(&mut self, kind: &str, id: &str) -> Result<(), Failed> {
        if id.contains(['\n', '\r', '\t']) {
            return Err(Failed::UnsafeInventory);
        }
        writeln!(self.ledger, "{kind}\t{id}")
            .and_then(|_| self.ledger.sync_data())
            .map_err(|_| Failed::Files)
    }

    fn delete(&mut self, notes: &NotesProcess, id: &str) -> Result<(), Failed> {
        self.issued_delete.push(id.to_owned());
        self.record("delete-issued", id)?;
        notes.delete_note(id, wait())?;
        self.deleted.push(id.to_owned());
        self.record("deleted", id)
    }

    fn measure_single(
        &self,
        notes: &NotesProcess,
        id: &str,
        report: &mut Report,
    ) -> Result<(), Failed> {
        let previous = notes.selection(wait())?;
        notes.set_selection(&[id.to_owned()], wait())?;
        let mut desk = NativeDesk(notes);
        let field = await_fixture(&mut desk, id, "bold-token");
        let advertised = field.as_ref().is_some_and(|shown| {
            notes
                .range_replacement_advertised(&shown.element, wait())
                .unwrap_or(false)
        });
        report.result(
            "One-step range replacement advertised",
            advertised,
            "AXReplaceRangeWithText",
        );
        if field.is_some() {
            let before = notes.plaintext(id, wait())?;
            let bold_before = field_styles(&mut desk, id, "bold-token");
            let outcome = edit(
                &mut desk,
                id,
                "bold-token",
                "one-step",
                WriteMethod::ReplaceRange,
            );
            let exact = notes
                .plaintext(id, wait())
                .is_ok_and(|text| text == before.replace("bold-token", "one-step"));
            report.result(
                "One-step range replacement changes text",
                exact,
                "one call; no selected-text fallback",
            );
            let bold_after = field_styles(&mut desk, id, "one-step");
            report.result(
                "One-step range replacement preserves runs",
                done(&outcome) && bold_before.is_some() && bold_before == bold_after,
                format!("all outside runs plus the replacement font; {outcome:?}"),
            );
        }
        notes.set_selection(&previous, wait())?;
        Ok(())
    }

    fn measure_events(
        &self,
        notes: &NotesProcess,
        folder: &str,
        big: &str,
        large_text: &str,
        escape: &str,
        report: &mut Report,
    ) -> Result<(), Failed> {
        let started = Instant::now();
        let flags = notes.note_flags(Some(folder), wait());
        let facts = notes.unlocked_facts(folder, wait());
        let texts = notes.unlocked_plaintexts(folder, wait());
        let bulk_ms = started.elapsed().as_millis();
        let bulk = flags
            .as_ref()
            .ok()
            .zip(facts.as_ref().ok())
            .zip(texts.as_ref().ok());
        report.result(
            "Folder facts and plaintext in bulk",
            bulk.is_some_and(|((flags, facts), texts)| {
                flags.len() == facts.len()
                    && flags.len() == texts.len()
                    && texts
                        .iter()
                        .any(|(id, text)| id == big && text.trim_end_matches('\n') == large_text)
            }),
            format!("{} ms for flags, facts and text", bulk_ms),
        );
        report.result(
            "Create title, folder and escaped text",
            facts.is_ok_and(|facts| {
                facts
                    .iter()
                    .any(|fact| fact.id == escape && fact.name == "cereb special")
            }) && notes.note_container(escape, wait())?
                == Some(Container::Folder(folder.to_owned()))
                && notes.plaintext(escape, wait())?.trim_end_matches('\n')
                    == "cereb special\n& < > \" '",
            "creation only; no body rewrite",
        );
        let started = Instant::now();
        let large_plain = notes
            .plaintext(big, wait())
            .is_ok_and(|text| text.trim_end_matches('\n') == large_text);
        let plain_ms = started.elapsed().as_millis();
        let started = Instant::now();
        let large_body = notes
            .body_for_probe(big, wait())
            .is_ok_and(|body| body.len() >= 200_000);
        report.result(
            "200 kB plaintext and body",
            large_plain && large_body,
            format!(
                "plaintext {plain_ms} ms; body {} ms",
                started.elapsed().as_millis()
            ),
        );
        report.result(
            "Unknown id replies -1728",
            notes.note_container("cereb-unknown", wait()) == Err(NotesError::Reply(-1728)),
            "asked the container, not the content",
        );
        Ok(())
    }

    fn ui(&self, action: &str, args: &[&str]) -> Result<(), Failed> {
        let status = Command::new(&self.ui)
            .arg(action)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| Failed::Ui)?;
        status.success().then_some(()).ok_or(Failed::Ui)
    }

    fn start_watch(&mut self) -> Result<(), Failed> {
        let ready = self.scratch.join("watch-ready");
        let front = self.scratch.join("notes-front");
        let child = Command::new(&self.ui)
            .arg("watch")
            .arg(&ready)
            .arg(front)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Failed::Ui)?;
        self.watch = Some(child);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if ready.exists() {
            self.guard()
        } else {
            Err(Failed::Ui)
        }
    }

    fn guard(&mut self) -> Result<(), Failed> {
        if self.scratch.join("stop").exists() {
            return Err(Failed::Stopped);
        }
        if self.scratch.join("notes-front").exists() {
            return Err(Failed::Foreground);
        }
        if let Some(watch) = &mut self.watch {
            if watch.try_wait().map_err(|_| Failed::Ui)?.is_some() {
                return Err(Failed::Ui);
            }
        }
        Ok(())
    }

    fn finish_watch(&mut self, report: &mut Report) -> bool {
        let watched = self.watch.is_some() && self.scratch.join("watch-ready").exists();
        let healthy = self
            .watch
            .as_mut()
            .is_some_and(|watch| watch.try_wait().is_ok_and(|exit| exit.is_none()));
        if let Some(mut watch) = self.watch.take() {
            let _ = watch.kill();
            let _ = watch.wait();
        }
        let clean = !self.scratch.join("notes-front").exists();
        if watched {
            report.result(
                "No Notes activation while watching",
                healthy && clean,
                "AppKit activation notifications and a 20 ms front-app sample",
            );
        }
        watched && healthy && clean
    }

    fn cleanup(&mut self, report: &mut Report) -> bool {
        if self.folders.is_empty() && self.notes.is_empty() {
            return true;
        }
        let Ok(notes) = NotesProcess::running(wait()) else {
            report.result(
                "Fixture cleanup",
                false,
                "Notes is not answering; keep the id ledger",
            );
            return false;
        };
        let mut live_removed = true;
        let mut kept = Vec::new();
        for id in self.notes.clone() {
            if !self.issued_delete.contains(&id) {
                if let Err(error) = self.delete(&notes, &id) {
                    live_removed = false;
                    kept.push(format!("note {error}"));
                }
            }
        }
        for folder in self.folders.iter().rev() {
            // A folder name is not ownership. Even an owned folder must be
            // left alone if a note or folder was put in it during the run.
            let empty = notes
                .note_flags(Some(folder), wait())
                .is_ok_and(|notes| notes.is_empty())
                && notes
                    .folders(Some(&Container::Folder(folder.clone())), wait())
                    .is_ok_and(|rows| rows.is_empty());
            let deleted = if empty {
                notes.delete_fixture_folder(folder, wait())
            } else {
                Err(NotesError::Unavailable)
            };
            if let Err(error) = deleted {
                live_removed = false;
                kept.push(format!("folder, empty {empty}: {error:?}"));
            }
        }
        let mut left = 0;
        for id in &self.deleted {
            // The first delete was answered. This is a separate purge request
            // for just this recorded id, never a request to empty the trash.
            let _ = notes.delete_note(id, wait());
            if !matches!(
                notes.password_protected(id, wait()),
                Err(NotesError::Reply(-1728))
            ) {
                left += 1;
            }
        }
        report.result(
            "Fixture cleanup",
            live_removed,
            format!("left in Recently Deleted: {left} notes; {kept:?}"),
        );
        live_removed
    }
}

fn wait() -> Instant {
    Instant::now() + Duration::from_secs(8)
}

fn trash_name(folder: &Folder) -> bool {
    matches!(
        folder.name.as_str(),
        "Recently Deleted" | "Zuletzt gelöscht"
    )
}

fn inventory(notes: &NotesProcess) -> Result<Container, Failed> {
    let mut accounts = notes.accounts(wait())?;
    if accounts.len() != 1 {
        return Err(Failed::UnsafeInventory);
    }
    let account = accounts.pop().ok_or(Failed::UnsafeInventory)?;
    if !matches!(account.name.as_str(), "On My Mac" | "Auf meinem Mac") {
        return Err(Failed::UnsafeInventory);
    }
    let account = Container::Account(account.id);
    let mut folders = notes.folders(Some(&account), wait())?;
    let mut seen = HashSet::new();
    let mut trash_ids = HashSet::new();
    while let Some(folder) = folders.pop() {
        if !seen.insert(folder.id.clone()) {
            continue;
        }
        if seen.len() > 1024 {
            return Err(Failed::UnsafeInventory);
        }
        for flag in notes.note_flags(Some(&folder.id), wait())? {
            // A live folder can have the same localized name. Require the
            // deleted-note behavior as well before excluding an id.
            if !trash_name(&folder)
                || !matches!(
                    notes.note_container(&flag.id, wait()),
                    Ok(None) | Err(NotesError::Reply(-1728))
                )
            {
                return Err(Failed::UnsafeInventory);
            }
            trash_ids.insert(flag.id);
        }
        folders.extend(notes.folders(Some(&Container::Folder(folder.id)), wait())?);
    }
    if notes
        .note_flags(None, wait())?
        .iter()
        .any(|note| !trash_ids.contains(&note.id))
    {
        return Err(Failed::UnsafeInventory);
    }
    if !trash_ids.is_empty() {
        println!(
            "Existing Recently Deleted notes: {} (left alone)",
            trash_ids.len()
        );
    }
    Ok(account)
}

fn done(result: &Result<ChangeResult, DeskError>) -> bool {
    matches!(result, Ok(ChangeResult::Done(_)))
}

fn edit(
    desk: &mut NativeDesk<'_>,
    id: &str,
    old: &str,
    new: &str,
    method: WriteMethod,
) -> Result<ChangeResult, DeskError> {
    change_field(desk, id, Change::Replace { old, new }, method, || true)
}

fn field_styles(
    desk: &mut NativeDesk<'_>,
    id: &str,
    needle: &str,
) -> Option<Vec<(String, String)>> {
    let field = read_field(desk, id).ok()?;
    let byte = field.text.find(needle)?;
    let at = field.text[..byte].encode_utf16().count();
    let run = field
        .runs
        .into_iter()
        .find(|r| r.range.start <= at && at < r.range.start + r.range.len)?;
    Some(run.format.appearance)
}

fn attachments(
    desk: &mut NativeDesk<'_>,
    id: &str,
) -> Option<Vec<cerebellum_ability::notes::Attachment>> {
    Some(
        read_field(desk, id)
            .ok()?
            .runs
            .into_iter()
            .filter_map(|run| run.format.attachment)
            .collect(),
    )
}

fn list_count(desk: &mut NativeDesk<'_>, id: &str, checked: bool) -> usize {
    read_field(desk, id).map_or(0, |field| {
        field
            .runs
            .iter()
            .filter(|r| {
                r.format.list.as_ref().is_some_and(|item| {
                    item.kind == ListKind::Checklist && item.checked == Some(checked)
                })
            })
            .count()
    })
}

fn await_fixture(
    desk: &mut NativeDesk<'_>,
    id: &str,
    marker: &str,
) -> Option<cerebellum_ability::notes::Shown<apple_notes::FieldElement>> {
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        if desk.selection(deadline).ok()? == [id] {
            if let Some(shown) = desk.shown(deadline).ok()? {
                if shown.field.text.contains(marker) {
                    return Some(shown);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

fn wait_for_exit(notes: &NotesProcess) -> Result<(), Failed> {
    let request = notes.quit_for_probe(wait());
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if matches!(NotesProcess::running(deadline), Err(NotesError::NotRunning)) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    request?;
    Err(Failed::Ui)
}

fn ui_answer(ui: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new(ui).args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
}

/// Print how Notes describes the items of the checklist, one of them ticked.
fn measure_items(
    ui: &Path,
    notes: &NotesProcess,
    checklist: &str,
    row: &'static str,
    report: &mut Report,
) -> Result<(), Failed> {
    let previous = notes.selection(wait())?;
    notes.set_selection(&[checklist.to_owned()], wait())?;
    let detail = ui_answer(ui, &["items", &notes.pid().to_string()]);
    notes.set_selection(&previous, wait())?;
    report.result(
        row,
        detail.is_some(),
        detail.unwrap_or_else(|| "no items found".into()),
    );
    Ok(())
}

fn measure_deleted_ui(ui: &Path, pid: u32, language: &str, report: &mut Report) {
    let row = if language == "de" {
        "Recently Deleted in German"
    } else {
        "Recently Deleted in English"
    };
    let detail = ui_answer(ui, &["trash-row", &pid.to_string(), language]);
    report.result(
        row,
        detail.is_some(),
        detail.unwrap_or_else(|| "localized row not found".into()),
    );
}

fn deleted_answers(notes: &NotesProcess, id: &str) -> (bool, String) {
    fn answer<T>(result: Result<T, NotesError>, yes: impl FnOnce(T) -> String) -> (bool, String) {
        match result {
            Ok(value) => (true, yes(value)),
            Err(error) => (matches!(error, NotesError::Reply(_)), format!("{error:?}")),
        }
    }
    let (a, container) = answer(notes.note_container(id, wait()), |value| {
        if value.is_some() {
            "present"
        } else {
            "missing"
        }
        .into()
    });
    let (b, protected) = answer(notes.password_protected(id, wait()), |value| {
        value.to_string()
    });
    let (c, text) = answer(notes.plaintext(id, wait()), |value| {
        format!("{} bytes", value.len())
    });
    (
        a && b && c,
        format!("container {container}; password protected {protected}; plaintext {text}"),
    )
}
