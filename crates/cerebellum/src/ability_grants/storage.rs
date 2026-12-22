use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use cerebellum_ability::Platform;
use cerebellum_core::format_floor::DurableFormat;
use serde::{de::Error as _, Deserialize, Serialize};

use super::{row, scope_keys, GrantRow, Rows, StoreError};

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
    /// Borrowed unless the row's store names differ on disk; see `scope_keys`.
    rows: Vec<Cow<'a, GrantRow>>,
}

pub(super) struct Filesystem {
    path: Option<PathBuf>,
    /// The system whose saved store names this file uses; see `scope_keys`.
    platform: Platform,
    #[cfg(test)]
    pub(super) fault: Option<Fault>,
    #[cfg(test)]
    pub(super) loads: AtomicU64,
    #[cfg(test)]
    pub(super) saves: AtomicU64,
}

impl Filesystem {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            platform: crate::ability::platform(),
            #[cfg(test)]
            fault: None,
            #[cfg(test)]
            loads: AtomicU64::new(0),
            #[cfg(test)]
            saves: AtomicU64::new(0),
        }
    }

    pub(super) fn in_memory() -> Self {
        Self {
            path: None,
            platform: crate::ability::platform(),
            #[cfg(test)]
            fault: None,
            #[cfg(test)]
            loads: AtomicU64::new(0),
            #[cfg(test)]
            saves: AtomicU64::new(0),
        }
    }

    pub(super) fn platform(&self) -> Platform {
        self.platform
    }

    pub(super) fn load(&self) -> Result<Rows, StoreError> {
        #[cfg(test)]
        self.loads.fetch_add(1, Ordering::Relaxed);
        let bytes = match self.read() {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Rows::new()),
            Err(error) => return Err(StoreError::Read(error)),
        };
        Self::decode(&bytes, self.platform)
    }

    #[cfg(test)]
    pub(super) fn set_platform(&mut self, platform: Platform) {
        self.platform = platform;
    }

    pub(super) fn decode(bytes: &[u8], platform: Platform) -> Result<Rows, StoreError> {
        let mut decoder = serde_json::Deserializer::from_slice(bytes);
        let document: Document = row::object(&mut decoder).map_err(StoreError::Malformed)?;
        decoder.end().map_err(StoreError::Malformed)?;
        if document.format != ABILITY_GRANTS_FORMAT.version {
            return Err(StoreError::UnsupportedFormat(document.format));
        }
        let mut rows = Rows::new();
        for mut row in document.rows {
            scope_keys::load(&mut row, platform)
                .map_err(|error| StoreError::Malformed(serde_json::Error::custom(error)))?;
            if rows.insert((&row).into(), row).is_some() {
                return Err(StoreError::DuplicatePair);
            }
        }
        Ok(rows)
    }

    #[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
    pub(super) fn validate_snapshot(bytes: &[u8]) -> Result<(), StoreError> {
        Self::decode(bytes, crate::ability::platform()).map(drop)
    }

    pub(super) fn save(&self, rows: &Rows) -> Result<(), StoreError> {
        #[cfg(test)]
        self.saves.fetch_add(1, Ordering::Relaxed);
        let bytes = Self::encode(rows, self.platform)?;
        self.replace(&bytes).map_err(StoreError::Write)
    }

    pub(super) fn encode(rows: &Rows, platform: Platform) -> Result<Vec<u8>, StoreError> {
        serde_json::to_vec_pretty(&DocumentRef {
            format: ABILITY_GRANTS_FORMAT.version,
            rows: rows
                .values()
                .map(|row| scope_keys::saved_form(row, platform))
                .collect(),
        })
        .map_err(|error| StoreError::Write(io::Error::other(error)))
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
