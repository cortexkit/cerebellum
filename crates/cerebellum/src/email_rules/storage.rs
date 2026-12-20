use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use cerebellum_core::format_floor::{read_floors, FormatFloor};
use serde::{Deserialize, Serialize};

use super::{random_id, Error, Rule, FORMAT};

pub(super) enum Storage {
    Memory,
    Filesystem { path: PathBuf, floor: FormatFloor },
    Unavailable,
}

/// The new rows are visible, but their directory entry may not be durable.
pub(super) struct Published {
    pub(super) directory_sync: Result<(), Error>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u64,
    rules: Vec<Rule>,
}

impl Storage {
    pub(super) fn governing(path: PathBuf) -> Self {
        let floor = FormatFloor::governing(&path);
        if floor.path().is_none() {
            return Self::Unavailable;
        }
        Self::Filesystem { path, floor }
    }

    pub(super) fn read(&self, memory: &[Rule]) -> Result<(Vec<Rule>, bool), Error> {
        let (path, floor) = match self {
            Self::Memory => return Ok((memory.to_vec(), true)),
            Self::Unavailable => return Err(Error::Unavailable),
            Self::Filesystem { path, floor } => (path, floor),
        };
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(Error::Unavailable),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let floor = floor.path().ok_or(Error::Unavailable)?;
                let floors = read_floors(floor).map_err(|_| Error::Unavailable)?;
                if floors.contains_key(FORMAT.name) {
                    return Err(Error::Unavailable);
                }
                return Ok((Vec::new(), false));
            }
            Err(_) => return Err(Error::Unavailable),
        }
        let bytes = fs::read(path).map_err(|_| Error::Unavailable)?;
        let document: Document = serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        if document.version != FORMAT.version {
            return Err(Error::Unavailable);
        }
        let mut ids = HashSet::new();
        if !document
            .rules
            .iter()
            .all(|row| row.valid() && ids.insert(&row.rule_id))
        {
            return Err(Error::Unavailable);
        }
        Ok((document.rules, true))
    }

    pub(super) fn write(
        &self,
        memory: &mut Vec<Rule>,
        rules: Vec<Rule>,
        present: bool,
    ) -> Result<Published, Error> {
        let (path, floor) = match self {
            Self::Memory => {
                *memory = rules;
                return Ok(Published {
                    directory_sync: Ok(()),
                });
            }
            Self::Unavailable => return Err(Error::Unavailable),
            Self::Filesystem { path, floor } => (path, floor),
        };
        if !present {
            // Until the empty store is durable, a missing file still means
            // fresh state. After the floor is raised it means data was lost.
            publish(path, Vec::new())?.directory_sync?;
        }
        floor.raise(FORMAT).map_err(|_| Error::Unavailable)?;
        publish(path, rules)
    }

    pub(super) fn sync_present_store(&self) -> Result<(), Error> {
        match self {
            Self::Filesystem { path, .. } if cfg!(unix) => sync_parent(path),
            Self::Memory | Self::Filesystem { .. } => Ok(()),
            Self::Unavailable => Err(Error::Unavailable),
        }
    }
}

fn publish(path: &Path, rules: Vec<Rule>) -> Result<Published, Error> {
    let bytes = serde_json::to_vec_pretty(&Document {
        version: FORMAT.version,
        rules,
    })
    .map_err(|_| Error::Unavailable)?;
    let directory = path.parent().ok_or(Error::Unavailable)?;
    cerebellum_core::private_fs::create_dir_all(directory).map_err(|_| Error::Unavailable)?;
    let temp = directory.join(random_id(".email-rules-")?);
    let mut file =
        cerebellum_core::private_fs::create_new_file(&temp).map_err(|_| Error::Unavailable)?;
    let written = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        // The rename makes the new rows visible. Syncing the directory makes
        // the rename durable, separately from syncing the staged file above.
        fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(Error::Unavailable);
    }
    Ok(Published {
        directory_sync: sync_parent(path),
    })
}

fn sync_parent(path: &Path) -> Result<(), Error> {
    #[cfg(all(test, unix))]
    if FAIL_NEXT_DIRECTORY_SYNC.with(|target| {
        let mut target = target.borrow_mut();
        target.as_deref() == Some(path) && target.take().is_some()
    }) {
        return Err(Error::Unavailable);
    }
    let directory = path.parent().ok_or(Error::Unavailable)?;
    let synced = File::open(directory).and_then(|dir| dir.sync_all());
    if cfg!(unix) {
        synced.map_err(|_| Error::Unavailable)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
thread_local! {
    static FAIL_NEXT_DIRECTORY_SYNC: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, unix))]
pub(crate) fn fail_next_directory_sync(path: &Path) {
    FAIL_NEXT_DIRECTORY_SYNC.with(|target| target.replace(Some(path.to_owned())));
}
