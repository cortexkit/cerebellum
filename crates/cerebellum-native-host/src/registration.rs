//! Chrome native-messaging registration shared by the shipped command and the
//! development browser probe.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cerebellum_bridge_protocol::{EXTENSION_ORIGIN, NATIVE_HOST_NAME};
use serde_json::{json, Value};

use crate::browsers::HOST_MANIFEST_LOCATIONS;

#[cfg(windows)]
mod windows;

#[cfg(test)]
mod tests;

static TEMPORARY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, PartialEq, Eq)]
pub enum Registration {
    Registered(PathBuf),
    #[cfg(target_os = "macos")]
    ChromeNotOpened,
}

/// Register the canonical path of this running executable for the current user.
/// On Linux, returns the Google Chrome manifest path after writing both manifests.
#[cfg(not(target_os = "macos"))]
pub fn register_running_executable() -> Result<Registration, String> {
    #[cfg(target_os = "linux")]
    let [chrome, chromium] = linux_manifest_directories()?;
    #[cfg(not(any(target_os = "linux", windows)))]
    let home = std::env::var_os("HOME").ok_or_else(|| "HOME is unset".to_owned())?;
    let executable = running_executable()?;
    #[cfg(target_os = "linux")]
    {
        let chrome = write_manifest_at(&chrome, &executable)?;
        write_manifest_at(&chromium, &executable)?;
        Ok(Registration::Registered(chrome))
    }
    #[cfg(windows)]
    return windows::register(&executable).map(Registration::Registered);
    #[cfg(not(any(target_os = "linux", windows)))]
    write_manifest(Path::new(&home), &executable).map(Registration::Registered)
}

/// Defer until Chrome itself has created its protected application-support directory.
#[cfg(target_os = "macos")]
pub fn register_running_executable() -> Result<Registration, String> {
    let home = std::env::var_os("HOME").ok_or_else(|| "HOME is unset".to_owned())?;
    let directory = home_manifest_directory(Path::new(&home))?;
    let chrome = directory.parent().expect("Chrome's manifest subdirectory");
    reject_symlinks(chrome)?;
    match fs::symlink_metadata(chrome) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Registration::ChromeNotOpened);
        }
        Err(error) => return Err(format!("could not inspect {chrome:?}: {error}")),
        Ok(_) => {}
    }
    write_manifest_in(&directory, &running_executable()?, false).map(Registration::Registered)
}

/// Remove this running executable's registrations, reporting each location that failed.
pub fn unregister_running_executable() -> Result<(), Vec<String>> {
    let executable = running_executable().map_err(|error| vec![error])?;
    let executable_text = manifest_executable_text(&executable).map_err(|error| vec![error])?;
    #[cfg(windows)]
    return windows::unregister(&executable_text);

    #[cfg(not(windows))]
    {
        #[cfg(target_os = "linux")]
        let directories = linux_manifest_directories().map_err(|error| vec![error])?;
        #[cfg(not(target_os = "linux"))]
        let directories = {
            let home = std::env::var_os("HOME").ok_or_else(|| vec!["HOME is unset".to_owned()])?;
            [home_manifest_directory(Path::new(&home)).map_err(|error| vec![error])?]
        };
        let errors: Vec<_> = directories
            .iter()
            .filter_map(|directory| {
                manifest_path_at(directory)
                    .and_then(|path| remove_owned_manifest(&path, &executable_text))
                    .err()
            })
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn running_executable() -> Result<PathBuf, String> {
    std::env::current_exe()
        .map_err(|error| format!("could not locate the running executable: {error}"))
}

#[cfg(target_os = "linux")]
fn linux_manifest_directories() -> Result<[PathBuf; 2], String> {
    let nonempty = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let base = nonempty("CHROME_CONFIG_HOME")
        .or_else(|| nonempty("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| nonempty("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| "HOME is unset".to_owned())?;
    Ok([
        base.join("google-chrome/NativeMessagingHosts"),
        base.join("chromium/NativeMessagingHosts"),
    ])
}

/// Write Chrome's manifest below an explicit home directory.
pub fn write_manifest(home: &Path, executable: &Path) -> Result<PathBuf, String> {
    write_manifest_at(&home_manifest_directory(home)?, executable)
}

fn home_manifest_directory(home: &Path) -> Result<PathBuf, String> {
    if !home.is_absolute() {
        return Err("HOME must be an absolute path".into());
    }
    let mut enabled = HOST_MANIFEST_LOCATIONS
        .iter()
        .filter(|location| location.enabled);
    let chrome = enabled
        .next()
        .ok_or_else(|| "no browser manifest destination is enabled".to_owned())?;
    if enabled.next().is_some() {
        return Err("more than one browser manifest destination is enabled".into());
    }
    Ok(home.join(chrome.home_relative_directory))
}

fn manifest_executable_text(executable: &Path) -> Result<String, String> {
    let executable = fs::canonicalize(executable).map_err(|error| {
        format!("could not canonicalize host executable {executable:?}: {error}")
    })?;
    if !executable.is_absolute() || !executable.is_file() {
        return Err("the canonical host executable must be an absolute regular file".into());
    }
    #[cfg(windows)]
    let executable = windows::chrome_path(&executable);
    executable
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| "host executable path is not valid UTF-8".to_owned())
}

fn manifest_path_at(directory: &Path) -> Result<PathBuf, String> {
    if !directory.is_absolute() {
        return Err("manifest directory must be absolute".into());
    }
    Ok(directory.join(format!("{NATIVE_HOST_NAME}.json")))
}

/// Write a manifest in an explicit directory.
pub fn write_manifest_at(directory: &Path, executable: &Path) -> Result<PathBuf, String> {
    write_manifest_in(directory, executable, true)
}

fn write_manifest_in(
    directory: &Path,
    executable: &Path,
    create_parents: bool,
) -> Result<PathBuf, String> {
    if !directory.is_absolute() || !executable.is_absolute() {
        return Err("manifest directory and host executable must be absolute".into());
    }
    let path = manifest_path_at(directory)?;
    let executable_text = manifest_executable_text(executable)?;
    let manifest = json!({
        "name": NATIVE_HOST_NAME,
        "description": "CortexKit Chrome bridge",
        "path": executable_text,
        "type": "stdio",
        "allowed_origins": [EXTENSION_ORIGIN],
    });
    let mut bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| format!("could not encode the Chrome manifest: {error}"))?;
    bytes.push(b'\n');

    reject_symlinks(&path)?;
    if read_safe_existing(&path)?.as_deref() == Some(bytes.as_slice()) {
        return Ok(path);
    }

    let mut builder = fs::DirBuilder::new();
    // On macOS Chrome's folder must not be re-created if it disappears after the check.
    builder.recursive(create_parents);
    #[cfg(unix)]
    builder.mode(0o700);
    if let Err(error) = builder.create(directory) {
        if create_parents
            || error.kind() != std::io::ErrorKind::AlreadyExists
            || !directory.is_dir()
        {
            return Err(format!(
                "could not create manifest directory {directory:?}: {error}"
            ));
        }
    }
    // Check again after creating parents: no pre-existing component may redirect
    // the manifest into another browser profile or another location.
    reject_symlinks(directory)?;

    let (mut file, mut temporary) = create_temporary(directory)?;
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|error| {
            format!(
                "could not make temporary manifest {:?} private: {error}",
                temporary.path
            )
        })?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            format!(
                "could not write temporary manifest {:?}: {error}",
                temporary.path
            )
        })?;
    drop(file);

    // A link introduced while the temporary file was written must still be
    // refused. Rename never follows a target symlink, but refusing it preserves
    // the existing path rather than silently replacing somebody else's link.
    let current = read_safe_existing(&path)?;
    if current.as_deref() == Some(bytes.as_slice()) {
        return Ok(path);
    }
    fs::rename(&temporary.path, &path).map_err(|error| {
        format!(
            "could not atomically replace manifest {path:?} from {:?}: {error}",
            temporary.path
        )
    })?;
    temporary.cleanup = false;
    Ok(path)
}

