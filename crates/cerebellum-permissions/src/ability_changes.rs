//! Durable opt-ins and standing approvals for organizer changes.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cerebellum_core::file_replace::{replace_atomically, sync_directory, ReplaceError};
use cerebellum_core::format_floor::{self, FormatFloor, ABILITY_CHANGES_TREE, FORMAT_FLOOR_FILE};

use crate::ability_grants::ABILITY_CHANGES_FORMAT as FORMAT;

mod floor;
pub(crate) mod image;
pub(crate) mod store;
use image::{Image, StoredAbility};

#[cfg(test)]
mod tests;

const FILE: &str = "ability-changes.json";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReadError {
    Invalid,
    Newer,
}

enum Snapshot {
    Fresh,
    Usable(Image),
    Unreadable { newer: bool },
    Recovering,
    Stopped,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SaveError {
    Unavailable,
    Unconfirmed,
}

struct Storage {
    path: PathBuf,
    pending: PathBuf,
    floor: FormatFloor,
    highest_issued: u64,
    // A failed withdrawal cannot leave the old opt-in usable in this process.
    owed_withdrawals: BTreeSet<(String, StoredAbility)>,
    needs_sync: bool,
    // A failed global withdrawal must be retried primary-first, not as a
    // normal edit that could publish a pending image before the primary.
    retry_empty: bool,
    // An uncertain unlink can leave the pending name absent. Do not lose the
    // stricter image while this process is still deciding what is durable.
    recovery: Option<Image>,
    /// The points where every write fails.
    #[cfg(any(test, permission_fixtures))]
    faults: Vec<(Step, Phase)>,
    /// How many saves and emptyings were started.
    #[cfg(any(test, permission_fixtures))]
    writes: usize,
}

impl Storage {
    fn new(data_home: &Path) -> Self {
        let directory = format_floor::module_directory(data_home).join(ABILITY_CHANGES_TREE);
        Self {
            path: directory.join(FILE),
            pending: directory.join(format!("{FILE}.pending")),
            floor: FormatFloor::at(directory.join(FORMAT_FLOOR_FILE)),
            highest_issued: 0,
            owed_withdrawals: BTreeSet::new(),
            needs_sync: false,
            retry_empty: false,
            recovery: None,
            #[cfg(any(test, permission_fixtures))]
            faults: Vec::new(),
            #[cfg(any(test, permission_fixtures))]
            writes: 0,
        }
    }

    /// Call after loading the store. A failed operation does not let the next
    /// one reuse an issued number, even if the wall clock moved backwards.
    fn allocate_generation(&mut self, now_ms: u64) -> Option<u64> {
        let next = self.highest_issued.max(now_ms).checked_add(1)?;
        self.highest_issued = next;
        Some(next)
    }

    fn load(&mut self, request_live: impl Fn() -> bool) -> Snapshot {
        let disk = self.read_disk();
        if !request_live() {
            return Snapshot::Stopped;
        }
        let mut disk = match disk {
            Ok(disk) => disk,
            Err(error) => return unreadable(error),
        };
        if self.needs_sync {
            if self.sync(Step::Recheck).is_err() {
                return Snapshot::Recovering;
            }
            disk = match self.read_disk() {
                Ok(disk) => disk,
                Err(error) => return unreadable(error),
            };
            self.needs_sync = false;
        }
        if self.retry_empty {
            if !request_live() {
                return Snapshot::Stopped;
            }
            return match self.empty(|| {}) {
                Ok(empty) => Snapshot::Usable(empty),
                Err(_) => Snapshot::Recovering,
            };
        }
        let mut primary = match disk.primary {
            Some(primary) => primary,
            None if self.recovery.is_some() => return Snapshot::Recovering,
            None => return Snapshot::Fresh,
        };
        if let Some(pending) = &disk.pending {
            primary.intersect(pending);
        }
        if let Some(fenced) = &self.recovery {
            primary.intersect(fenced);
        }
        if disk.pending.is_some() || self.recovery.is_some() {
            if !request_live() {
                return Snapshot::Stopped;
            }
            self.recovery = Some(primary.clone());
            self.needs_sync = true;
            if self.recover(&primary, disk.pending.is_some()).is_err() {
                return Snapshot::Recovering;
            }
            self.recovery = None;
            self.needs_sync = false;
        }
        self.owed_withdrawals.retain(|(agent_id, ability)| {
            primary
                .opt_ins
                .iter()
                .any(|row| row.pair() == (agent_id.as_str(), *ability))
        });
        Snapshot::Usable(primary)
    }

