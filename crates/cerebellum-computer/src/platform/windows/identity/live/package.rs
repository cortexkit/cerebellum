//! Read a packaged process for the platform-neutral package check.
//!
//! Every reading here comes from the retained process handle or from the
//! current user's registration of the package that handle names, as Windows'
//! package manager records it. The package's install files are opened only for
//! their attributes: Windows keeps the Store's `WindowsApps` folder unreadable
//! to ordinary programs. The order of the checks and the refusals live in
//! `identity::packaged`.

use super::console_logon::ConsoleLogon;
use super::{
    current_generation, image_name, remaining, HeldLogon, IdentityError, LiveIdentity,
    PackagePublisher, Recheck, HELD_CATALOG_PROVEN,
};
use crate::platform::windows::identity::bounded::{
    frame_host, reprove_until, runs_frame_host_until, RecordReads, Worker,
};
use crate::platform::windows::identity::installed_program::{on_local_volume, ProgramNames};
use crate::platform::windows::identity::packaged::{
    claimed_principal, verify_package, HandlePackage, PackageCheckError, PackageReads, Registration,
};
use crate::platform::windows::identity::{protected_surface, shell_image};
use cerebellum_windows::{
    current_user_package_registration, desk_note, desk_step, open_machine_folder, open_native_file,
    system_windows_directory, RetainedProcessHandle,
};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Read and verify the package identity of `limited`. `Ok(None)` means the
/// process has no package identity and is read as a classic program; a
/// packaged process is either verified or refused, never read as classic.
pub(super) fn read(
    limited: &RetainedProcessHandle,
    deadline: Instant,
    logon: &mut HeldLogon<ConsoleLogon>,
) -> Result<Option<LiveIdentity>, IdentityError> {
    let packaged = desk_step!("package.GetPackageFullName", limited.package_full_name())
        .map_err(|_| IdentityError::ReadingUnavailable)?
        .is_some();
    if !packaged {
        return Ok(None);
    }
    // Shell surfaces such as the Start menu are packaged too; they stay
    // blocked before any package reading starts.
    let start = desk_step!("package.native_start_name", limited.native_start_name())
        .map_err(|_| IdentityError::ReadingUnavailable)?;
    let image_name = image_name(Path::new(&start))?;
    if shell_image(&image_name) {
        return Err(IdentityError::Shell);
    }
    let mut reads = LiveReads {
        limited,
        deadline,
        logon,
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
    Ok(Some(LiveIdentity {
        principal: verified.principal,
        image_path: PathBuf::from(verified.image_path),
        image_name,
        original_filename: None,
        display_name: verified.display_name,
        generation: verified.generation,
        session_writable: false,
        package: Some(PackagePublisher {
            publisher: verified.publisher,
            signature_kind: verified.signature_kind,
        }),
    }))
}

const RECORDS: RecordReads = RecordReads {
    registration: read_registration,
    compare_program: read_program,
};

/// Reads for an action's proofs only: of its packaged program, and of the
/// frame host around a packaged app's window. A list of the running apps that
/// is being read at the same moment occupies another worker, so it can't make
/// an approved action wait.
static ACTION_WORKER: Worker = Worker::refusing_behind_abandoned();

/// Prove a packaged process again on the handle an action is about to use. The
/// caller keeps that handle until the action is done. A process without a
/// package identity passes: its identity was read through the classic checks.
///
/// Returns by `deadline` even when the package service or a file open hangs. A
/// reading left behind holds no handle of the process, and its result is
/// dropped. While it hangs, every further proof of a packaged app or of its
/// frame is refused at once; behind a reading that is still in time, a proof
/// waits.
pub(in crate::platform::windows) fn reprove(
    process: &RetainedProcessHandle,
    deadline: Instant,
) -> Result<(), PackageCheckError> {
    desk_step!(
        "package.reprove",
        reprove_until(
            &mut LiveReads {
                limited: process,
                deadline,
                logon: &mut HeldLogon::new(Recheck::EachProgram),
                handle: None,
            },
            RECORDS,
            &ACTION_WORKER,
            deadline
        )
    )
}

/// Read the final names of `folder` and of the program started as `start`, and
/// compare them while both are still open.
fn compare_program<T>(
    folder: &str,
    start: &str,
    compare: impl FnOnce(&ProgramNames) -> T,
) -> std::io::Result<T> {
    let held_folder = open_machine_folder(folder)?;
    let held_program = open_native_file(start)?;
    Ok(compare(&ProgramNames {
        start: start.to_owned(),
        program: held_program.final_native_path()?,
        folder: held_folder.final_native_path()?,
        fixed_volume: held_program.fixed_local_volume()?,
    }))
}

/// The process's start name and Windows' own `System32` folder. Neither
/// reading opens a file, so neither can hang.
fn frame_host_names(process: &RetainedProcessHandle) -> Option<(String, String)> {
    let start = process.native_start_name().ok()?;
    let windows = system_windows_directory().ok()?;
    Some((start, format!(r"{}\System32", windows.to_str()?)))
}

/// Whether the process runs Windows' own `System32\ApplicationFrameHost.exe`.
/// A reading that fails proves nothing and answers no.
///
/// Returns by `deadline` even when a file open hangs, under the same rules as
/// [`reprove`]: running out of time, or finding the worker held by a reading
/// that ran out of time, is a no.
pub(super) fn runs_system_frame_host(process: &RetainedProcessHandle, deadline: Instant) -> bool {
    frame_host_names(process).is_some_and(|(start, system32)| {
        runs_frame_host_until(start, system32, RECORDS, &ACTION_WORKER, deadline)
    })
}

/// The same check for a list of the running apps. It opens the files on the
/// calling thread, so call it only where that thread is itself the one a
/// caller stops waiting for.
pub(super) fn runs_system_frame_host_on_this_thread(process: &RetainedProcessHandle) -> bool {
    frame_host_names(process).is_some_and(|(start, system32)| {
        on_local_volume(&start)
            && matches!(read_program(&system32, &start, frame_host), Ok(Some(_)))
    })
}

fn read_program(
    folder: &str,
    start: &str,
    compare: fn(&ProgramNames) -> Option<String>,
) -> Result<Option<String>, PackageCheckError> {
    desk_step!(
        "package.compare_program",
        compare_program(folder, start, compare)
    )
    .map_err(|_| PackageCheckError::Unreadable)
}

fn read_registration(full_name: &str) -> Result<Registration, PackageCheckError> {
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
            format!("{:?}", facts.installed_path)
        } else {
            "(not shown)".to_owned()
        },
        facts.mutable_path.is_some(),
        facts.external_paths.len()
    );
    // The registration's path comes from a Windows text field, so it is
    // always valid Unicode.
    let installed_path = facts
        .installed_path
        .into_os_string()
        .into_string()
        .map_err(|_| PackageCheckError::Unreadable)?;
    Ok(Registration {
        full_name: facts.full_name,
        family: facts.family,
        publisher: facts.publisher,
        display_name: facts.display_name,
        signature_kind: facts.signature_kind,
        development_mode: facts.development_mode,
        status_ok: facts.status_ok,
        external_location: !facts.external_paths.is_empty(),
        mutable_location: facts.mutable_path.is_some(),
        installed_path,
    })
}

