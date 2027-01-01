use super::super::{
    console_logon, current_generation, mapped_id, read_inventory, read_live_identity,
    IDENTITY_BOUND,
};
use super::*;
use cerebellum_windows::{lock_image_file, retain_image_process};
use std::cell::Cell;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

thread_local! {
    /// How often this thread began to read a program file's bytes.
    pub(super) static FILE_READS: Cell<usize> = const { Cell::new(0) };
}

const LONG: Duration = Duration::from_secs(60);

/// The real readings of a program file, on a machine that may have nobody
/// signed in: the test says whether the folder is writable, and the program
/// counts as unsigned.
struct WithoutLogon<'a>(LiveImage<'a>, bool);

impl ImageReads for WithoutLogon<'_> {
    type File = FileIdentity;
    type Stamp = ImageStamp;
    type Contents = ReadImage;
    type Facts = ImageFacts;
    type Prefix = ImageHash;
    type Error = IdentityError;

    fn stamp(&mut self) -> Result<ImageStamp, IdentityError> {
        self.0.stamp()
    }

    fn change_number(&mut self) -> Option<i64> {
        self.0.change_number()
    }

    fn contents(&mut self, prefix: &mut ImageHash) -> Result<ReadImage, IdentityError> {
        self.0.contents(prefix)
    }

    fn folder_writable(&mut self) -> Result<bool, IdentityError> {
        Ok(self.1)
    }

    fn signature(&mut self, image: ReadImage) -> Result<ImageFacts, IdentityError> {
        Ok(ImageFacts {
            image,
            signature: None,
        })
    }

    fn contents_of(facts: ImageFacts) -> ReadImage {
        LiveImage::contents_of(facts)
    }

    fn now(&self) -> Instant {
        self.0.now()
    }

    fn recheck_logon(&mut self) -> Result<(), IdentityError> {
        Ok(())
    }

    fn out_of_time(error: &IdentityError) -> bool {
        LiveImage::out_of_time(error)
    }
}

/// Prove `file` as the image of a process, and tell whether that read its
/// bytes.
fn prove(
    table: &RunningImages,
    pid: u32,
    generation: u64,
    file_id: FileIdentity,
    file: &LockedImageFile,
    writable: bool,
) -> ([u8; 32], bool) {
    let before = FILE_READS.get();
    let mut logon = HeldLogon::new(crate::platform::windows::identity::held_logon::Recheck::AtEnd);
    let mut reads = WithoutLogon(
        LiveImage {
            file,
            image_name: "fixture.exe",
            deadline: Instant::now() + LONG,
            allow_writable: true,
            logon: &mut logon,
            namespace: None,
        },
        writable,
    );
    let (facts, _) = prove_image(table, pid, generation, file_id, &mut reads).unwrap();
    (facts.image.sha256, FILE_READS.get() != before)
}

fn sha256(path: &Path) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(std::fs::read(path).unwrap()).into()
}

struct Running {
    child: Child,
    path: PathBuf,
}

