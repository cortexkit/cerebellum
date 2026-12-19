//! Read a packaged process for the platform-neutral package check.
//!
//! Every reading here comes from the retained process handle or from the
//! current user's registration of the package that handle names, as Windows'
//! package manager records it. The package's install files are never opened:
//! Windows keeps the Store's `WindowsApps` folder unreadable to ordinary
//! programs. The order of the checks and the refusals live in
//! `identity::packaged`.

use super::console_logon::ConsoleLogon;
use super::{
    current_generation, image_name, remaining, IdentityError, LiveIdentity, PackagePublisher,
    HELD_CATALOG_PROVEN,
};
use crate::platform::windows::identity::packaged::{
    claimed_principal, verify_package, HandlePackage, PackageCheckError, PackageReads, Registration,
};
use crate::platform::windows::identity::{protected_surface, shell_image};
use cerebellum_windows::{
    current_user_package_registration, desk_note, desk_step, long_path_name, RetainedProcessHandle,
};
use std::time::Instant;

/// Read and verify the package identity of `limited`. `Ok(None)` means the
/// process has no package identity and is read as a classic program; a
/// packaged process is either verified or refused, never read as classic.
pub(super) fn read(
    limited: &RetainedProcessHandle,
    deadline: Instant,
) -> Result<Option<LiveIdentity>, IdentityError> {
    let packaged = desk_step!("package.GetPackageFullName", limited.package_full_name())
        .map_err(|_| IdentityError::ReadingUnavailable)?
        .is_some();
    if !packaged {
        return Ok(None);
    }
    // Shell surfaces such as the Start menu are packaged too; they stay
    // blocked before any package reading starts.
    let path = desk_step!("package.QueryFullProcessImageNameW", limited.image_path())
        .map_err(|_| IdentityError::ReadingUnavailable)?;
    let image_name = image_name(&path)?;
    if shell_image(&image_name) {
        return Err(IdentityError::Shell);
    }
    let mut reads = LiveReads {
        limited,
        deadline,
        handle: None,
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

struct LiveReads<'a> {
    limited: &'a RetainedProcessHandle,
    deadline: Instant,
    handle: Option<HandlePackage>,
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

impl PackageReads for LiveReads<'_> {
    fn start_time(&mut self) -> Result<u64, PackageCheckError> {
        desk_step!("package.start_time", current_generation(self.limited)).map_err(check_error)
    }

    fn handle_package(&mut self) -> Result<Option<HandlePackage>, PackageCheckError> {
        let Some(full_name) = desk_step!(
            "package.GetPackageFullName",
            self.limited.package_full_name()
        )
        .map_err(|_| PackageCheckError::Unreadable)?
        else {
            return Ok(None);
        };
        let application_user_model_id = desk_step!(
            "package.GetApplicationUserModelId",
            self.limited.application_user_model_id()
        )
        .map_err(|_| PackageCheckError::Unreadable)?
        .ok_or(PackageCheckError::Unreadable)?;
        desk_note!(
            "package.handle",
            "full_name={full_name} aumid={application_user_model_id}"
        );
        let handle = HandlePackage {
            full_name,
            application_user_model_id,
        };
        // The first reading names a refused package; the check only compares
        // a later reading with it.
        self.handle.get_or_insert_with(|| handle.clone());
        Ok(Some(handle))
    }

    fn registration(&mut self, full_name: &str) -> Result<Registration, PackageCheckError> {
        time_left(self.deadline)?;
        let facts = desk_step!(
            "package.registration",
            current_user_package_registration(full_name)
        )
        .map_err(|_| PackageCheckError::Unreadable)?;
        // A package that is not Store- or System-signed can live in the
        // person's own folders, so its install path stays out of the trace.
        desk_note!(
            "package.registration",
            "full_name={} family={} signature_kind={} development_mode={} status_ok={} installed={} mutable={:?} external_paths={}",
            facts.full_name,
            facts.family,
            facts.signature_kind,
            facts.development_mode,
            facts.status_ok,
            if matches!(
                facts.signature_kind,
                crate::platform::windows::identity::packaged::SIGNATURE_KIND_STORE
                    | crate::platform::windows::identity::packaged::SIGNATURE_KIND_SYSTEM
            ) {
                format!("{:?} effective={:?}", facts.installed_path, facts.effective_path)
            } else {
                "(not shown)".to_owned()
            },
            facts.mutable_path.is_some(),
            facts.external_paths.len()
        );
        // The registration's paths come from Windows' text fields, so they
        // are always valid Unicode.
        let path_text = |path: &std::path::Path| {
            path.to_str()
                .map(str::to_owned)
                .ok_or(PackageCheckError::Unreadable)
        };
        let installed_path = path_text(&facts.installed_path)?;
        let effective_path = facts.effective_path.as_deref().map(path_text).transpose()?;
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
            installed_path,
            effective_path,
        })
    }

    fn image_path(&mut self) -> Result<String, PackageCheckError> {
        let path = desk_step!(
            "package.QueryFullProcessImageNameW",
            self.limited.image_path()
        )
        .map_err(|_| PackageCheckError::Unreadable)?;
        // A path that is not valid Unicode is never compared after a lossy
        // conversion, which could make two different paths equal.
        path.into_os_string()
            .into_string()
            .map_err(|_| PackageCheckError::Unreadable)
    }

    fn long_path(&mut self, path: &str) -> Result<String, PackageCheckError> {
        time_left(self.deadline)?;
        desk_step!("package.GetLongPathNameW", long_path_name(path))
            .map_err(|_| PackageCheckError::Unreadable)
    }

    fn console_logon(&mut self) -> Result<(), PackageCheckError> {
        time_left(self.deadline)?;
        let logon = desk_step!(
            "package.ConsoleLogon::read",
            ConsoleLogon::read(self.deadline, HELD_CATALOG_PROVEN)
        )
        .map_err(check_error)?;
        desk_step!("package.ConsoleLogon::recheck", logon.recheck()).map_err(check_error)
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
