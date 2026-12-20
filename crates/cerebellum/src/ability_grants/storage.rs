use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use cerebellum_core::format_floor::{DurableFormat, FormatFloor, FORMAT_FLOOR_FILE};
use serde::{Deserialize, Serialize};

use super::{row, GrantRow, Rows, StoreError};

pub(crate) const ABILITY_GRANTS_FORMAT: DurableFormat = DurableFormat::new("ability-grants", 1);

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
        if document.format != ABILITY_GRANTS_FORMAT.version {
            return Err(StoreError::UnsupportedFormat(document.format));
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

    pub(super) fn save(&self, rows: &Rows) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(&DocumentRef {
            format: ABILITY_GRANTS_FORMAT.version,
            rows: rows.values().collect(),
        })
        .map_err(|error| StoreError::Write(io::Error::other(error)))?;
        // A pre-command build can read this document version, but it refuses
        // rows with app_commands. Keep legacy-only writes readable by it.
        if rows.values().any(|row| !row.reach.app_commands.is_empty()) {
            self.floor
                .raise(ABILITY_GRANTS_FORMAT)
                .map_err(|error| StoreError::Write(io::Error::other(error)))?;
        }
        self.replace(&bytes).map_err(StoreError::Write)
    }

    fn read(&self) -> io::Result<Vec<u8>> {
        #[cfg(test)]
        if self.fault == Some(Fault::Read) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::read(self.path.as_ref().ok_or(io::ErrorKind::NotFound)?)
    }

    fn replace(&self, bytes: &[u8]) -> io::Result<()> {
        static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = self.path.as_deref().ok_or(io::ErrorKind::Unsupported)?;
        let directory = path.parent().expect("grants path has a parent");
        let temporary = path.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        cerebellum_core::private_fs::create_dir_all_durable(directory)?;
        let file = cerebellum_core::private_fs::create_new_file(&temporary)?;
        let written = (|| {
            self.write(file, bytes)?;
            #[cfg(test)]
            if self.fault == Some(Fault::Rename) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            fs::rename(&temporary, path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(temporary);
        } else if let Ok(directory) = File::open(directory) {
            // Once rename succeeds, the new file is visible. A directory sync
            // error cannot turn that committed replacement into a failed write.
            let _ = directory.sync_all();
        }
        written
    }

    fn write(&self, mut file: File, bytes: &[u8]) -> io::Result<()> {
        #[cfg(test)]
        if self.fault == Some(Fault::Write) {
            file.write_all(&bytes[..1])?;
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        file.write_all(bytes)?;
        file.sync_all()
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Fault {
    Read,
    Write,
    Rename,
}
