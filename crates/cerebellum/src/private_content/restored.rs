//! The notes of this computer and those of a restored backup, put together.
//!
//! Quick sessions that were made on this computer stay beside the restored chats. If one
//! of them has read private content, only the notes that were here before say so.

use std::io;
use std::path::Path;

use super::{
    format, load, read_marker, write_atomically, write_marker, Document, FILE_NAME, MARKER_NAME,
};
use super::{DurableFormat, FormatFloor, MAX_BYTES, PRIVATE_CONTENT_FORMAT, RETENTION_MS};

const FOLDER: &str = "private-content";

/// `data` is this module's data folder with the restored notes in it, `earlier` the
/// folder with what was there before, `None` if nobody knows it. Called before the notes
/// are opened.
pub(crate) fn take_over(data: &Path, earlier: Option<&Path>, now: u64) -> io::Result<()> {
    let folder = data.join(FOLDER);
    // Until when every chat counted because the last stop wasn't clean.
    let until = earlier.map_or(0, |earlier| {
        read_marker(&earlier.join(FOLDER).join(MARKER_NAME), now)
    });
    let earlier = earlier
        .ok_or_else(|| io::Error::other("the earlier notes are unknown"))
        .and_then(|earlier| load(&earlier.join(FOLDER).join(FILE_NAME)));
    let merged = earlier.and_then(|earlier| match earlier {
        Some(earlier) => add(&folder, &earlier),
        // There were no notes on this computer.
        None => Ok(()),
    });
    // If nobody knows what the earlier notes said, every chat counts for a day as one
    // that has read private content, as after a crash.
    let until = match merged {
        Ok(()) => until,
        Err(_) => until.max(now.saturating_add(RETENTION_MS)),
    };
    if until <= now {
        return Ok(());
    }
    let marker = folder.join(MARKER_NAME);
    write_marker(&marker, now, until.max(read_marker(&marker, now)), false)
}

