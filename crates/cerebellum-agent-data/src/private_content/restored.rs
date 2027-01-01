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
pub fn take_over(data: &Path, earlier: Option<&Path>, now: u64) -> io::Result<()> {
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
