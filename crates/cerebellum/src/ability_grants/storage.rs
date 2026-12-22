use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};

use cerebellum_core::format_floor::{DurableFormat, FormatFloor, FORMAT_FLOOR_FILE};
use serde::{de::Error as _, Deserialize, Serialize};

use crate::private_content::{replace_atomically, sync_directory, ReplaceError};

use super::{row, GrantRow, Rows, StoreError};

const FIRST_STORE_VERSION: u64 = 1;
// Older builds reject the app_commands field, so command grants require version 2.
const COMMAND_STORE_VERSION: u64 = 2;

/// The highest version this build reads.
pub(crate) const ABILITY_GRANTS_FORMAT: DurableFormat =
    DurableFormat::new("ability-grants", COMMAND_STORE_VERSION);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    format: u64,
    #[serde(deserialize_with = "row::objects")]
    rows: Vec<GrantRow>,
}

#[derive(Serialize)]
struct DocumentRef<'a> {
    format: u64,
    rows: Vec<&'a GrantRow>,
}

pub(super) struct Filesystem {
    path: Option<PathBuf>,
    floor: FormatFloor,
    #[cfg(test)]
    pub(super) fault: Option<Fault>,
    #[cfg(test)]
    pub(super) loads: AtomicU64,
}

impl Filesystem {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            floor: FormatFloor::at(path.with_file_name(FORMAT_FLOOR_FILE)),
            path: Some(path),
            #[cfg(test)]
            fault: None,
            #[cfg(test)]
            loads: AtomicU64::new(0),
        }
    }

    pub(super) fn in_memory() -> Self {
        Self {
            path: None,
            floor: FormatFloor::isolated(),
            #[cfg(test)]
            fault: None,
            #[cfg(test)]
            loads: AtomicU64::new(0),
        }
    }

    pub(super) fn load(&self) -> Result<Rows, StoreError> {
        #[cfg(test)]
        self.loads.fetch_add(1, Ordering::Relaxed);
        let bytes = match self.read() {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Rows::new()),
            Err(error) => return Err(StoreError::Read(error)),
        };
        Self::decode(&bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Rows, StoreError> {
        let mut decoder = serde_json::Deserializer::from_slice(bytes);
        let document: Document = row::object(&mut decoder).map_err(StoreError::Malformed)?;
        decoder.end().map_err(StoreError::Malformed)?;
        if !matches!(document.format, FIRST_STORE_VERSION | COMMAND_STORE_VERSION) {
            return Err(StoreError::UnsupportedFormat(document.format));
        }
        if document.format == FIRST_STORE_VERSION
            && document
                .rows
                .iter()
                .any(|row| !row.reach.app_commands.is_empty())
        {
            return Err(StoreError::Malformed(serde_json::Error::custom(
                "format 1 cannot contain command grants",
            )));
        }
        let mut rows = Rows::new();
        for row in document.rows {
            if rows.insert((&row).into(), row).is_some() {
                return Err(StoreError::DuplicatePair);
            }
        }
        Ok(rows)
    }

    #[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
    pub(super) fn validate_snapshot(bytes: &[u8]) -> Result<(), StoreError> {
        Self::decode(bytes).map(drop)
    }

    pub(super) fn save(&self, rows: &Rows) -> Result<(), ReplaceError> {
        // Removing the last command grant writes version 1 again, but the
        // recorded floor stays at version 2 because floors never go down.
        let format = if rows.values().any(|row| !row.reach.app_commands.is_empty()) {
            COMMAND_STORE_VERSION
        } else {
            FIRST_STORE_VERSION
        };
        let bytes = serde_json::to_vec_pretty(&DocumentRef {
            format,
            rows: rows.values().collect(),
        })
        .map_err(|error| ReplaceError::BeforeRename(io::Error::other(error)))?;
        if format != FIRST_STORE_VERSION {
            self.floor
                .raise(DurableFormat::new(ABILITY_GRANTS_FORMAT.name, format))
                .map_err(|error| ReplaceError::BeforeRename(io::Error::other(error)))?;
        }
        self.replace(&bytes)
    }

    fn read(&self) -> io::Result<Vec<u8>> {
        #[cfg(test)]
        if self.fault == Some(Fault::Read) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::read(self.path.as_ref().ok_or(io::ErrorKind::NotFound)?)
    }

    fn path(&self) -> io::Result<&Path> {
        self.path
            .as_deref()
            .ok_or(io::ErrorKind::Unsupported.into())
    }

    fn replace(&self, bytes: &[u8]) -> Result<(), ReplaceError> {
        let path = self.path().map_err(ReplaceError::BeforeRename)?;
        #[cfg(test)]
        {
            use crate::private_content::replacement_faults::{self, Fault as ReplacementFault};
            let fault = match self.fault {
                Some(Fault::Write) => Some(ReplacementFault::Write),
                Some(Fault::Rename) => Some(ReplacementFault::Rename),
                _ => None,
            };
            if let Some(fault) = fault {
                return replacement_faults::with_fault(path, fault, || {
                    replace_atomically(path, bytes, sync_directory)
                });
            }
        }
        replace_atomically(path, bytes, sync_directory)
    }

    #[cfg(not(windows))]
    pub(super) fn confirm_survivor(&self, _expected: &Rows) -> Result<(), StoreError> {
        let path = self.path().map_err(StoreError::Write)?;
        // A reloaded image may be visible even though its rename was never
        // synced. If no journal directory exists, sync the existing ancestor
        // instead; an empty store does not need to create a file or directory.
        let mut directory = path.parent().expect("grants path has a parent");
        loop {
            if directory.as_os_str().is_empty() {
                directory = Path::new(".");
            }
            match sync_directory(directory) {
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && !directory.try_exists().map_err(StoreError::Write)? =>
                {
                    directory = directory.parent().ok_or(StoreError::Write(error))?;
                }
                result => return result.map_err(StoreError::Write),
            }
        }
    }

    #[cfg(windows)]
    pub(super) fn confirm_survivor(&self, expected: &Rows) -> Result<(), StoreError> {
        match self.read() {
            Ok(bytes) => {
                // A failed write-through move need not leave the old image.
                // Re-publish the validated survivor using a fresh write-through
                // move; Windows cannot flush the containing directory.
                if Self::decode(&bytes)? != *expected {
                    return Err(StoreError::Write(io::Error::other(
                        "ability grant rows changed during confirmation",
                    )));
                }
                self.replace(&bytes)?;
                Ok(())
            }
            // Replacement never deletes the store entry to represent absence.
            Err(error) if error.kind() == io::ErrorKind::NotFound && expected.is_empty() => Ok(()),
            Err(error) => Err(StoreError::Read(error)),
        }
    }
}

impl From<ReplaceError> for StoreError {
    fn from(error: ReplaceError) -> Self {
        match error {
            ReplaceError::BeforeRename(error) | ReplaceError::AfterRename(error) => {
                Self::Write(error)
            }
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Fault {
    Read,
    Write,
    Rename,
}
