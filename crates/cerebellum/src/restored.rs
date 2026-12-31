//! The first start after the person brought data back from a backup.
//!
//! `ck restore` puts the folders of the backup in place and leaves `restored.json` in
//! the data folder. It names what came back, and the folder in which the earlier data
//! stands until an undo. `ck` takes the deleted file as the word that this part is
//! done, and undoes it if that takes more than five minutes. So whatever has to wait
//! for others longer than that is written down here in a file of our own.

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::{causes::Code, journal::call_records::CallRecords};

const NOTE: &str = "restored.json";
/// Far more than the note of one module can hold.
const MAX_NOTE_BYTES: u64 = 1024 * 1024;
/// The backup's entry with everything that a person allowed or refused.
const PERMISSIONS: &str = "cerebellum/audit-journal";

/// A restore never exchanges the active calls directory. Refuse rather than
/// letting a restore exchange the only copy when startup could not move it.
pub(crate) fn here(calls: &CallRecords) -> Value {
    if calls.file_unavailable() {
        json!({"here_now": [], "refused": {"code": Code::RecordsNotMoved.cause().code}})
    } else {
        json!({"here_now": []})
    }
}

#[derive(Deserialize)]
struct Note {
    undo: Option<PathBuf>,
    entries: Option<Vec<Entry>>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
}

impl Note {
    fn read(file: File) -> io::Result<Self> {
        let mut text = Vec::new();
        file.take(MAX_NOTE_BYTES).read_to_end(&mut text)?;
        Ok(serde_json::from_slice(&text)?)
    }

    /// The folder with what was here before. An error if that isn't known.
    fn earlier(&self) -> io::Result<&Path> {
        self.undo
            .as_deref()
            .filter(|undo| undo.is_absolute() && undo.is_dir())
            .ok_or_else(|| io::Error::other("no folder with the earlier data"))
    }

    /// A note that doesn't list what came back can mean the permissions, too.
    fn brought_permissions(&self) -> bool {
        self.entries
            .as_ref()
            .is_none_or(|entries| entries.iter().any(|entry| entry.id == PERMISSIONS))
    }
}

/// Call this at the start, before any of the data is opened. `data` is this module's
/// data folder. An error leaves the note where it is, so the next start tries again.
pub(crate) fn take_over(data: &Path, now: u64) -> io::Result<()> {
    let path = data.join(NOTE);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    // A restore can put back data older than the last complete list of Mail limits.
    let mark = data.join(crate::ability_grants::mail_limit::MailListMark::FILE);
    match fs::remove_file(mark) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let note = Note::read(file);
    let earlier = note.as_ref().ok().map(Note::earlier).transpose();
    let earlier = earlier.ok().flatten();
    crate::private_content::take_over_restored(data, earlier, now)?;
    if note.as_ref().map_or(true, Note::brought_permissions) {
        if let Some(earlier) = earlier {
            let journal = Path::new("journal");
            crate::agent_grants::take_over_restored(&data.join(journal), &earlier.join(journal))?;
        }
        crate::fleet_permissions::note_restore(data)?;
    }
    fs::remove_file(path)
}

/// Whether the service's note is still there, because an earlier step failed. If that
/// can't be said, it counts as there.
pub(crate) fn waits(data: &Path) -> bool {
    data.join(NOTE).try_exists().unwrap_or(true)
}

#[cfg(test)]
mod mail_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use cortexkit_test_support::ScratchDir;
    use serde_json::json;

    fn pauses_after(note: &str) -> bool {
        let scratch = ScratchDir::new("restored-note");
        fs::write(scratch.path().join(NOTE), note).unwrap();
        take_over(scratch.path(), 1_800_000_000_000).unwrap();
        assert!(!waits(scratch.path()));
        crate::fleet_permissions::restore_noted(scratch.path())
    }

    /// Everything that the shared permissions need stands in a file of ours, because
    /// Connected Devices can stay silent for longer than `ck` waits.
    #[test]
    fn the_note_is_gone_at_once_and_only_restored_permissions_pause() {
        let of = |entries: &[&str]| {
            let entries: Vec<_> = entries.iter().map(|id| json!({"id": id})).collect();
            json!({"entries": entries}).to_string()
        };
        assert!(pauses_after(&of(&[
            "cerebellum/private-content-marks",
            PERMISSIONS
        ])));
        assert!(!pauses_after(&of(&["cerebellum/private-content-marks"])));
        for unknown in ["{}", "{", r#"{"entries": 7}"#] {
            assert!(pauses_after(unknown), "{unknown}");
        }
    }

    #[test]
    fn an_ordinary_start_writes_nothing() {
        let scratch = ScratchDir::new("restored-note");
        take_over(scratch.path(), 1_800_000_000_000).unwrap();
        assert!(!crate::fleet_permissions::restore_noted(scratch.path()));
        assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
    }
}
