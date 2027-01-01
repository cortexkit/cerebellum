mod tests {
    use super::super::PrivateContent;
    use cerebellum_agent_data::for_tests::{
        write_restore_marker as write_marker, write_restore_marks, MARKER_NAME,
    };
    use cerebellum_core::file_replace::write_atomically;
    use std::path::Path;
    const FOLDER: &str = "private-content";
    use super::super::FILE_NAME;
    const RETENTION_MS: u64 = 24 * 60 * 60 * 1000;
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
            write_restore_marks(folder, session, NOW - DAY * 30);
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
