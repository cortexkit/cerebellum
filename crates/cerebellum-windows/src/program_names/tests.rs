//! Start a copy of this test program in the ways a lookalike could be started
//! and read its names. Nothing here opens a window, and the only drive letter
//! touched is a free one, for this logon session only.

// The comparison lives in the platform-neutral crate, which this crate can't
// depend on, so it is compiled from there.
#[path = "../../../cerebellum-computer/src/platform/windows/identity/installed_program.rs"]
mod installed_program;

use super::*;
use crate::junction_fixture::create_test_junction;
use crate::retain_process_handle_for_image;
use crate::session_drive_fixture::SessionDriveLetter;
use installed_program::{plain_drive_folder, ProgramNames};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

/// The install folder's name is too long for a short name of its own.
const APP_FOLDER: &str = "Contoso Application Folder";

struct Fixture {
    root: PathBuf,
    child: Option<Child>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    /// A scratch folder holding `Contoso Application Folder\App.exe`.
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        // The temp folder's volume assigns 8.3 names on the hosted runners; the
        // volume that holds the checkout there doesn't.
        let root = std::env::temp_dir().join(format!(
            "cerebellum-program-names-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        // The recorded names need the drive and the stored letter case.
        let root = fs::canonicalize(&root).unwrap();
        let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let fixture = Self { root, child: None };
        fs::create_dir(fixture.folder()).unwrap();
        fs::copy(std::env::current_exe().unwrap(), fixture.program()).unwrap();
        fixture
    }

    fn folder(&self) -> PathBuf {
        self.root.join(APP_FOLDER)
    }

    fn program(&self) -> PathBuf {
        self.folder().join("App.exe")
    }

    fn start(&mut self, program: &Path) -> RetainedProcessHandle {
        let mut command = Command::new(program);
        command
            .args([
                "--exact",
                "program_names::tests::waiting_child",
                "--ignored",
                "--nocapture",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = crate::spawn::spawn_command(&mut command).unwrap();
        let process = retain_process_handle_for_image(child.id()).unwrap();
        self.child = Some(child);
        process
    }
}

#[test]
#[ignore = "helper: helper started by the program-name tests"]
fn waiting_child() {
    let _ = std::io::stdin().read(&mut [0]);
}

/// The same steps the package check takes for a registered folder.
fn names(process: &RetainedProcessHandle, folder: &Path) -> io::Result<ProgramNames> {
    let folder = plain_drive_folder(folder.to_str().unwrap()).expect("a plain drive path");
    let start = process.native_start_name()?;
    let held_folder = open_machine_folder(folder)?;
    let held_program = open_native_file(&start)?;
    Ok(ProgramNames {
        program: held_program.final_native_path()?,
        folder: held_folder.final_native_path()?,
        fixed_volume: held_program.fixed_local_volume()?,
        start,
    })
}

#[test]
fn a_program_started_from_its_folder_is_inside_only_that_folder() {
    let mut fixture = Fixture::new();
    let sibling = fixture.root.join(format!("{APP_FOLDER}Evil"));
    fs::create_dir(&sibling).unwrap();
    let process = fixture.start(&fixture.program());
    let read = names(&process, &fixture.folder()).unwrap();
    assert_eq!(read.path_below_folder(), Some("App.exe"), "{read:?}");
    assert!(read.is_file_in_folder("App.exe"), "{read:?}");
    let read = names(&process, &sibling).unwrap();
    assert_eq!(read.path_below_folder(), None, "{read:?}");
}

#[test]
fn a_program_started_through_a_junction_is_named_by_its_real_folder() {
    let mut fixture = Fixture::new();
    let registered = fixture.root.join("Registered");
    fs::create_dir(&registered).unwrap();
    let link = registered.join("link");
    create_test_junction(&link, &fixture.folder()).unwrap();
    let process = fixture.start(&link.join("App.exe"));
    let read = names(&process, &fixture.folder()).unwrap();
    assert_eq!(read.path_below_folder(), Some("App.exe"), "{read:?}");
    // A link inside the registered folder does not bring its target inside.
    let read = names(&process, &registered).unwrap();
    assert_eq!(read.path_below_folder(), None, "{read:?}");
}

#[test]
fn a_program_started_through_a_session_drive_letter_is_named_by_its_real_folder() {
    let mut fixture = Fixture::new();
    let folder = fixture.folder();
    // What Windows' `subst` command stores when it maps a letter to a folder.
    let target = format!(r"\??\{}", folder.display());
    let (letter, drive) = ('G'..='Y')
        .rev()
        .filter(|letter| {
            let root = format!(r"{letter}:\");
            open_session_folder(&root).is_err() && open_machine_folder(&root).is_err()
        })
        .find_map(|letter| Some((letter, SessionDriveLetter::define(letter, &target).ok()?)))
        .expect("a free drive letter");
    let process = fixture.start(Path::new(&format!(r"{letter}:\App.exe")));
    let root = format!(r"{letter}:\");
    let through_session = open_session_folder(&root).map(|held| held.final_native_path().unwrap());
    let through_machine = open_machine_folder(&root).map(|held| held.final_native_path().unwrap());
    let read = names(&process, &folder).unwrap();
    drive.restore().unwrap();
    assert!(
        open_session_folder(&root).is_err(),
        "the letter stayed defined"
    );

    assert_eq!(read.path_below_folder(), Some("App.exe"), "{read:?}");
    assert_eq!(through_session.unwrap(), read.folder);
    // This is the redirection an ordinary account can make. The machine-wide
    // lookup must not see it.
    assert!(
        through_machine.is_err(),
        "a session's drive letter answered a machine-wide lookup: {through_machine:?}"
    );
}

#[test]
fn a_program_started_by_a_short_name_is_refused() {
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let mut fixture = Fixture::new();
    let long: Vec<u16> = fixture
        .folder()
        .to_str()
        .unwrap()
        .encode_utf16()
        .chain([0])
        .collect();
    let mut short = [0; 1024];
    // The input is NUL-terminated and the output has the supplied capacity.
    let len = unsafe { GetShortPathNameW(long.as_ptr(), short.as_mut_ptr(), 1024) } as usize;
    assert!(len != 0 && len < short.len());
    let short = PathBuf::from(String::from_utf16(&short[..len]).unwrap());
    if short.file_name() == fixture.folder().file_name() {
        crate::path_names::skip_path_fixture("8.3 alias", "the volume did not assign a short name");
        return;
    }
    let alias = fixture
        .root
        .join(short.file_name().unwrap())
        .join("App.exe");
    let process = fixture.start(&alias);
    let read = names(&process, &fixture.folder()).unwrap();
    // The opened file is the right one, but it was not started by its name.
    assert_eq!(read.program, format!(r"{}\App.exe", read.folder));
    assert_ne!(read.start, read.program);
    assert_eq!(read.path_below_folder(), None, "{read:?}");
    assert!(!read.is_file_in_folder("App.exe"), "{read:?}");
}

#[test]
fn renaming_a_running_program_does_not_change_its_start_name() {
    let mut fixture = Fixture::new();
    let process = fixture.start(&fixture.program());
    let before = process.native_start_name().unwrap();
    fs::rename(fixture.program(), fixture.folder().join("Renamed.exe")).unwrap();
    assert_eq!(process.native_start_name().unwrap(), before);
    // Nothing is at the start name now, so nothing is proven.
    assert!(names(&process, &fixture.folder()).is_err());
}

#[test]
fn a_link_to_the_real_program_at_a_running_lookalikes_place_is_refused() {
    let mut fixture = Fixture::new();
    let place = fixture.root.join("place");
    fs::create_dir(&place).unwrap();
    let lookalike = place.join("App.exe");
    fs::copy(fixture.program(), &lookalike).unwrap();
    let process = fixture.start(&lookalike);
    fs::rename(&lookalike, fixture.root.join("moved.exe")).unwrap();
    fs::remove_dir(&place).unwrap();
    create_test_junction(&place, &fixture.folder()).unwrap();

    let read = names(&process, &fixture.folder()).unwrap();
    // Opening the start name finds the real program inside the real folder.
    // Only the start name still tells the two apart.
    assert_eq!(read.program, format!(r"{}\App.exe", read.folder));
    assert_eq!(read.path_below_folder(), None, "{read:?}");
    assert!(!read.is_file_in_folder("App.exe"), "{read:?}");
}
