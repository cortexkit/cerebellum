//! Read a packaged process for the platform-neutral package check.
//!
//! Every reading here comes from the retained process handle, the current
//! user's registration of the package that handle names, or directory handles
//! opened without following reparse points. The order of the checks and the
//! refusals live in `identity::packaged`.

use super::console_logon::ConsoleLogon;
use super::{
    check_process_object, current_generation, image_name, mapped_id, remaining, IdentityError,
    LiveIdentity, PackagePublisher, HELD_CATALOG_PROVEN,
};
use crate::platform::windows::identity::packaged::{
    claimed_principal, file_read_error, verify_package, HandlePackage, Location, PackageCheckError,
    PackageReads, PackageRefusal, Registration,
};
use crate::platform::windows::identity::{protected_surface, shell_image};
use cerebellum_windows::identity::{read_dos_path, DosPathReading};
use cerebellum_windows::{
    current_user_package_registration, desk_note, lock_image_file, machine_package_volume_roots,
    retain_image_process, system_windows_directory, FileIdentity, LockedImageFile,
    RetainedProcessHandle,
};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Read and verify the package identity of `limited`. `Ok(None)` means the
/// process has no package identity and is read as a classic program; a
/// packaged process is either verified or refused, never read as classic.
pub(super) fn read(
    limited: &RetainedProcessHandle,
    deadline: Instant,
) -> Result<Option<LiveIdentity>, IdentityError> {
    let packaged = limited
        .package_full_name()
        .map_err(|_| IdentityError::ReadingUnavailable)?
        .is_some();
    if !packaged {
        return Ok(None);
    }
    // Shell surfaces such as the Start menu are packaged too; they stay
    // blocked before any package reading starts.
    let path = limited
        .image_path()
        .map_err(|_| IdentityError::ReadingUnavailable)?;
    let image_name = image_name(&path)?;
    if shell_image(&image_name) {
        return Err(IdentityError::Shell);
    }
    let mut reads = LiveReads {
        limited,
        deadline,
        image_path: path.clone(),
        handle: None,
        installed_path: None,
        mutable_path: None,
        image: None,
    };
    let result = verify_package(&mut reads);
    // Sign-in, lock and protection surfaces stay blocked whether or not the
    // package verified, like the shell images above.
    let claimed = reads.handle.as_ref().and_then(claimed_principal);
    let protected = match &result {
        Ok(Some(verified)) => protected_surface(&verified.principal),
        _ => claimed.as_ref().is_some_and(protected_surface),
    };
    if protected {
        return Err(IdentityError::Shell);
    }
    desk_note!(
        "running.package_owner",
        "pid={} package_check={:?}",
        limited.pid(),
        result.as_ref().map(|verified| verified.is_some())
    );
    let verified = match result {
        Ok(Some(verified)) => verified,
        Ok(None) => return Err(IdentityError::ReadingUnavailable),
        Err(PackageCheckError::Refused(refusal)) => {
            return Err(IdentityError::Package { refusal, claimed })
        }
        Err(PackageCheckError::Unreadable) => return Err(IdentityError::ReadingUnavailable),
        Err(PackageCheckError::ProcessChanged) => return Err(IdentityError::ProcessChanged),
        Err(PackageCheckError::Deadline) => return Err(IdentityError::Deadline),
    };
    let display_name = if verified.display_name.trim().is_empty() {
        image_name.clone()
    } else {
        verified.display_name
    };
    Ok(Some(LiveIdentity {
        principal: verified.principal,
        image_path: path,
        image_name,
        original_filename: None,
        display_name,
        generation: verified.generation,
        session_writable: false,
        package: Some(PackagePublisher {
            publisher: verified.publisher,
            publisher_display_name: verified.publisher_display_name,
            signature_kind: verified.signature_kind,
        }),
    }))
}

struct HeldImage {
    file: LockedImageFile,
    mapping: RetainedProcessHandle,
    mapped: FileIdentity,
    chain: Vec<FileIdentity>,
}

struct LiveReads<'a> {
    limited: &'a RetainedProcessHandle,
    deadline: Instant,
    image_path: PathBuf,
    handle: Option<HandlePackage>,
    installed_path: Option<PathBuf>,
    mutable_path: Option<PathBuf>,
    image: Option<HeldImage>,
}

