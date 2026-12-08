use std::{
    ffi::OsStr,
    fs::{self, File, Metadata},
    io::Read,
    path::Path,
};

use super::{invalid, PackageError, PackageReason::*, MAX_MANIFEST_BYTES};

const MAX_DIRECTORY_BYTES: u64 = 10 * 1024 * 1024;
const MANIFEST: &str = "ability.json";
const MODULE: &str = "module.wasm";

pub(super) fn read(dir: &Path) -> Result<(Vec<u8>, Vec<u8>), PackageError> {
    if !present(fs::symlink_metadata(dir))?.is_dir() {
        return Err(invalid("", EntryLink));
    }
    for entry in present(fs::read_dir(dir))? {
        let name = present(entry)?.file_name();
        if name != OsStr::new(MANIFEST) && name != OsStr::new(MODULE) {
            return Err(invalid("", EntryExtra));
        }
    }

    let manifest = dir.join(MANIFEST);
    let module = dir.join(MODULE);
    let manifest_size = regular(present(fs::symlink_metadata(&manifest))?)?;
    let module_size = regular(present(fs::symlink_metadata(&module))?)?;
    if manifest_size > MAX_MANIFEST_BYTES
        || manifest_size.saturating_add(module_size) > MAX_DIRECTORY_BYTES
    {
        return Err(invalid("", TooLarge));
    }

    // Files can grow after the metadata check, so cap the reads themselves.
    let manifest = read_at_most(&manifest, MAX_MANIFEST_BYTES)?;
    let module = read_at_most(&module, MAX_DIRECTORY_BYTES - manifest.len() as u64)?;
    Ok((manifest, module))
}

fn present<T>(result: std::io::Result<T>) -> Result<T, PackageError> {
    result.map_err(|_| invalid("", EntryMissing))
}

fn regular(metadata: Metadata) -> Result<u64, PackageError> {
    if !metadata.is_file() {
        return Err(invalid("", EntryLink));
    }
    Ok(metadata.len())
}

fn read_at_most(path: &Path, limit: u64) -> Result<Vec<u8>, PackageError> {
    let file = present(File::open(path))?;
    let size = regular(present(file.metadata())?)?;
    if size > limit {
        return Err(invalid("", TooLarge));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    present(file.take(limit + 1).read_to_end(&mut bytes))?;
    if bytes.len() as u64 > limit {
        return Err(invalid("", TooLarge));
    }
    Ok(bytes)
}
