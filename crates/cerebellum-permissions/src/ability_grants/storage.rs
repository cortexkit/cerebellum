use std::borrow::Cow;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(any(test, permission_fixtures))]
use std::sync::atomic::{AtomicU64, Ordering};

use cerebellum_ability::{mail_address::same_mail_address, Platform};
use cerebellum_core::format_floor::{DurableFormat, FormatFloor, FORMAT_FLOOR_FILE};
use serde::{de::Error as _, Deserialize, Serialize};

use cerebellum_core::file_replace::{replace_atomically, sync_directory, ReplaceError};

use super::{row, scope_keys, GrantRow, Rows, StoreError};

const FIRST_STORE_VERSION: u64 = 1;
// Older builds reject the app_commands field, so command grants require version 2.
const COMMAND_STORE_VERSION: u64 = 2;
// Builds that read only versions 1 and 2 reject the mail_address members.
const MAIL_ADDRESS_STORE_VERSION: u64 = 3;

/// The highest version this build reads.
pub const ABILITY_GRANTS_FORMAT: DurableFormat =
    DurableFormat::new("ability-grants", MAIL_ADDRESS_STORE_VERSION);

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
    floor: FormatFloor,
    #[cfg(any(test, permission_fixtures))]
    pub(super) fault: Option<Fault>,
    #[cfg(any(test, permission_fixtures))]
    pub(super) loads: AtomicU64,
    #[cfg(any(test, permission_fixtures))]
    pub(super) saves: AtomicU64,
}

impl Filesystem {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            floor: FormatFloor::at(path.with_file_name(FORMAT_FLOOR_FILE)),
            path: Some(path),
            platform: crate::ability_catalog::reconcile::resolve::platform(),
            #[cfg(any(test, permission_fixtures))]
            fault: None,
            #[cfg(any(test, permission_fixtures))]
            loads: AtomicU64::new(0),
            #[cfg(any(test, permission_fixtures))]
            saves: AtomicU64::new(0),
        }
    }

    pub(super) fn in_memory() -> Self {
        Self {
            path: None,
            platform: crate::ability_catalog::reconcile::resolve::platform(),
            floor: FormatFloor::isolated(),
            #[cfg(any(test, permission_fixtures))]
            fault: None,
            #[cfg(any(test, permission_fixtures))]
            loads: AtomicU64::new(0),
            #[cfg(any(test, permission_fixtures))]
            saves: AtomicU64::new(0),
        }
    }

    pub(super) fn platform(&self) -> Platform {
        self.platform
    }

    pub(super) fn load(&self) -> Result<Rows, StoreError> {
        #[cfg(any(test, permission_fixtures))]
        self.loads.fetch_add(1, Ordering::Relaxed);
        let bytes = match self.read() {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Rows::new()),
            Err(error) => return Err(StoreError::Read(error)),
        };
        Self::decode(&bytes, self.platform)
    }

    #[cfg(any(test, permission_fixtures))]
    pub(super) fn set_platform(&mut self, platform: Platform) {
        self.platform = platform;
    }

    pub(super) fn decode(bytes: &[u8], platform: Platform) -> Result<Rows, StoreError> {
        let mut decoder = serde_json::Deserializer::from_slice(bytes);
        let document: Document = row::object(&mut decoder).map_err(StoreError::Malformed)?;
        decoder.end().map_err(StoreError::Malformed)?;
        if !(FIRST_STORE_VERSION..=MAIL_ADDRESS_STORE_VERSION).contains(&document.format) {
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
        Self::check_mail_addresses(&document)
            .map_err(|error| StoreError::Malformed(serde_json::Error::custom(error)))?;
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

    /// On one computer an address is given to at most one agent. A file that
    /// gives it twice can't say whose it is, so the whole file is refused.
    fn check_mail_addresses(document: &Document) -> Result<(), &'static str> {
        let mut seen: Vec<(&Option<String>, &str)> = Vec::new();
        for row in &document.rows {
            let Some(address) = row.mail_address()? else {
                continue;
            };
            if document.format < MAIL_ADDRESS_STORE_VERSION {
                return Err("formats 1 and 2 cannot contain mail address grants");
            }
            if seen.iter().any(|(machine, other)| {
                *machine == &row.machine_uuid && same_mail_address(other, address)
            }) {
                return Err("two grants have the same mail address");
            }
            seen.push((&row.machine_uuid, address));
        }
        Ok(())
    }

    #[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
    pub(super) fn validate_snapshot(bytes: &[u8]) -> Result<(), StoreError> {
        Self::decode(
            bytes,
            crate::ability_catalog::reconcile::resolve::platform(),
        )
        .map(drop)
    }

    pub(super) fn save(&self, rows: &Rows) -> Result<(), ReplaceError> {
        #[cfg(any(test, permission_fixtures))]
        self.saves.fetch_add(1, Ordering::Relaxed);
        let bytes = Self::encode(rows, self.platform)
            .map_err(|error| ReplaceError::BeforeRename(io::Error::other(error)))?;
        self.replace(rows, &bytes)
    }

    /// The lowest version that can hold `rows`. Removing the last grant that
    /// needs a version writes a lower one again, but the recorded floor stays
    /// where it was because floors never go down.
    fn format(rows: &Rows) -> u64 {
        if rows.values().any(|row| row.reach.mail_address) {
            MAIL_ADDRESS_STORE_VERSION
        } else if rows.values().any(|row| !row.reach.app_commands.is_empty()) {
            COMMAND_STORE_VERSION
        } else {
            FIRST_STORE_VERSION
        }
    }

    pub(super) fn encode(rows: &Rows, platform: Platform) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec_pretty(&DocumentRef {
            format: Self::format(rows),
            rows: rows
                .values()
                .map(|row| scope_keys::saved_form(row, platform))
                .collect(),
        })
    }

    fn read(&self) -> io::Result<Vec<u8>> {
        #[cfg(any(test, permission_fixtures))]
        if self.fault == Some(Fault::Read) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        crate::permission_files::read(self.path.as_ref().ok_or(io::ErrorKind::NotFound)?)
    }

    fn path(&self) -> io::Result<&Path> {
        self.path
            .as_deref()
            .ok_or(io::ErrorKind::Unsupported.into())
    }

    /// Publish `bytes`, the saved form of `rows`. Every write of the file goes
    /// through here, so an image an older build can't read is never published
    /// before the floor that makes that build refuse to start.
    fn replace(&self, rows: &Rows, bytes: &[u8]) -> Result<(), ReplaceError> {
        let path = self.path().map_err(ReplaceError::BeforeRename)?;
        crate::permission_files::check(path).map_err(ReplaceError::BeforeRename)?;
        let format = Self::format(rows);
        if format != FIRST_STORE_VERSION {
            self.floor
                .raise(DurableFormat::new(ABILITY_GRANTS_FORMAT.name, format))
                .map_err(|error| ReplaceError::BeforeRename(io::Error::other(error)))?;
        }
        #[cfg(any(test, permission_fixtures))]
        {
            use cerebellum_core::file_replace::replacement_faults::{
                self, Fault as ReplacementFault,
            };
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
                if Self::decode(&bytes, self.platform)? != *expected {
                    return Err(StoreError::Write(io::Error::other(
                        "ability grant rows changed during confirmation",
                    )));
                }
                self.replace(expected, &bytes)?;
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

#[cfg(any(test, permission_fixtures))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "only the tests here use every fault")
)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Fault {
    Read,
    Write,
    Rename,
}
