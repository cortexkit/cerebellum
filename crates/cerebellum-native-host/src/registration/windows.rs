use super::{
    manifest_ownership, manifest_path_at, remove_owned_manifest, write_manifest_at,
    ManifestOwnership, NATIVE_HOST_NAME,
};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};

pub(super) fn register(executable: &Path) -> Result<PathBuf, String> {
    let path = write_manifest_at(&manifest_directory()?, executable)?;
    let key = registry_key();
    cerebellum_windows::set_current_user_default_string(
        OsStr::new(&key),
        chrome_path(&path).as_os_str(),
    )
    .map_err(|error| format!("could not set HKCU\\{key}: {error}"))?;
    Ok(path)
}

pub(super) fn unregister(executable_text: &str) -> Result<(), Vec<String>> {
    let path = manifest_directory()
        .and_then(|directory| manifest_path_at(&directory))
        .map_err(|error| vec![error])?;
    let ownership = manifest_ownership(&path, executable_text).map_err(|error| vec![error])?;
    if ownership == ManifestOwnership::Other {
        return Ok(());
    }

    let key = registry_key();
    let expected = chrome_path(&path);
    let mut errors = Vec::new();
    if let Err(error) =
        cerebellum_windows::remove_current_user_default_string(OsStr::new(&key), |value| {
            value == expected.as_os_str()
        })
    {
        errors.push(format!(
            "could not remove registration from HKCU\\{key}: {error}"
        ));
    }
    if ownership == ManifestOwnership::Owned {
        if let Err(error) = remove_owned_manifest(&path, executable_text) {
            errors.push(error);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn manifest_directory() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|path| !path.is_empty())
        .ok_or_else(|| "LOCALAPPDATA is unset".to_owned())?;
    Ok(PathBuf::from(base).join(r"CortexKit\cerebellum"))
}

fn registry_key() -> String {
    format!(r"Software\Google\Chrome\NativeMessagingHosts\{NATIVE_HOST_NAME}")
}

pub(super) fn chrome_path(path: &Path) -> PathBuf {
    if matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::VerbatimDisk(_)))
    {
        // Chrome's cmd.exe launch cannot use the extended drive path returned
        // by canonicalize. Preserve the rest of the path byte for byte in UTF-16.
        let units: Vec<_> = path.as_os_str().encode_wide().skip(4).collect();
        PathBuf::from(OsString::from_wide(&units))
    } else {
        path.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_only_the_extended_drive_prefix() {
        for (input, expected) in [
            (r"\\?\C:\CortexKit\hé.exe", r"C:\CortexKit\hé.exe"),
            (r"C:\CortexKit\host.exe", r"C:\CortexKit\host.exe"),
            (r"\\?\UNC\host\share\exe", r"\\?\UNC\host\share\exe"),
        ] {
            // Compare the actual string, not Path's normalized components.
            assert_eq!(chrome_path(Path::new(input)).as_os_str(), expected);
        }
    }
}
