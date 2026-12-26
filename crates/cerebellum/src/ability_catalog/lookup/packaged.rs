use std::{fs, io::ErrorKind, path::Path};

use cerebellum_ability::{
    package::{load_dir, Package, PackageError, PackageReason},
    Platform,
};

use super::{Absent, Lookup};

/// Look for the package `name` in a test's folder. The caller supplies the
/// validated lowercase parts of the name.
pub(super) fn resolve(
    folder: &Path,
    name: &str,
    parts: (&str, &str),
    platform: Platform,
) -> Lookup<Package, PackageError> {
    let package = match load(folder, parts) {
        Ok(Some(package)) => package,
        Ok(None) => return Lookup::Absent(Absent::new(name)),
        Err(error) => return Lookup::Failed(error),
    };
    let system = match platform {
        Platform::MacOs => "macos",
        Platform::Windows => "windows",
        Platform::Linux => "linux",
    };
    let supported = package.manifest()["platforms"]
        .as_array()
        .expect("validated platforms")
        .iter()
        .any(|platform| platform == system);
    if supported {
        Lookup::Available(package)
    } else {
        Lookup::NotOffered
    }
}

fn load(folder: &Path, (scope, package): (&str, &str)) -> Result<Option<Package>, PackageError> {
    // Only the applied catalog, not the fixture folder, can supply a
    // non-built-in first-party ability.
    if scope == "@cortexkit" {
        return Ok(None);
    }
    let scope = folder.join(scope);
    if !real_directory(&scope)? {
        return Ok(None);
    }
    let path = scope.join(package);
    if !real_directory(&path)? {
        return Ok(None);
    }
    load_dir(path).map(Some)
}

fn real_directory(path: &Path) -> Result<bool, PackageError> {
    let error = |reason| PackageError {
        field: String::new(),
        reason,
    };
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                // Junctions are reparse points, even when reported as directories.
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(error(PackageReason::EntryLink));
                }
            }
            if !metadata.is_dir() {
                return Err(error(PackageReason::EntryLink));
            }
            Ok(true)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(error(PackageReason::EntryMissing)),
    }
}