impl Running {
    /// Start the program at `path`, a copy of this test program.
    fn start(path: &Path) -> Self {
        let mut command = Command::new(path);
        command
            .args([
                "--exact",
                "platform::windows::identity::live::image::tests::waits_until_its_input_ends",
                "--ignored",
                "--nocapture",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = cerebellum_windows::spawn::spawn_command(&mut command).unwrap();
        let stdout = child.stdout.take().unwrap();
        let running = Self {
            child,
            path: path.into(),
        };
        assert!(BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .any(|line| line.contains("RUNNING_PROGRAM_READY")));
        running
    }

    fn prove(&self, table: &RunningImages) -> ([u8; 32], bool) {
        let process = retain_image_process(self.child.id()).unwrap();
        let generation = current_generation(&process).unwrap();
        let file = lock_image_file(&self.path).unwrap();
        let file_id = mapped_id(&process, &file).unwrap();
        // An unwritable folder is remembered with and without a change journal.
        prove(table, self.child.id(), generation, file_id, &file, false)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "helper: the program that the running-program tests start"]
fn waits_until_its_input_ends() {
    println!("RUNNING_PROGRAM_READY");
    std::io::stdout().flush().unwrap();
    let _ = std::io::stdin().read(&mut [0]);
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = PathBuf::from(r"\tmp").join(format!("cerebellum-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn program(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn windows_a_second_proof_of_a_running_program_does_not_read_its_file_again() {
    let folder = Folder::new("second-proof");
    let running = Running::start(&folder.program("fixture.exe"));
    let table = RunningImages::new();
    let start = Instant::now();
    let first = running.prove(&table);
    println!("first proof {:?}", start.elapsed());
    assert_eq!(first, (sha256(&running.path), true));
    let start = Instant::now();
    assert_eq!(running.prove(&table), (first.0, false));
    println!("second proof {:?}", start.elapsed());
}

#[test]
fn windows_a_program_put_in_a_running_programs_place_is_read_for_the_new_process() {
    let folder = Folder::new("replaced-program");
    let path = folder.program("fixture.exe");
    let table = RunningImages::new();
    let mut first = Running::start(&path);
    let (old, _) = first.prove(&table);

    let moved = folder.0.join("moved.exe");
    std::fs::rename(&path, &moved).unwrap();
    // Written in one go: a virus scanner may hold a new program for a moment, and then it
    // can't be opened again to change it.
    let mut another = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    another.extend_from_slice(b"another build");
    // It may also still look at the program that had this name until now.
    let given_up = Instant::now() + Duration::from_secs(30);
    while let Err(error) = std::fs::write(&path, &another) {
        assert_eq!(error.raw_os_error(), Some(32), "{error}");
        assert!(Instant::now() < given_up, "{error}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let second = Running::start(&path);
    let new = sha256(&path);
    assert_ne!(old, new);
    assert_eq!(second.prove(&table), (new, true));
    // The first process still maps its own file under the new name, and the
    // file that took its place is never proven as its image.
    let process = retain_image_process(first.child.id()).unwrap();
    assert!(mapped_id(&process, &lock_image_file(&path).unwrap()).is_err());
    first.path = moved;
    assert_eq!(first.prove(&table).0, old);
    assert_eq!(second.prove(&table), (new, false));
}

#[test]
#[cfg(debug_assertions)]
fn windows_a_write_of_the_same_length_with_its_times_set_back_is_read_again() {
    use super::super::tests::ImageFixture;
    use std::io::{Seek, SeekFrom};
    use std::os::windows::fs::MetadataExt;

    let (fixture, writer) = ImageFixture::new();
    drop(writer);
    let table = RunningImages::new();
    let prove_file = || {
        let file = lock_image_file(&fixture.0).unwrap();
        let stamp = ImageStamp::read(file.read_only_handle()).unwrap();
        (stamp, prove(&table, 1, 1, stamp.id, &file, true))
    };
    let (stamp, first) = prove_file();
    let journal = file_change_number(lock_image_file(&fixture.0).unwrap().read_only_handle())
        .is_ok_and(|number| number != 0);
    println!("this volume keeps a change journal: {journal}");
    // Without one, a file in a writable folder is never remembered.
    assert_eq!(prove_file(), (stamp, (first.0, !journal)));

    let mut writer = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fixture.0)
        .unwrap();
    let written = writer.metadata().unwrap().last_write_time() as i64;
    let changed = cerebellum_windows::file_change_time(&writer).unwrap();
    writer.seek(SeekFrom::Start(400)).unwrap();
    writer.write_all(b"changed").unwrap();
    writer.sync_all().unwrap();
    cerebellum_windows::set_file_times(&writer, written, changed).unwrap();
    drop(writer);

    let (after, second) = prove_file();
    assert_eq!(after, stamp, "the stamp alone shows the write");
    assert_eq!(second, (sha256(&fixture.0), true));
    assert_ne!(second.0, first.0);
}

#[test]
#[ignore = "attended: needs a signed-in desktop"]
fn windows_a_second_identity_of_a_running_program_does_not_read_its_file_again() {
    let folder = Folder::new("second-identity");
    let running = Running::start(&folder.program("fixture.exe"));
    let identity = || {
        let before = FILE_READS.get();
        let start = Instant::now();
        let identity = read_live_identity(running.child.id(), start + LONG).unwrap();
        println!("identity in {:?}", start.elapsed());
        (identity.principal, FILE_READS.get() - before)
    };
    let (first, reads) = identity();
    assert_eq!(reads, 1);
    assert_eq!(identity(), (first, 0));
}

#[test]
#[ignore = "attended: needs a signed-in desktop"]
fn windows_an_inventory_proves_the_logon_once_and_a_second_one_reads_no_proven_program() {
    let inventory = || {
        let (reads, proofs) = (FILE_READS.get(), console_logon::tests::LOGON_PROOFS.get());
        let start = Instant::now();
        let inventory = read_inventory(start + LONG, None, None).unwrap();
        println!(
            "inventory of {} programs in {:?}",
            inventory.apps.len(),
            start.elapsed()
        );
        assert!(!inventory.apps.is_empty(), "no program has a window");
        assert_eq!(console_logon::tests::LOGON_PROOFS.get() - proofs, 1);
        (inventory, FILE_READS.get() - reads)
    };
    inventory();
    let (second, reads) = inventory();
    // Only a program whose reading fails is read again.
    assert!(
        reads <= second.unreadable.len() + second.blocked.len(),
        "{reads} files were read again"
    );
    println!("one inventory is allowed {IDENTITY_BOUND:?}");
}