    /// Write under the same lock as the load that produced `before`. The
    /// pending image records withdrawals but never contains a new approval.
    fn save(&mut self, before: &Snapshot, mut image: Image) -> Result<Image, SaveError> {
        let mut safe = match before {
            Snapshot::Fresh => Image::default(),
            Snapshot::Usable(image) => image.clone(),
            _ => return Err(SaveError::Unavailable),
        };
        image.highest_generation = image
            .highest_generation
            .max(safe.highest_generation)
            .max(self.highest_issued);
        image.sort_rows();
        if !image.valid() || self.needs_sync || self.retry_empty || self.recovery.is_some() {
            return Err(SaveError::Unavailable);
        }
        self.highest_issued = image.highest_generation;
        safe.intersect(&image);
        #[cfg(any(test, permission_fixtures))]
        {
            self.writes += 1;
        }

        if matches!(before, Snapshot::Fresh) {
            // Once the floor exists, a missing primary means data was lost.
            // Bootstrap with no approvals before raising the floor.
            if let Err(error) = self.publish(&self.path, &Image::default(), Step::Initialize) {
                return Err(self.publish_error(error));
            }
        }
        self.check_fault(Step::Floor, Phase::Before)
            .map_err(|_| SaveError::Unavailable)?;
        self.floor
            .raise(FORMAT)
            .map_err(|_| SaveError::Unavailable)?;

        let pending = self.publish(&self.pending, &safe, Step::Pending);
        if matches!(pending, Err(ReplaceError::BeforeRename(_))) {
            return Err(SaveError::Unavailable);
        }
        if pending.is_ok()
            && self.publish(&self.path, &image, Step::Final).is_ok()
            && self.clear_pending(Step::Cleanup).is_ok()
        {
            return Ok(image);
        }

        self.recovery = Some(safe);
        self.needs_sync = true;
        Err(SaveError::Unconfirmed)
    }

    /// Prove that a row missing from the loaded image stays missing. An earlier
    /// removal may have become visible without being durable.
    fn sync_absence(&mut self) -> Result<(), SaveError> {
        self.sync(Step::Recheck).map_err(|_| {
            self.needs_sync = true;
            SaveError::Unconfirmed
        })
    }

    /// Publish an empty image before touching any pending image. Keep the
    /// in-memory withdrawal in place if the write cannot be confirmed.
    fn empty(&mut self, withdraw_all: impl FnOnce()) -> Result<Image, SaveError> {
        // The preceding load captured the highest generation from each readable image.
        let empty = Image {
            highest_generation: self.highest_issued,
            ..Image::default()
        };
        self.retry_empty = true;
        #[cfg(any(test, permission_fixtures))]
        {
            self.writes += 1;
        }
        let publication = self.publish(&self.path, &empty, Step::Final);
        withdraw_all();
        publication.map_err(|error| self.publish_error(error))?;
        self.needs_sync = true;
        self.clear_pending(Step::Cleanup)
            .map_err(|_| SaveError::Unconfirmed)?;
        self.recovery = None;
        self.owed_withdrawals.clear();
        self.retry_empty = false;
        self.needs_sync = false;
        Ok(empty)
    }

    fn read_disk(&mut self) -> Result<Disk, ReadError> {
        let primary = retry(|| read_optional(&self.path, Image::decode));
        let pending = retry(|| read_optional(&self.pending, Image::decode));
        for image in [&primary, &pending]
            .into_iter()
            .filter_map(|r| r.as_ref().ok().and_then(Option::as_ref))
        {
            self.highest_issued = self.highest_issued.max(image.highest_generation);
        }
        let floor = self.read_floor();
        // Report a newer writer even when another image is corrupt.
        if matches!(primary, Err(ReadError::Newer))
            || matches!(pending, Err(ReadError::Newer))
            || floor == Err(floor::ReadFloorError::Newer)
        {
            return Err(ReadError::Newer);
        }
        let primary = primary?;
        let pending = pending?;
        let floor_present = floor.map_err(|_| ReadError::Invalid)?;
        if primary.is_none() && (pending.is_some() || floor_present) {
            return Err(ReadError::Invalid);
        }
        Ok(Disk { primary, pending })
    }