struct LiveReads<'a> {
    limited: &'a RetainedProcessHandle,
    deadline: Instant,
    logon: &'a mut HeldLogon<ConsoleLogon>,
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
        read_registration(full_name)
    }

    fn start_name(&mut self) -> Result<String, PackageCheckError> {
        desk_step!(
            "package.native_start_name",
            self.limited.native_start_name()
        )
        .map_err(|_| PackageCheckError::Unreadable)
    }

    fn compare_program(
        &mut self,
        folder: &str,
        start: &str,
        compare: fn(&ProgramNames) -> Option<String>,
    ) -> Result<Option<String>, PackageCheckError> {
        time_left(self.deadline)?;
        read_program(folder, start, compare)
    }

    fn console_logon(&mut self) -> Result<(), PackageCheckError> {
        time_left(self.deadline)?;
        let deadline = self.deadline;
        desk_step!(
            "package.console_logon",
            self.logon
                .get(|| ConsoleLogon::read(deadline, HELD_CATALOG_PROVEN))
                .map(drop)
        )
        .map_err(check_error)?;
        desk_step!(
            "package.console_logon_recheck",
            self.logon.after_program(ConsoleLogon::recheck)
        )
        .map_err(check_error)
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
                    let _ = read(
                        &process,
                        deadline,
                        &mut HeldLogon::new(Recheck::EachProgram),
                    );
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
