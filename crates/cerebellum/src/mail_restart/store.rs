//! What has to outlive the module: that a closed Mail has to be opened again,
//! and when Mail was last asked to quit.

use std::{io, path::PathBuf};

use cerebellum_core::format_floor::{DurableFormat, FormatFloor};
use serde::{Deserialize, Serialize};

use super::Process;

pub(crate) const FORMAT: DurableFormat = DurableFormat::new("mail-restart", 1);
pub(crate) const FILE: &str = "mail-restart.json";

/// Mail was asked to quit, or is about to be, and has to be opened again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Duty {
    pub(super) process: Process,
    pub(super) asked_at_ms: u64,
    /// Written right after Mail got the event. If it is missing, the module stopped
    /// around that moment, and Mail may never have been asked.
    #[serde(default)]
    pub(super) event_sent: bool,
}

impl Duty {
    /// Whether both come from the same event.
    pub(super) fn is(&self, other: &Self) -> bool {
        (&self.process, self.asked_at_ms) == (&other.process, other.asked_at_ms)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Document {
    version: u64,
    pub(super) open_again: Option<Duty>,
    /// Of the last restart, whatever became of it.
    pub(super) asked_at_ms: Option<u64>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            version: FORMAT.version,
            open_again: None,
            asked_at_ms: None,
        }
    }
}

impl Document {
    /// For a Mail that is asked to quit now.
    pub(super) fn owing(duty: Duty) -> Self {
        let asked_at_ms = duty.asked_at_ms;
        Self {
            open_again: Some(duty),
            ..Self::default()
        }
        .asked_at(asked_at_ms)
    }

    pub(super) fn asked_at(self, asked_at_ms: u64) -> Self {
        Self {
            asked_at_ms: Some(asked_at_ms),
            ..self
        }
    }
}

pub(super) enum Storage {
    /// For stores that aren't the person's.
    Memory(Document),
    File {
        path: PathBuf,
        floor: FormatFloor,
    },
    /// This process has no data home, so nothing can be remembered.
    Unavailable,
}

impl Storage {
    /// An error means that nobody knows what is owed. Then Mail isn't restarted,
    /// and the file stays as it is: a newer version may have written it.
    pub(super) fn load(&self) -> io::Result<Document> {
        let path = match self {
            Self::Memory(document) => return Ok(document.clone()),
            Self::Unavailable => return Err(io::ErrorKind::NotFound.into()),
            Self::File { path, .. } => path,
        };
        let bytes = match crate::permission_files::read(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Document::default()),
            bytes => bytes?,
        };
        let document: serde_json::Value = serde_json::from_slice(&bytes)?;
        let version = document["version"].as_u64().unwrap_or_default();
        FORMAT.refuse_newer(version).map_err(io::Error::other)?;
        Ok(serde_json::from_value(document)?)
    }

    pub(super) fn save(&mut self, document: Document) -> io::Result<()> {
        match self {
            Self::Memory(kept) => {
                *kept = document;
                Ok(())
            }
            Self::Unavailable => Err(io::ErrorKind::NotFound.into()),
            Self::File { path, floor } => {
                crate::permission_files::check(path)?;
                floor.raise(FORMAT).map_err(io::Error::other)?;
                let bytes = serde_json::to_vec(&document)?;
                cerebellum_core::file_replace::write_atomically(path, &bytes)
            }
        }
    }
}
