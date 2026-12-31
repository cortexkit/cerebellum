//! Read-only inspection of the notice store, including on builds that cannot run it.

use std::path::{Path, PathBuf};

use cerebellum_core::format_floor::{
    self, FloorError, FORMAT_FLOOR_FILE, MAIL_SOURCE_FORMAT, MAIL_SOURCE_TREE,
};

use super::progress_directory::Directory;

#[derive(Clone, Copy)]
pub(crate) enum ProgressDiagnosis {
    Damaged,
    Newer,
}

#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
pub(crate) fn inspect_progress(data_home: &Path) -> Vec<ProgressDiagnosis> {
    use super::batches;
    use ProgressDiagnosis::{Damaged, Newer};

    let tree = match Directory::open(&tree_path(data_home)) {
        Ok(Some(tree)) => tree,
        Ok(None) => return Vec::new(),
        Err(_) => return vec![Damaged],
    };
    if let Err(fault) = floor(&tree) {
        return vec![fault];
    }

    let (mut damaged, mut newer) = (false, false);
    let visited = tree.each_name(|name| {
        if !canonical_name(name) || (damaged && newer) {
            return;
        }
        match tree.read(name, batches::MAX_IMAGE_BYTES) {
            Ok(Some(bytes)) => match version(&bytes) {
                Err(Newer) => newer = true,
                Err(Damaged) => damaged = true,
                Ok(()) => damaged |= !batches::valid_image(&bytes),
            },
            Ok(None) => (), // An unassignment can remove the file during inspection.
            Err(_) => damaged = true,
        }
    });
    damaged |= visited.is_err();
    [damaged.then_some(Damaged), newer.then_some(Newer)]
        .into_iter()
        .flatten()
        .collect()
}

pub(super) fn version(bytes: &[u8]) -> Result<(), ProgressDiagnosis> {
    #[derive(serde::Deserialize)]
    struct Version {
        version: u64,
    }
    let Version { version } =
        serde_json::from_slice(bytes).map_err(|_| ProgressDiagnosis::Damaged)?;
    MAIL_SOURCE_FORMAT
        .refuse_newer(version)
        .map_err(|_| ProgressDiagnosis::Newer)
}

pub(super) fn canonical_name(name: &str) -> bool {
    name.strip_suffix(".json").is_some_and(|stem| {
        stem.len() == 64 && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

pub(super) fn tree_path(data_home: &Path) -> PathBuf {
    format_floor::module_directory(data_home).join(MAIL_SOURCE_TREE)
}

pub(super) fn floor(tree: &Directory) -> Result<Option<Vec<u8>>, ProgressDiagnosis> {
    const MAX_FLOOR_BYTES: usize = 64 * 1024;
    let existing = tree
        .read(FORMAT_FLOOR_FILE, MAX_FLOOR_BYTES)
        .map_err(|_| ProgressDiagnosis::Damaged)?;
    let prepared = format_floor::prepare_floor_bytes(
        Path::new(FORMAT_FLOOR_FILE),
        existing.as_deref(),
        MAIL_SOURCE_FORMAT,
    )
    .map_err(|error| match error {
        FloorError::NewerWriter { .. } => ProgressDiagnosis::Newer,
        _ => ProgressDiagnosis::Damaged,
    })?;
    Ok((existing.as_deref() != Some(prepared.as_slice())).then_some(prepared))
}