fn add(folder: &Path, earlier: &Document) -> io::Result<()> {
    let path = folder.join(FILE_NAME);
    let mut document = load(&path)?.unwrap_or_else(Document::empty);
    document.merge(earlier);
    if !document.sessions.is_empty() {
        document.version = document.version.max(format::EXACT_SESSION_VERSION);
    }
    let bytes = format::write_document(&document)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("private-content marks exceed size limit"));
    }
    let floor = folder.join(cerebellum_core::format_floor::FORMAT_FLOOR_FILE);
    let format = DurableFormat::new(PRIVATE_CONTENT_FORMAT.name, document.version);
    FormatFloor::at(floor)
        .raise(format)
        .map_err(io::Error::other)?;
    write_atomically(&path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::super::{PrivateContent, Retention, Source};
    use super::*;
    use crate::restored::take_over;
    use cortexkit_test_support::ScratchDir;
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;

    const NOTE: &str = "restored.json";
    const NOW: u64 = 1_800_000_000_000;
    const DAY: u64 = RETENTION_MS;

    struct Computer {
        scratch: ScratchDir,
    }

    impl Computer {
        /// The backup's notes are in place, and what was here before is set aside.
        fn restored() -> Self {
            let scratch = ScratchDir::new("private-content-restored");
            let computer = Self { scratch };
            computer.notes(&computer.data(), "from-the-backup");
            computer.notes(&computer.undo(), "made-here");
            computer.leave_note(json!({"undo": computer.undo()}));
            computer
        }

        fn data(&self) -> PathBuf {
            self.scratch.path().join("data")
        }

        fn undo(&self) -> PathBuf {
            self.scratch.path().join("undo")
        }

        fn notes(&self, folder: &Path, session: &str) {
            let mut document = Document::empty();
            let mark = super::super::Mark::new(NOW - DAY * 30, None);
            document
                .marks_mut(Retention::Head)
                .entry(session.into())
                .or_default()
                .insert(Source::PersonBrowser, mark);
            let bytes = format::write_document(&document).unwrap();
            write_atomically(&folder.join(FOLDER).join(FILE_NAME), &bytes).unwrap();
        }

        fn leave_note(&self, note: serde_json::Value) {
            write_atomically(&self.data().join(NOTE), note.to_string().as_bytes()).unwrap();
        }

        /// Whether each of these chats counts as one that has read private content.
        fn marked<const N: usize>(&self, sessions: [&str; N]) -> [bool; N] {
            let path = self.data().join(FOLDER).join(FILE_NAME);
            let notes = PrivateContent::open_at(path, NOW);
            sessions.map(|session| notes.answer(&[session], NOW)["private_content"] == true)
        }

        fn has_note(&self) -> bool {
            self.data().join(NOTE).exists()
        }
    }

    #[test]
    fn a_chat_made_here_keeps_its_note_beside_the_restored_ones() {
        let computer = Computer::restored();
        take_over(&computer.data(), NOW).unwrap();
        assert!(!computer.has_note());
        let asked = ["made-here", "from-the-backup", "another"];
        assert_eq!(computer.marked(asked), [true, true, false]);
        // Only read, never changed: an undo puts it back.
        assert!(computer.undo().join(FOLDER).join(FILE_NAME).exists());
    }

    #[test]
    fn a_computer_without_earlier_notes_takes_those_of_the_backup() {
        let computer = Computer::restored();
        fs::remove_dir_all(computer.undo().join(FOLDER)).unwrap();
        take_over(&computer.data(), NOW).unwrap();
        assert!(!computer.has_note());
        let asked = ["made-here", "from-the-backup"];
        assert_eq!(computer.marked(asked), [false, true]);
    }

    #[test]
    fn unknown_earlier_notes_make_every_chat_count_for_a_day() {
        type Damage = fn(&Computer);
        let unknown: [(&str, Damage); 5] = [
            ("no folder named", |computer| computer.leave_note(json!({}))),
            ("a relative folder", |computer| {
                computer.leave_note(json!({"undo": "undo"}))
            }),
            ("a folder that is gone", |computer| {
                fs::remove_dir_all(computer.undo()).unwrap()
            }),
            ("damaged notes", |computer| {
                fs::write(computer.undo().join(FOLDER).join(FILE_NAME), "{").unwrap()
            }),
            ("a damaged note of the restore", |computer| {
                fs::write(computer.data().join(NOTE), "{").unwrap()
            }),
        ];
        for (name, damage) in unknown {
            let computer = Computer::restored();
            damage(&computer);
            take_over(&computer.data(), NOW).unwrap();
            assert!(!computer.has_note(), "{name}");
            assert_eq!(computer.marked(["another"]), [true], "{name}");
        }
    }

    /// After an unclean stop, notes may be missing in the file. Only the marker says so.
    #[test]
    fn the_marker_of_an_unclean_stop_before_the_restore_goes_on_counting() {
        let computer = Computer::restored();
        let marker = |folder: PathBuf| folder.join(FOLDER).join(MARKER_NAME);
        write_marker(&marker(computer.undo()), NOW - 1, NOW - 1 + DAY, false).unwrap();
        take_over(&computer.data(), NOW).unwrap();
        assert!(!computer.has_note());
        assert_eq!(computer.marked(["another"]), [true]);

        // One whose time is over says nothing.
        let computer = Computer::restored();
        write_marker(&marker(computer.undo()), 0, 1, true).unwrap();
        take_over(&computer.data(), NOW).unwrap();
        assert_eq!(computer.marked(["another"]), [false]);
    }

    /// The service's note is still there when the data couldn't be put together. The
    /// notes that are opened then lack those of this computer.
    #[test]
    fn a_restore_that_isnt_finished_makes_every_chat_count() {
        let computer = Computer::restored();
        assert_eq!(computer.marked(["another"]), [true]);
    }

    #[test]
    fn an_ordinary_start_changes_nothing() {
        let computer = Computer::restored();
        fs::remove_file(computer.data().join(NOTE)).unwrap();
        take_over(&computer.data(), NOW).unwrap();
        let asked = ["made-here", "from-the-backup"];
        assert_eq!(computer.marked(asked), [false, true]);
    }
}
