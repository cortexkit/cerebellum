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
//! windows_package_image_probe.exe --redefine-session-c <package full name> --with-identity <pid>
//! ```
//!
//! It makes `C:` mean a mirror of the real drive for this logon session. In the
//! mirror only the package's install folder is an imitation; it holds a copy of
//! this program, and every other folder is a link to the real one. The probe
//! starts that copy, expects the proof to refuse it, and puts the drive letter
//! back. It also shows that the same comparison with the install folder opened
//! by its drive letter would accept the copy; without that, a refusal would not
//! show that the attack was really in place. The redirection ends with the
//! probe, even when the probe is killed; the mirror then stays behind.
//!
//! `--with-identity <pid>` also makes the full proof of a program that runs
//! under the package's identity but isn't the package's own. That program has
//! to run before the probe starts, because Windows can't start one while `C:`
//! is redirected. This program itself serves, in a Windows PowerShell window
//! (`App` is the package's application id):
//!
//! ```text
//! Invoke-CommandInDesktopPackage -PackageFamilyName <family> -AppId App
//!     -Command <full path of this program> -Args --wait-for-input -PreventBreakaway
//! (Get-Process windows_package_image_probe).Id
//! ```
//!
//! The run passes only if that program has the package's identity, `C:` is
//! redirected, Windows still reads the package's registration, and the folder
//! comparison is the reason for the refusal. End the program afterwards with
//! `Stop-Process -Id <pid>`.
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
    use std::io::{self, Read, Write};
    use std::os::windows::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitCode, Stdio};
    use windows::ApplicationModel::PackageSignatureKind;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    };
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
            [REDEFINE, name] => ordinary_desktop_user().then(|| attack(name, None)),
            [REDEFINE, name, WITH_IDENTITY, pid] => process_id(pid)
                .filter(|_| ordinary_desktop_user())
                .map(|pid| attack(name, Some(pid))),
            [pid, name] => process_id(pid)
                .filter(|_| ordinary_desktop_user())
                .map(|pid| proof(pid, name) == Some(Proof::Accepted)),
            _ => None,
        };
        let Some(expected) = expected else {
            println!(
                "not run: usage: <pid> <package full name> | {REDEFINE} <package full name> [{WITH_IDENTITY} <pid>]"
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

    fn process_id(text: &str) -> Option<u32> {
        text.parse().ok().filter(|pid| *pid != 0)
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
        let fixed_volume = read("fixed_volume", held_program.fixed_local_volume())?;
        Some(ProgramNames {
            start,
            program,
            folder,
            fixed_volume,
        })
    }

    /// How a proof ended whose readings all succeeded.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Proof {
        Accepted,
        /// The program that runs is the one that its start name opens, and it
        /// lies outside the package's install folder.
        OutsideFolder,
    }

    fn compare(names: &ProgramNames) -> Option<Proof> {
        let same = step(
            "started_as_opened_program",
            names.start == names.program,
            (),
        );
        let below = names.path_below_folder();
        step("program_inside_folder", below.is_some(), below);
        same.then_some(if below.is_some() {
            Proof::Accepted
        } else {
            Proof::OutsideFolder
        })
    }

    fn open_process(pid: u32) -> Option<RetainedProcessHandle> {
        match retain_process_handle_for_image(pid) {
            Ok(process) => Some(process),
            Err(error) => {
                step("open_process", false, error);
                None
            }
        }
    }

    /// The whole proof for one process, every reading from one handle. Nothing
    /// when a step before the folder comparison refused or failed.
    fn proof(pid: u32, full_name: &str) -> Option<Proof> {
        let process = open_process(pid)?;
        let before = started(&process);
        step("start_time_before", before.is_some(), before).then_some(())?;
        let name = read("process_package", process.package_full_name())??;
        let application = read("process_application", process.application_user_model_id())??;
        step("process_package_is_the_given_one", name == full_name, ()).then_some(())?;
        let facts = registration(full_name)?;
        let folder = facts.installed_path.to_str().and_then(plain_drive_folder);
        step("plain_install_folder", folder.is_some(), folder);
        let result = compare(&names(&process, folder?, open_machine_folder)?);
        let unchanged = started(&process) == before
            && process
                .package_full_name()
                .is_ok_and(|now| now == Some(name))
            && process
                .application_user_model_id()
                .is_ok_and(|now| now == Some(application));
        step("process_unchanged", unchanged, ())
            .then_some(result)
            .flatten()
    }

    /// The name of the volume that Windows is on, `\\?\Volume{...}`. It is no
    /// drive letter, so links to it keep working while `C:` is redirected.
    fn system_volume() -> io::Result<String> {
        read_system_directory()
            .map_err(|error| io::Error::other(format!("{error:?}")))?
            .final_path()
            .to_str()
            .and_then(|system| system.split_inclusive('}').next())
            .filter(|volume| volume.starts_with(r"\\?\Volume{"))
            .map(str::to_owned)
            .ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    /// Top-level folders that an ordinary account can't read, or that are
    /// themselves only links to another top-level folder.
    const NOT_MIRRORED: [&str; 3] = [
        "System Volume Information",
        "$Recycle.Bin",
        "Documents and Settings",
    ];

    /// A mirror of the system drive. The package's install folder is real and
    /// holds only the copy of this program. Every other top-level folder, and
    /// every folder beside the imitated one on the way down to it, is a link to
    /// the real one, so programs still start and Windows can still read the
    /// package's registration while `C:` means this mirror.
    struct Lookalike {
        root: PathBuf,
        links: Vec<PathBuf>,
    }

    impl Lookalike {
        fn build(folder: &str) -> io::Result<Self> {
            let root = current_local_app_data_path()?
                .join("Temp")
                .join(format!("ck-package-image-probe-{}", std::process::id()));
            fs::create_dir(&root)?;
            let mut lookalike = Self {
                root,
                links: Vec::new(),
            };
            let mut real = system_volume()?;
            let mut mirror = lookalike.root.clone();
            for imitated in folder[3..].split('\\') {
                lookalike.link_others(&real, &mirror, imitated)?;
                real = format!(r"{real}\{imitated}");
                mirror.push(imitated);
                fs::create_dir(&mirror)?;
            }
            fs::copy(std::env::current_exe()?, mirror.join(COPY_NAME))?;
            Ok(lookalike)
        }

        /// In `mirror`, link to every folder of `real` except `imitated`.
        fn link_others(&mut self, real: &str, mirror: &Path, imitated: &str) -> io::Result<()> {
            let entries = match fs::read_dir(format!(r"{real}\")) {
                Ok(entries) => entries,
                // An ordinary account can't list `WindowsApps`.
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    println!("-- not listed, so not mirrored: {real}");
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            let top = mirror == self.root;
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_str().ok_or(io::ErrorKind::InvalidData)?;
                let skipped = name.eq_ignore_ascii_case(imitated)
                    || (top
                        && NOT_MIRRORED
                            .iter()
                            .any(|skipped| name.eq_ignore_ascii_case(skipped)));
                if skipped || entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_DIRECTORY == 0 {
                    continue;
                }
                let link = mirror.join(name);
                create_test_junction(&link, Path::new(&format!(r"{real}\{name}")))?;
                self.links.push(link);
            }
            Ok(())
        }

        /// Remove every link, then the folders. Nothing is deleted while a link
        /// is left, because its target is a real folder of this machine.
        fn remove(&mut self) -> io::Result<()> {
            self.links.retain(|link| {
                fs::remove_dir(link)
                    .inspect_err(|error| println!("-- link not removed: {link:?} {error}"))
                    .is_err()
            });
            let left = links_below(&self.root)?;
            if !self.links.is_empty() || !left.is_empty() {
                return Err(io::Error::other(format!(
                    "nothing deleted, links are left: {:?} {left:?}",
                    self.links
                )));
            }
            fs::remove_dir_all(&self.root)
        }
    }

    /// Every link at or below `folder`, found without following any.
    fn links_below(folder: &Path) -> io::Result<Vec<PathBuf>> {
        let mut found = Vec::new();
        let mut folders = vec![folder.to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder)? {
                let entry = entry?;
                let attributes = entry.metadata()?.file_attributes();
                if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    found.push(entry.path());
                } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                    folders.push(entry.path());
                }
            }
        }
        Ok(found)
    }

    impl Drop for Lookalike {
        fn drop(&mut self) {
            if self.root.exists() {
                read("remove_lookalike_on_exit", self.remove());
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

    fn attack(full_name: &str, with_identity: Option<u32>) -> bool {
        let Some(facts) = registration(full_name) else {
            return false;
        };
        let folder = facts
            .installed_path
            .to_str()
            .and_then(plain_drive_folder)
            // Programs can't start with an imitated Windows folder, so a package
            // in that folder, such as Settings, can't be used.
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
        if let Some(pid) = with_identity {
            let identity = open_process(pid).map(|process| process.package_full_name());
            let has_identity =
                matches!(&identity, Some(Ok(Some(name))) if *name == facts.full_name);
            if !step("program_has_the_package_identity", has_identity, identity) {
                return false;
            }
        }
        let mut lookalike = match Lookalike::build(folder) {
            Ok(lookalike) => lookalike,
            Err(error) => return step("build_lookalike", false, error),
        };

        step("mirror_links", true, lookalike.links.len());

        let caught = redirected(folder, &facts, &lookalike, with_identity);
        // The redirection and the copy are gone here on every path, also when a
        // step in between failed.
        let restored = session_folder();
        let restored = step(
            "drive_letter_restored",
            restored.as_ref().is_ok_and(|now| *now == real),
            restored,
        );
        if !restored {
            // Paths on C: can't be trusted now, so nothing is deleted.
            println!("-- the mirror is left at {:?}", lookalike.root);
            std::mem::forget(lookalike);
            return false;
        }
        let removed = read("remove_lookalike", lookalike.remove()).is_some();
        caught.unwrap_or(false) && removed
    }

    /// Run the proof on the copy while `C:` names the mirror. True when the proof
    /// refuses and the drive-letter comparison would have accepted. With a
    /// process that has the package's identity, the full proof must also refuse
    /// that one, and only because of its folder.
    fn redirected(
        folder: &str,
        facts: &PackageRegistrationFacts,
        lookalike: &Lookalike,
        with_identity: Option<u32>,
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

        let process = open_process(pid)?;
        println!("-- the proof, install folder opened through the machine-wide drive letters");
        let proven = compare(&names(&process, folder, open_machine_folder)?);
        println!("-- for comparison, install folder opened by its drive letter");
        let by_letter = compare(&names(&process, folder, open_session_folder)?);
        let mut caught = step(
            "proof_refuses_the_copy",
            proven == Some(Proof::OutsideFolder),
            proven,
        ) & step(
            "drive_letter_would_accept_it",
            by_letter == Some(Proof::Accepted),
            by_letter,
        );

        if let Some(other) = with_identity {
            println!("-- the full proof of the program that has the package's identity");
            let c_is_redirected = |name| {
                let now = open_session_folder(folder).and_then(|held| held.final_native_path());
                let below = now
                    .as_ref()
                    .is_ok_and(|now| now.starts_with(&format!(r"{root}\")));
                step(name, below, now)
            };
            caught &= c_is_redirected("c_is_redirected_before_the_proof");
            let result = proof(other, &facts.full_name);
            caught &= step(
                "refused_because_of_its_folder",
                result == Some(Proof::OutsideFolder),
                result,
            );
            caught &= c_is_redirected("c_is_redirected_after_the_proof");
        }
        read("restore_c", drive.take()?.restore())?;
        Some(caught)
    }
}