fn check_error(error: IdentityError) -> PackageCheckError {
    match error {
        IdentityError::Deadline | IdentityError::ImageHashDeadline => PackageCheckError::Deadline,
        IdentityError::ProcessChanged => PackageCheckError::ProcessChanged,
        _ => PackageCheckError::Unreadable,
    }
}

fn time_left(deadline: Instant) -> Result<(), PackageCheckError> {
    remaining(deadline).map(drop).map_err(check_error)
}

fn file_error(error: &io::Error) -> PackageCheckError {
    file_read_error(error.raw_os_error())
}

/// The DOS form `read_dos_path` accepts: a drive-letter path without a
/// verbatim prefix or a trailing separator (except a drive root).
fn dos_form(path: &Path) -> Result<String, PackageCheckError> {
    let value = path.to_str().ok_or(PackageCheckError::Unreadable)?;
    let value = value.strip_prefix(r"\\?\").unwrap_or(value);
    let value = if value.len() > 3 {
        value.strip_suffix('\\').unwrap_or(value)
    } else {
        value
    };
    if !matches!(value.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic()) {
        return Err(PackageCheckError::Unreadable);
    }
    Ok(value.to_owned())
}

/// The identities of a directory's whole chain, the drive root first. A
/// reparse point anywhere in the chain proves nothing.
fn directory_chain(path: &Path) -> Result<Vec<FileIdentity>, PackageCheckError> {
    let reading: DosPathReading = read_dos_path(&dos_form(path)?).map_err(|e| file_error(&e))?;
    if reading.normalized.is_none() || !reading.is_directory || reading.identities.is_empty() {
        return Err(PackageCheckError::Unreadable);
    }
    Ok(reading.identities)
}

fn package_roots() -> (Vec<FileIdentity>, bool) {
    let mut roots = Vec::new();
    let mut complete = true;
    let mut add = |path: io::Result<PathBuf>| match path
        .map_err(|_| PackageCheckError::Unreadable)
        .and_then(|path| directory_chain(&path))
    {
        Ok(chain) => roots.extend(chain.last().copied()),
        Err(_) => complete = false,
    };
    match machine_package_volume_roots() {
        Ok(volumes) => volumes.into_iter().for_each(|path| add(Ok(path))),
        Err(error) => add(Err(error)),
    }
    match system_windows_directory() {
        Ok(windows) => {
            add(Ok(windows.join("SystemApps")));
            add(Ok(windows));
        }
        Err(error) => add(Err(error)),
    }
    (roots, complete)
}

impl PackageReads for LiveReads<'_> {
    type Id = FileIdentity;

    fn start_time(&mut self) -> Result<u64, PackageCheckError> {
        current_generation(self.limited).map_err(check_error)
    }

    fn handle_package(&mut self) -> Result<Option<HandlePackage>, PackageCheckError> {
        let Some(full_name) = self
            .limited
            .package_full_name()
            .map_err(|_| PackageCheckError::Unreadable)?
        else {
            return Ok(None);
        };
        let application_user_model_id = self
            .limited
            .application_user_model_id()
            .map_err(|_| PackageCheckError::Unreadable)?
            .ok_or(PackageCheckError::Unreadable)?;
        let handle = HandlePackage {
            full_name,
            application_user_model_id,
        };
        self.handle = Some(handle.clone());
        Ok(Some(handle))
    }

    fn registration(&mut self, full_name: &str) -> Result<Registration, PackageCheckError> {
        time_left(self.deadline)?;
        let facts = current_user_package_registration(full_name)
            .map_err(|_| PackageCheckError::Unreadable)?;
        self.installed_path = Some(facts.installed_path.clone());
        self.mutable_path = facts.mutable_path.clone();
        Ok(Registration {
            full_name: facts.full_name,
            family: facts.family,
            publisher: facts.publisher,
            display_name: facts.display_name,
            publisher_display_name: facts.publisher_display_name,
            signature_kind: facts.signature_kind,
            development_mode: facts.development_mode,
            status_ok: facts.status_ok,
            external_location: !facts.external_paths.is_empty(),
            mutable_location: facts.mutable_path.is_some(),
        })
    }

    fn location(
        &mut self,
        registration: &Registration,
    ) -> Result<Location<FileIdentity>, PackageCheckError> {
        time_left(self.deadline)?;
        let (roots, roots_complete) = package_roots();
        let installed = self
            .installed_path
            .clone()
            .ok_or(PackageCheckError::Unreadable)?;
        let install_chain = directory_chain(&installed)?;
        time_left(self.deadline)?;
        // Hold the image the process maps, then walk its folders from the
        // held file rather than from the path name.
        let file = lock_image_file(&self.image_path).map_err(|e| file_error(&e))?;
        let mapping =
            retain_image_process(self.limited.pid()).map_err(|_| PackageCheckError::Unreadable)?;
        check_process_object(self.limited, &mapping).map_err(check_error)?;
        let mapped = mapped_id(&mapping, &file).map_err(check_error)?;
        let chain = file
            .device_namespace()
            .map_err(|e| file_error(&e))?
            .ancestor_identities()
            .map_err(|e| file_error(&e))?;
        let mutable_directory = if registration.mutable_location {
            let mutable = self
                .mutable_path
                .clone()
                .ok_or(PackageCheckError::Unreadable)?;
            directory_chain(&mutable)?.last().copied()
        } else {
            None
        };
        let image_chain = chain.clone();
        self.image = Some(HeldImage {
            file,
            mapping,
            mapped,
            chain,
        });
        Ok(Location {
            roots,
            roots_complete,
            install_chain,
            image_chain,
            mutable_directory,
        })
    }

    fn files_writable(&mut self, install_index: usize) -> Result<bool, PackageCheckError> {
        time_left(self.deadline)?;
        let image = self.image.as_ref().ok_or(PackageCheckError::Unreadable)?;
        let logon = ConsoleLogon::read(self.deadline, HELD_CATALOG_PROVEN).map_err(check_error)?;
        let namespace = image.file.device_namespace().map_err(|e| file_error(&e))?;
        // The folders checked must be the folders the location step compared.
        if namespace
            .ancestor_identities()
            .map_err(|e| file_error(&e))?
            != image.chain
        {
            return Err(PackageCheckError::ProcessChanged);
        }
        let writable = logon
            .package_namespace_writable(&namespace, install_index)
            .map_err(check_error)?
            .ok_or(PackageCheckError::Refused(PackageRefusal::FilesUnreadable))?;
        logon.recheck().map_err(check_error)?;
        if mapped_id(&image.mapping, &image.file).map_err(check_error)? != image.mapped {
            return Err(PackageCheckError::ProcessChanged);
        }
        Ok(writable)
    }
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
pub(super) fn trace_window_owners(numbers: &[u32], deadline: Instant) {
    use cerebellum_windows::{retain_process_handle_for_image, window_owner};
    if cerebellum_windows::desk_trace::Context::capture().is_none() {
        return;
    }
    let mut seen = std::collections::BTreeSet::new();
    for &number in numbers {
        if Instant::now() >= deadline {
            desk_note!("running.package_owner", "owner trace incomplete: deadline");
            return;
        }
        match window_owner(number) {
            Ok((pid, _)) if seen.insert(pid) => match retain_process_handle_for_image(pid) {
                Ok(process) => {
                    let _ = read(&process, deadline);
                }
                Err(error) => desk_note!(
                    "running.package_owner",
                    "pid={pid} package_check=blocked open_error={error:?}"
                ),
            },
            Ok(_) => (),
            Err(error) => desk_note!(
                "running.package_owner",
                "hwnd={number} pid=unreadable package_check=blocked owner_error={error:?}"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_package_paths_take_the_plain_drive_form() {
        for (input, expected) in [
            (
                r"\\?\C:\Program Files\WindowsApps\",
                r"C:\Program Files\WindowsApps",
            ),
            (r"C:\Windows\SystemApps", r"C:\Windows\SystemApps"),
            (r"C:\", r"C:\"),
            (r"\\?\C:\", r"C:\"),
        ] {
            assert_eq!(dos_form(Path::new(input)).unwrap(), expected, "{input}");
        }
        for input in [
            r"\\?\Volume{0}\WindowsApps",
            r"%ProgramFiles%\WindowsApps",
            r"relative",
        ] {
            assert_eq!(
                dos_form(Path::new(input)),
                Err(PackageCheckError::Unreadable),
                "{input}"
            );
        }
    }

    #[test]
    fn windows_package_roots_include_the_windows_folder() {
        let (roots, _) = package_roots();
        let windows = directory_chain(&system_windows_directory().unwrap()).unwrap();
        assert!(roots.contains(windows.last().unwrap()));
    }
}
