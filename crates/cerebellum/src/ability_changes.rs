//! Durable opt-ins and standing approvals for organizer changes. The host
//! must hold its change-store lock from the load through any resulting save.
//! An invalid floor keeps the store unreadable. Publishing an empty image
//! withdraws the rows but does not repair or lower the floor.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cerebellum_ability::package::parse_json_with_unique_members;
use cerebellum_core::format_floor::{
    self, FloorError, FormatFloor, ABILITY_CHANGES_TREE, FORMAT_FLOOR_FILE,
};

use crate::durable_formats::ABILITY_CHANGES_FORMAT as FORMAT;
use crate::private_content::{replace_atomically, sync_directory, ReplaceError};

pub(crate) mod image;
use image::Image;

#[cfg(test)]
mod tests;

const FILE: &str = "ability-changes.json";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReadError {
    Invalid,
    Newer,
}

pub(crate) enum Snapshot {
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

pub(crate) struct Storage {
    path: PathBuf,
    pending: PathBuf,
    floor: FormatFloor,
    highest_issued: u64,
    needs_sync: bool,
    // An uncertain unlink can leave the pending name absent. Do not lose the
    // stricter image while this process is still deciding what is durable.
    recovery: Option<Image>,
    #[cfg(test)]
    fault: Option<(Step, Phase)>,
}

impl Storage {
    pub(crate) fn new(data_home: &Path) -> Self {
        let directory = format_floor::module_directory(data_home).join(ABILITY_CHANGES_TREE);
        Self {
            path: directory.join(FILE),
            pending: directory.join(format!("{FILE}.pending")),
            floor: FormatFloor::at(directory.join(FORMAT_FLOOR_FILE)),
            highest_issued: 0,
            needs_sync: false,
            recovery: None,
            #[cfg(test)]
            fault: None,
        }
    }

    /// Call after loading the store. A failed operation does not let the next
    /// one reuse an issued number, even if the wall clock moved backwards.
    pub(crate) fn allocate_generation(&mut self, now_ms: u64) -> Option<u64> {
        let next = self.highest_issued.max(now_ms).checked_add(1)?;
        self.highest_issued = next;
        Some(next)
    }

    pub(crate) fn load(&mut self, request_live: impl FnOnce() -> bool) -> Snapshot {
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
            self.recovery = Some(primary.clone());
            self.needs_sync = true;
            if self.recover(&primary, disk.pending.is_some()).is_err() {
                return Snapshot::Recovering;
            }
            self.recovery = None;
            self.needs_sync = false;
        }
        Snapshot::Usable(primary)
    }

    /// Write under the same lock as the load that produced `before`. The
    /// pending image records withdrawals but never contains a new approval.
    pub(crate) fn save(&mut self, before: &Snapshot, mut image: Image) -> Result<(), SaveError> {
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
        if !image.valid() || self.needs_sync || self.recovery.is_some() {
            return Err(SaveError::Unavailable);
        }
        self.highest_issued = image.highest_generation;
        safe.intersect(&image);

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
            return Ok(());
        }

        self.recovery = Some(safe);
        self.needs_sync = true;
        Err(SaveError::Unconfirmed)
    }

    /// Publish an empty image before touching any pending image. The caller
    /// decides whether an operation authorizes withdrawal of the whole store.
    pub(crate) fn empty(&mut self) -> Result<(), SaveError> {
        // Even if only one image is readable, keep its generation watermark.
        let _ = self.read_disk();
        let empty = Image {
            highest_generation: self.highest_issued,
            ..Image::default()
        };
        if let Err(error) = self.publish(&self.path, &empty, Step::Final) {
            return Err(self.publish_error(error));
        }
        self.needs_sync = true;
        self.clear_pending(Step::Cleanup)
            .map_err(|_| SaveError::Unconfirmed)?;
        self.recovery = None;
        self.needs_sync = false;
        Ok(())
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
        let floor = retry(|| read_floor(self.floor.path().expect("file floor")));
        // Report a newer writer even when another image is corrupt.
        if matches!(primary, Err(ReadError::Newer))
            || matches!(pending, Err(ReadError::Newer))
            || floor == Err(ReadError::Newer)
        {
            return Err(ReadError::Newer);
        }
        let primary = primary?;
        let pending = pending?;
        let floor_present = floor?;
        if primary.is_none() && (pending.is_some() || floor_present) {
            return Err(ReadError::Invalid);
        }
        Ok(Disk { primary, pending })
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
        #[cfg(test)]
        if self.fault == Some((_step, _phase)) {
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

fn retry<T>(read: impl Fn() -> Result<T, ReadError>) -> Result<T, ReadError> {
    read().or_else(|_| read())
}

fn read_optional<T>(
    path: &Path,
    decode: impl FnOnce(&[u8]) -> Result<T, ReadError>,
) -> Result<Option<T>, ReadError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(ReadError::Invalid),
    }
    let bytes = fs::read(path).map_err(|_| ReadError::Invalid)?;
    decode(&bytes).map(Some)
}

fn read_floor(path: &Path) -> Result<bool, ReadError> {
    let floor = read_optional(path, |bytes| {
        // The general floor decoder accepts maps; check member uniqueness
        // before any entry is allowed to stand for a missing store.
        parse_json_with_unique_members(bytes).map_err(|_| ReadError::Invalid)?;
        format_floor::decode_floors(path, bytes).map_err(|error| match error {
            FloorError::NewerWriter { .. } => ReadError::Newer,
            _ => ReadError::Invalid,
        })
    })?;
    let Some(floor) = floor else {
        return Ok(false);
    };
    if floor
        .iter()
        .any(|(name, version)| name != FORMAT.name || *version > FORMAT.version)
    {
        return Err(ReadError::Newer);
    }
    match floor.get(FORMAT.name) {
        Some(0) => Err(ReadError::Invalid),
        Some(_) => Ok(true),
        None => Ok(false),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Initialize,
    Floor,
    Pending,
    Final,
    Cleanup,
    Recheck,
    Rearm,
    Recovery,
    RecoveryCleanup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Before,
    Sync,
}