    fn read_floor(&self) -> Result<bool, floor::ReadFloorError> {
        retry(|| floor::read(self.floor.path().expect("file floor")))
    }

    /// Only a save enabling changes can repair a floor, and only after the
    /// empty primary and removal of the pending image are both durable.
    fn repair_floor_after_empty(
        &mut self,
        request_live: impl Fn() -> bool,
    ) -> Result<(), SaveError> {
        match self.read_floor() {
            Ok(_) => return Ok(()),
            Err(floor::ReadFloorError::Invalid) => (),
            Err(_) => return Err(SaveError::Unconfirmed),
        }
        if !request_live() {
            return Err(SaveError::Unconfirmed);
        }
        let path = self.floor.path().expect("file floor");
        self.check_fault(Step::RepairFloor, Phase::Before)
            .map_err(|_| SaveError::Unconfirmed)?;
        let result = replace_atomically(path, &floor::current_bytes(), |_| {
            self.sync(Step::RepairFloor)
        });
        if result.is_err() {
            self.needs_sync = true;
            return Err(SaveError::Unconfirmed);
        }
        if self.read_floor() != Ok(true) {
            return Err(SaveError::Unconfirmed);
        }
        Ok(())
    }

    fn recover(&self, image: &Image, pending_present: bool) -> Result<(), ()> {
        if !pending_present {
            self.publish(&self.pending, image, Step::Rearm)
                .map_err(|_| ())?;
        }
        self.publish(&self.path, image, Step::Recovery)
            .map_err(|_| ())?;
        let primary = retry(|| read_optional(&self.path, Image::decode)).map_err(|_| ())?;
        if primary.as_ref() != Some(image) {
            return Err(());
        }
        self.clear_pending(Step::RecoveryCleanup).map_err(|_| ())
    }

    fn publish_error(&mut self, error: ReplaceError) -> SaveError {
        match error {
            ReplaceError::BeforeRename(_) => SaveError::Unavailable,
            ReplaceError::AfterRename(_) => {
                self.needs_sync = true;
                SaveError::Unconfirmed
            }
        }
    }

    fn publish(&self, path: &Path, image: &Image, step: Step) -> Result<(), ReplaceError> {
        self.check_fault(step, Phase::Before)
            .map_err(ReplaceError::BeforeRename)?;
        let bytes = image
            .encode()
            .map_err(|error| ReplaceError::BeforeRename(error.into()))?;
        replace_atomically(path, &bytes, |_| self.sync(step))
    }

    fn clear_pending(&self, step: Step) -> io::Result<()> {
        self.check_fault(step, Phase::Before)?;
        match fs::remove_file(&self.pending) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            result => result?,
        }
        self.sync(step)
    }

    fn sync(&self, step: Step) -> io::Result<()> {
        self.check_fault(step, Phase::Sync)?;
        sync_directory(self.path.parent().expect("ability changes directory"))
    }

    fn check_fault(&self, _step: Step, _phase: Phase) -> io::Result<()> {
        #[cfg(any(test, permission_fixtures))]
        if self.faults.contains(&(_step, _phase)) {
            return Err(io::Error::other("injected organizer store fault"));
        }
        Ok(())
    }
}

struct Disk {
    primary: Option<Image>,
    pending: Option<Image>,
}

fn unreadable(error: ReadError) -> Snapshot {
    Snapshot::Unreadable {
        newer: error == ReadError::Newer,
    }
}

fn retry<T, E>(read: impl Fn() -> Result<T, E>) -> Result<T, E> {
    read().or_else(|_| read())
}

fn read_optional<T>(
    path: &Path,
    decode: impl FnOnce(&[u8]) -> Result<T, ReadError>,
) -> Result<Option<T>, ReadError> {
    read_bytes(path)
        .map_err(|_| ReadError::Invalid)?
        .map(|bytes| decode(&bytes))
        .transpose()
}

fn read_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => (),
        Ok(_) => return Err(io::Error::other("store path is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Initialize,
    Floor,
    Pending,
    Final,
    Cleanup,
    Recheck,
    Rearm,
    Recovery,
    RecoveryCleanup,
    RepairFloor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Before,
    Sync,
}