#[derive(PartialEq, Eq)]
enum ManifestOwnership {
    Missing,
    Owned,
    Other,
}

fn manifest_ownership(path: &Path, executable_text: &str) -> Result<ManifestOwnership, String> {
    reject_symlinks(path)?;
    let Some(bytes) = read_safe_existing(path)? else {
        return Ok(ManifestOwnership::Missing);
    };
    let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(ManifestOwnership::Other);
    };
    if manifest.get("name").and_then(Value::as_str) == Some(NATIVE_HOST_NAME)
        && manifest.get("path").and_then(Value::as_str) == Some(executable_text)
    {
        Ok(ManifestOwnership::Owned)
    } else {
        Ok(ManifestOwnership::Other)
    }
}

fn remove_owned_manifest(path: &Path, executable_text: &str) -> Result<(), String> {
    if manifest_ownership(path, executable_text)? == ManifestOwnership::Owned {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("could not remove manifest {path:?}: {error}")),
        }
    }
    Ok(())
}

fn reject_symlinks(path: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!("refusing symlink {current:?}"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("could not inspect {current:?}: {error}")),
        }
    }
    Ok(())
}

fn read_safe_existing(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(format!("refusing symlink manifest {path:?}"));
            }
            if !metadata.file_type().is_file() {
                return Err(format!("refusing non-regular manifest {path:?}"));
            }
            #[cfg(unix)]
            if metadata.nlink() != 1 {
                return Err(format!(
                    "refusing manifest with more than one link {path:?}"
                ));
            }
            fs::read(path)
                .map(Some)
                .map_err(|error| format!("could not read existing manifest {path:?}: {error}"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "could not inspect existing manifest {path:?}: {error}"
        )),
    }
}

fn create_temporary(directory: &Path) -> Result<(File, TemporaryManifest), String> {
    for _ in 0..100 {
        let sequence = TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            ".{NATIVE_HOST_NAME}.{}.{}.tmp",
            std::process::id(),
            sequence
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        match options.open(&path) {
            Ok(file) => {
                return Ok((
                    file,
                    TemporaryManifest {
                        path,
                        cleanup: true,
                    },
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "could not create temporary manifest {path:?}: {error}"
                ));
            }
        }
    }
    Err(format!(
        "could not allocate a temporary manifest in {directory:?}"
    ))
}

struct TemporaryManifest {
    path: PathBuf,
    cleanup: bool,
}

impl Drop for TemporaryManifest {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = fs::remove_file(&self.path);
        }
    }
}
