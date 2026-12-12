use std::{fs, io::ErrorKind, path::Path};

use cerebellum_ability::{
    package::{load_dir, Package, PackageError, PackageReason},
    Platform,
};

pub(super) fn resolve(
    folder: &Path,
    scope: &str,
    package: &str,
    platform: Platform,
) -> Result<Option<Package>, PackageError> {
    // The caller supplies validated lowercase name parts. Only the applied catalog,
    // not the fixture folder, can supply a non-built-in first-party ability.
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

    let package = load_dir(path)?;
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
    Ok(supported.then_some(package))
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
