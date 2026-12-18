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
    ) -> Result<(), Error> {
        let (path, floor) = match self {
            Self::Memory => {
                *memory = rules;
                return Ok(());
            }
            Self::Unavailable => return Err(Error::Unavailable),
            Self::Filesystem { path, floor } => (path, floor),
        };
        if !present {
            // Until the empty store is durable, a missing file still means
            // fresh state. After the floor is raised it means data was lost.
            publish(path, Vec::new(), true)?;
        }
        floor.raise(FORMAT).map_err(|_| Error::Unavailable)?;
        publish(path, rules, false)
    }
}

fn publish(path: &Path, rules: Vec<Rule>, initializing: bool) -> Result<(), Error> {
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
        // A failed write must not expose any of the new rows. Publishing the
        // staged bytes by rename is the point at which the write takes effect.
        fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(Error::Unavailable);
    }
    // On Unix, initialization must sync the directory entry before raising
    // the floor. After a successful row rename, reporting a sync failure as
    // a refused write would misrepresent rows that are already visible.
    let synced = File::open(directory).and_then(|dir| dir.sync_all());
    if cfg!(unix) && initializing {
        synced.map_err(|_| Error::Unavailable)?;
    }
    Ok(())
}
