//! Desk measurement of the proof that a running Windows packaged app is the
//! installed package it claims to be. Run the debug example as the signed-in,
//! ordinary desktop user, with `CK_DESK_PROBE_APPROVED=1` set for that run only.
//!
//! Read-only, for an app that is already running (the app's own process, not
//! its window host):
//!
//! ```text
//! windows_package_image_probe.exe <pid> <package full name>
//! ```
//!
//! The attack, only in a disposable machine:
//!
//! ```text
//! windows_package_image_probe.exe --redefine-session-c <package full name>
//! windows_package_image_probe.exe --redefine-session-c <package full name> --with-identity
//! ```
//!
//! It makes `C:` mean a lookalike folder for this logon session, starts a copy
//! of itself from there, expects the proof to refuse that copy, and puts the
//! drive letter back. It also shows that the same comparison with the install
//! folder opened by its drive letter would accept the copy; without that, a
//! refusal would not show that the attack was really in place. With
//! `--with-identity` it stops while `C:` is redirected, prints the Windows
//! PowerShell command that starts the copy under the package's identity, and
//! runs the full proof on the PID typed in. Killing the probe while `C:` is
//! redirected leaves the letter redirected until the person signs out.
//!
//! Each line is one step: its name, whether it passed, and what was read. Exit
//! 0 means the expected result (a proven app, or a refused attack and a restored
//! drive letter), 1 any other result, 2 that nothing was measured.
#![forbid(unsafe_code)]

#[cfg(all(windows, debug_assertions))]
#[path = "../../cerebellum-computer/src/platform/windows/identity/installed_program.rs"]
#[allow(
    dead_code,
    reason = "the probe uses the comparison for packages, not the one for Windows' own programs"
)]
mod installed_program;

#[cfg(not(all(windows, debug_assertions)))]
fn main() -> std::process::ExitCode {
    println!("not run: this probe needs a Windows debug build");
    std::process::ExitCode::from(2)
}

#[cfg(all(windows, debug_assertions))]
fn main() -> std::process::ExitCode {
    probe::run()
}

#[cfg(all(windows, debug_assertions))]
mod probe {
    use crate::installed_program::{on_local_volume, plain_drive_folder, ProgramNames};
    use cerebellum_windows::{
        create_test_junction, current_local_app_data_path, current_process_session_connection,
        current_process_token_facts, current_user_package_registration, open_machine_folder,
        open_native_file, open_session_folder, read_system_directory,
        retain_process_handle_for_image, spawn::spawn_command, HeldName, PackageRegistrationFacts,
        ProcessStartTime, RetainedProcessHandle, SessionDriveLetter, SESSION_STATE_ACTIVE,
    };
    use std::ffi::OsStr;
    use std::fmt::Debug;
    use std::fs;
    use std::io::{self, BufRead, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitCode, Stdio};
    use windows::ApplicationModel::PackageSignatureKind;
    use windows_sys::Win32::System::SystemServices::SECURITY_MANDATORY_MEDIUM_RID;

    const CHILD: &str = "--wait-for-input";
    const REDEFINE: &str = "--redefine-session-c";
    const WITH_IDENTITY: &str = "--with-identity";
    const COPY_NAME: &str = "ck-package-image-probe-copy.exe";

    /// Print one step and pass its result on.
    fn step(name: &str, ok: bool, detail: impl Debug) -> bool {
        println!("step={name} ok={ok} read={detail:?}");
        let _ = io::stdout().flush();
        ok
    }

    fn read<T: Debug>(name: &str, result: io::Result<T>) -> Option<T> {
        match result {
            Ok(value) => {
                step(name, true, &value);
                Some(value)
            }
            Err(error) => {
                step(name, false, &error);
                None
            }
        }
    }

