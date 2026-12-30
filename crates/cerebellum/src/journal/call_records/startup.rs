//! Select the active call records after locking out other module processes.

use super::CALL_RECORD_VERSION;
use super::{complete_prefix, header, parse_active, parse_versioned};
use super::{CallRecordError, FilesystemCallRecordStorage, CALL_RECORD_FILE, CALL_RECORD_FORMAT};
use cerebellum_core::file_replace::{sync_directory, write_atomically};
use cerebellum_core::format_floor::{self, FormatFloor, FORMAT_FLOOR_FILE};
use cerebellum_core::private_fs;
use std::fs;
use std::io;
use std::path::Path;

#[cfg(test)]
mod tests;

pub(crate) const CALLS_TREE: &str = "calls";
pub(crate) type Location = Result<FilesystemCallRecordStorage, CallRecordError>;

pub(crate) fn prepare(data_home: &Path) -> Location {
    prepare_at(&format_floor::module_directory(data_home), |_| Ok(()))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    Directory,
    Floor,
    Active,
    Readback,
    Marker,
}

fn prepare_at(
    module: &Path,
    mut after: impl FnMut(Step) -> Result<(), CallRecordError>,
) -> Location {
    let calls = module.join(CALLS_TREE);
    let journal = module.join("journal");
    let active = calls.join(CALL_RECORD_FILE);
    let legacy = journal.join(CALL_RECORD_FILE);
    let floor = FormatFloor::at(calls.join(FORMAT_FLOOR_FILE));
    let storage = FilesystemCallRecordStorage {
        path: active.clone(),
        floor,
    };
    let marker = header(CALL_RECORD_VERSION);

    check_directory(&calls)?;
    let existing = read_file(&active)?;
    if let Some(bytes) = &existing {
        parse_active(complete_prefix(bytes))?;
    }
    let floor_present = check_floor(&calls)?;
    check_directory(&journal)?;
    let previous = read_file(&legacy)?;
    let marked = previous.as_deref() == Some(marker.as_slice());

    if let Some(bytes) = existing {
        if marked && !floor_present {
            // An empty start after disk loss may have stopped before raising
            // its floor. Confirm that file before letting the floor attest it.
            confirm_active(&active, &calls, &bytes)?;
        }
        storage.raise_floor()?;
        if !marked {
            // The previous start may have installed the file without
            // confirming the rename. Do not discard the old copy until the
            // active bytes are known durable.
            confirm_active(&active, &calls, &bytes)?;
            write_file(&legacy, &marker)?;
        }
        return Ok(storage);
    }

    let mut image = marker.clone();
    if marked {
        if floor_present {
            return Err(CallRecordError::MissingHistory);
        }
    } else if let Some(bytes) = previous {
        let complete = complete_prefix(&bytes);
        let (version, _) = parse_versioned(complete, 1..=CALL_RECORD_VERSION)?;
        if version == CALL_RECORD_VERSION {
            return Err(CallRecordError::Corrupt(
                "invalid call records marker".into(),
            ));
        }
        // The validator checks the complete prefix, but the original bytes
        // carry the history. Re-encoding rows would change legacy records.
        let end_of_header = complete
            .iter()
            .position(|&b| b == b'\n')
            .expect("validated header");
        image.extend_from_slice(&complete[end_of_header + 1..]);
    }

    private_fs::create_dir_all_durable(&calls).map_err(write_error)?;
    // A prior process may have stopped between creating the directory and
    // flushing its parent. Confirm the parent even if `calls` already existed.
    sync_directory(module).map_err(write_error)?;
    after(Step::Directory)?;
    let raise_floor = |after: &mut dyn FnMut(Step) -> Result<(), CallRecordError>| {
        storage.raise_floor()?;
        sync_directory(&calls).map_err(write_error)?;
        after(Step::Floor)
    };
    if !marked {
        raise_floor(&mut after)?;
    }
    write_file(&active, &image)?;
    after(Step::Active)?;
    if read_file(&active)?.as_deref() != Some(image.as_slice()) {
        return Err(CallRecordError::WriteFailed(
            "call records readback did not match".into(),
        ));
    }
    after(Step::Readback)?;
    if marked {
        // The surviving marker already stops older readers. If we wrote the
        // floor first, a restart here would mistake the missing empty file
        // for history that had been lost after the move.
        raise_floor(&mut after)?;
    } else {
        write_file(&legacy, &marker)?;
        after(Step::Marker)?;
    }
    Ok(storage)
}

#[cfg(not(windows))]
fn confirm_active(path: &Path, directory: &Path, _bytes: &[u8]) -> Result<(), CallRecordError> {
    fs::File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(write_error)?;
    sync_directory(directory).map_err(write_error)
}

#[cfg(windows)]
fn confirm_active(path: &Path, _directory: &Path, bytes: &[u8]) -> Result<(), CallRecordError> {
    // Windows confirms the directory entry via a write-through rename rather
    // than a directory flush. Reinstall exactly what was read and validated.
    write_file(path, bytes)
}

fn check_floor(calls: &Path) -> Result<bool, CallRecordError> {
    let floor = calls.join(FORMAT_FLOOR_FILE);
    let Some(bytes) = read_file(&floor)? else {
        return Ok(false);
    };
    let floors = format_floor::decode_floors(&floor, &bytes)
        .map_err(|error| CallRecordError::FormatFloorFailed(error.to_string()))?;
    if let Some(&version) = floors
        .get(CALL_RECORD_FORMAT.name)
        .filter(|&&v| v > CALL_RECORD_VERSION)
    {
        return Err(CallRecordError::UnknownVersion(version));
    }
    Ok(true)
}

pub(super) fn write_file(path: &Path, bytes: &[u8]) -> Result<(), CallRecordError> {
    write_atomically(path, bytes).map_err(write_error)
}

fn write_error(error: io::Error) -> CallRecordError {
    CallRecordError::WriteFailed(error.to_string())
}

fn unreadable(path: &Path, error: impl std::fmt::Display) -> CallRecordError {
    CallRecordError::Unreadable(format!("{}: {error}", path.display()))
}

fn optional_metadata(path: &Path) -> Result<Option<fs::Metadata>, CallRecordError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !is_link(&metadata) => Ok(Some(metadata)),
        Ok(_) => Err(unreadable(path, "a link is not allowed")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(unreadable(path, error)),
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

fn check_directory(path: &Path) -> Result<(), CallRecordError> {
    match optional_metadata(path)? {
        Some(metadata) if metadata.is_dir() => Ok(()),
        Some(_) => Err(unreadable(path, "not a directory")),
        None => Ok(()),
    }
}

pub(super) fn read_file(path: &Path) -> Result<Option<Vec<u8>>, CallRecordError> {
    match optional_metadata(path)? {
        Some(metadata) if metadata.is_file() => {
            fs::read(path).map(Some).map_err(|e| unreadable(path, e))
        }
        Some(_) => Err(unreadable(path, "not a regular file")),
        None => Ok(None),
    }
}