    pub fn run() -> ExitCode {
        let args: Option<Vec<String>> = std::env::args_os()
            .skip(1)
            .map(|arg| arg.into_string().ok())
            .collect();
        let args = args.unwrap_or_default();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        if args == [CHILD] {
            // The harmless program: it only waits until its input ends.
            let _ = io::stdin().read(&mut [0]);
            return ExitCode::SUCCESS;
        }
        if std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref() != Some(OsStr::new("1")) {
            println!("not run: CK_DESK_PROBE_APPROVED=1 is required");
            return ExitCode::from(2);
        }
        let expected = match args.as_slice() {
            [REDEFINE, name] => ordinary_desktop_user().then(|| attack(name, false)),
            [REDEFINE, name, WITH_IDENTITY] => ordinary_desktop_user().then(|| attack(name, true)),
            [pid, name] if !pid.starts_with('-') => match pid.parse() {
                Ok(pid) if pid != 0 => ordinary_desktop_user().then(|| proof(pid, name).is_some()),
                _ => None,
            },
            _ => None,
        };
        let Some(expected) = expected else {
            println!(
                "not run: usage: <pid> <package full name> | {REDEFINE} <package full name> [{WITH_IDENTITY}]"
            );
            return ExitCode::from(2);
        };
        step("expected_result", expected, ());
        if expected {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }

    /// The readings only mean something for the account an attacker would have.
    fn ordinary_desktop_user() -> bool {
        let session = current_process_session_connection().is_ok_and(|session| {
            session.session_id != 0 && session.state.is_ok_and(|now| now == SESSION_STATE_ACTIVE)
        });
        let token = current_process_token_facts();
        let ordinary = token.is_some_and(|token| {
            !token.elevated && token.integrity_rid == SECURITY_MANDATORY_MEDIUM_RID as u32
        });
        step("active_desktop_session", session, ()) & step("ordinary_user_token", ordinary, token)
    }

    fn registration(full_name: &str) -> Option<PackageRegistrationFacts> {
        let facts = read(
            "package_registration",
            current_user_package_registration(full_name),
        )?;
        let kind = facts.signature_kind;
        let accepted = step("registered_name", facts.full_name == full_name, ())
            & step(
                "store_or_system_signature",
                [
                    PackageSignatureKind::Store.0,
                    PackageSignatureKind::System.0,
                ]
                .contains(&kind),
                kind,
            )
            & step("not_development_mode", !facts.development_mode, ())
            & step("status_ok", facts.status_ok, ())
            & step(
                "no_external_location",
                facts.external_paths.is_empty(),
                &facts.external_paths,
            )
            & step(
                "no_mutable_folder",
                facts.mutable_path.is_none(),
                &facts.mutable_path,
            );
        accepted.then_some(facts)
    }

    fn started(process: &RetainedProcessHandle) -> Option<u64> {
        match process.creation_time() {
            ProcessStartTime::Started(time) if process.process_wait_pending() => Some(time),
            _ => None,
        }
    }

    /// The names the proof compares, with the install folder opened by `open`.
    fn names(
        process: &RetainedProcessHandle,
        folder: &str,
        open: fn(&str) -> io::Result<HeldName>,
    ) -> Option<ProgramNames> {
        let start = read("native_start_name", process.native_start_name())?;
        step("start_on_local_volume", on_local_volume(&start), ()).then_some(())?;
        let held_folder = read("open_install_folder", open(folder))?;
        let folder = read("final_folder_name", held_folder.final_native_path())?;
        let held_program = read("open_program", open_native_file(&start))?;
        let program = read("final_program_name", held_program.final_native_path())?;
        Some(ProgramNames {
            start,
            program,
            folder,
        })
    }

    fn inside(names: &ProgramNames) -> bool {
        step(
            "started_as_opened_program",
            names.start == names.program,
            (),
        );
        let below = names.path_below_folder();
        step("program_inside_folder", below.is_some(), below)
    }

    /// The whole proof for one process, every reading from one handle.
    fn proof(pid: u32, full_name: &str) -> Option<()> {
        let process = match retain_process_handle_for_image(pid) {
            Ok(process) => process,
            Err(error) => {
                step("open_process", false, error);
                return None;
            }
        };
        let before = started(&process);
        step("start_time_before", before.is_some(), before).then_some(())?;
        let name = read("process_package", process.package_full_name())??;
        let application = read("process_application", process.application_user_model_id())??;
        step("process_package_is_the_given_one", name == full_name, ()).then_some(())?;
        let facts = registration(full_name)?;
        let folder = facts.installed_path.to_str().and_then(plain_drive_folder);
        step("plain_install_folder", folder.is_some(), folder);
        let accepted = inside(&names(&process, folder?, open_machine_folder)?);
        let unchanged = started(&process) == before
            && process
                .package_full_name()
                .is_ok_and(|now| now == Some(name))
            && process
                .application_user_model_id()
                .is_ok_and(|now| now == Some(application));
        (step("process_unchanged", unchanged, ()) && accepted).then_some(())
    }

    /// A folder that looks like the system drive: the package's install folder
    /// holds only the copy of this program, and links lead to the real Windows
    /// folders so that programs still start while `C:` means this folder.
    struct Lookalike {
        root: PathBuf,
        links: Vec<PathBuf>,
    }

    impl Lookalike {
        fn build(folder: &str) -> io::Result<Self> {
            // `\\?\Volume{...}` is not a drive letter, so links to it keep
            // working while `C:` is redirected.
            let system = read_system_directory()
                .map_err(|error| io::Error::other(format!("{error:?}")))?
                .final_path()
                .to_str()
                .ok_or(io::ErrorKind::InvalidData)?
                .to_owned();
            let volume = system
                .split_inclusive('}')
                .next()
                .filter(|volume| volume.starts_with(r"\\?\Volume{"))
                .ok_or(io::ErrorKind::InvalidData)?;
            let root = current_local_app_data_path()?
                .join("Temp")
                .join(format!("ck-package-image-probe-{}", std::process::id()));
            fs::create_dir(&root)?;
            let mut lookalike = Self {
                root,
                links: Vec::new(),
            };
            for name in ["Windows", "Users", "ProgramData"] {
                let link = lookalike.root.join(name);
                create_test_junction(&link, Path::new(&format!(r"{volume}\{name}")))?;
                lookalike.links.push(link);
            }
            let install = lookalike.root.join(&folder[3..]);
            fs::create_dir_all(&install)?;
            fs::copy(std::env::current_exe()?, install.join(COPY_NAME))?;
            Ok(lookalike)
        }

        fn remove(&mut self) -> io::Result<()> {
            // Remove the links themselves first. Only when none is left may the
            // folder be removed with everything in it.
            while let Some(link) = self.links.last() {
                fs::remove_dir(link)?;
                self.links.pop();
            }
            fs::remove_dir_all(&self.root)
        }
    }

    impl Drop for Lookalike {
        fn drop(&mut self) {
            if self.root.exists() {
                let _ = self.remove();
            }
        }
    }

    struct Copy(Child);

    impl Drop for Copy {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn start(program: &Path) -> io::Result<Copy> {
        let mut command = Command::new(program);
        command
            .arg(CHILD)
            .current_dir(r"C:\Windows")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        spawn_command(&mut command).map(Copy)
    }

    fn attack(full_name: &str, with_identity: bool) -> bool {
        let Some(facts) = registration(full_name) else {
            return false;
        };
        let folder = facts
            .installed_path
            .to_str()
            .and_then(plain_drive_folder)
            // The lookalike links to the real Windows folder, so a package in
            // that folder, such as Settings, can't be imitated.
            .filter(|folder| {
                let folder = folder.to_ascii_lowercase();
                folder.starts_with(r"c:\") && !folder.starts_with(r"c:\windows\")
            });
        step("install_folder_to_imitate", folder.is_some(), folder);
        let Some(folder) = folder else {
            return false;
        };
        let session_folder =
            || open_session_folder(folder).and_then(|held| held.final_native_path());
        let Some(real) = read("folder_by_drive_letter_before", session_folder()) else {
            return false;
        };
        let lookalike = match Lookalike::build(folder) {
            Ok(lookalike) => lookalike,
            Err(error) => return step("build_lookalike", false, error),
        };

        let caught = redirected(folder, &facts, &lookalike, with_identity);
        // The redirection and the copy are gone here on every path, also when a
        // step in between failed.
        let restored = session_folder();
        let restored = step(
            "drive_letter_restored",
            restored.as_ref().is_ok_and(|now| *now == real),
            restored,
        );
        let mut lookalike = lookalike;
        read("remove_lookalike", lookalike.remove());
        caught.unwrap_or(false) && restored
    }

    /// Run the proof on the copy while `C:` names the lookalike folder. True when
    /// the proof refuses and the drive-letter comparison would have accepted.
    fn redirected(
        folder: &str,
        facts: &PackageRegistrationFacts,
        lookalike: &Lookalike,
        with_identity: bool,
    ) -> Option<bool> {
        let root =
            open_session_folder(lookalike.root.to_str()?).and_then(|held| held.final_native_path());
        let root = read("lookalike_root", root)?;
        let program = PathBuf::from(format!(r"{folder}\{COPY_NAME}"));
        // Declared before the drive letter, so that the letter is restored
        // before the copy is stopped.
        let mut _copy = None;
        let mut drive = Some(read("redirect_c", SessionDriveLetter::define('C', &root))?);
        let copy = match start(&program) {
            Ok(copy) => copy,
            Err(error) => {
                // Start it by its real place instead: Windows records the same
                // start name either way.
                step("start_copy_through_c", false, error);
                read("restore_c_to_start", drive.take()?.restore())?;
                let real = lookalike.root.join(&folder[3..]).join(COPY_NAME);
                let copy = match start(&real) {
                    Ok(copy) => copy,
                    Err(error) => {
                        step("start_copy", false, error);
                        return None;
                    }
                };
                drive = Some(read(
                    "redirect_c_again",
                    SessionDriveLetter::define('C', &root),
                )?);
                copy
            }
        };
        let pid = _copy.insert(copy).0.id();
        step("start_copy", true, pid);

        let process = match retain_process_handle_for_image(pid) {
            Ok(process) => process,
            Err(error) => {
                step("open_process", false, error);
                return None;
            }
        };
        println!("-- the proof, install folder opened through the machine-wide drive letters");
        let accepted = inside(&names(&process, folder, open_machine_folder)?);
        println!("-- for comparison, install folder opened by its drive letter");
        let letter_accepts = inside(&names(&process, folder, open_session_folder)?);
        let mut caught = step("proof_refuses_the_copy", !accepted, ())
            & step("drive_letter_would_accept_it", letter_accepts, ());

        if with_identity {
            println!(
                "-- C: is redirected. In a Windows PowerShell window that was already open, run:"
            );
            println!(
                "   Invoke-CommandInDesktopPackage -PackageFamilyName '{}' -AppId 'App' -Command '{}' -Args '{CHILD}' -PreventBreakaway",
                facts.family,
                program.display()
            );
            println!(
                "   (use the package's own application id for -AppId), then: (Get-Process {}).Id",
                COPY_NAME.trim_end_matches(".exe")
            );
            println!(
                "-- type the new PID here (not {pid}) and press Enter, or just Enter to skip:"
            );
            let mut line = String::new();
            io::stdin().lock().read_line(&mut line).ok()?;
            match line.trim().parse::<u32>() {
                Ok(other) if other != pid => {
                    let identity = retain_process_handle_for_image(other)
                        .ok()
                        .and_then(|process| process.package_full_name().ok()?);
                    let has_identity = step(
                        "copy_has_the_package_identity",
                        identity.as_deref() == Some(facts.full_name.as_str()),
                        identity,
                    );
                    let refused = proof(other, &facts.full_name).is_none();
                    caught &=
                        has_identity & step("proof_refuses_the_copy_with_identity", refused, ());
                }
                _ => caught = step("copy_with_identity", false, "skipped"),
            }
        }
        read("restore_c", drive.take()?.restore())?;
        if with_identity {
            println!(
                "-- C: is back. Press Enter in the copy's own window to end it, then Enter here:"
            );
            io::stdin().lock().read_line(&mut String::new()).ok()?;
        }
        Some(caught)
    }
}
