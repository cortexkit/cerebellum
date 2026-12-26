#![cfg(windows)]

use cerebellum_windows::{lock_image_file, retain_image_process, ImageMappingReading};
use std::fs;
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

// The tests in this binary run in parallel. A shared clock reading could give
// two of them the same folder, and then one copies onto the other's running
// fixture (sharing violation), so each folder also takes its own number.
static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    child: Option<Child>,
    dir: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
#[ignore = "helper: helper invoked by the image-mapping test"]
fn image_mapping_child() {
    println!("IMAGE_MAPPING_CHILD_READY");
    std::io::stdout().flush().unwrap();
    let _ = std::io::stdin().read(&mut [0]);
}

fn running_image() -> (Fixture, PathBuf) {
    let dir = PathBuf::from(r"\tmp").join(format!(
        "cerebellum-image-mapping-{}-{}-{}",
        std::process::id(),
        NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let mut fixture = Fixture { child: None, dir };
    let original = fixture.dir.join("fixture.exe");
    let this_test = std::env::current_exe().unwrap();
    fs::copy(&this_test, &original).unwrap();
    let mut command = Command::new(&original);
    command
        .args(["--exact", "image_mapping_child", "--ignored", "--nocapture"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let child = cerebellum_windows::spawn::spawn_command(&mut command).unwrap();
    fixture.child = Some(child);
    let child = fixture.child.as_mut().unwrap();
    let (ready, wait) = std::sync::mpsc::channel();
    let stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            if line.contains("IMAGE_MAPPING_CHILD_READY") {
                let _ = ready.send(());
                break;
            }
        }
    });
    wait.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    reader.join().unwrap();
    (fixture, original)
}

#[test]
fn image_mapping_refuses_a_replacement_at_the_same_path() {
    let (fixture, original) = running_image();
    let renamed = fixture.dir.join("original.exe");
    let this_test = std::env::current_exe().unwrap();
    let process = retain_image_process(fixture.child.as_ref().unwrap().id()).unwrap();
    let recorded_path = process.image_path().unwrap();
    assert_eq!(recorded_path.file_name(), original.file_name());
    let loaded_id = match process
        .image_mapping(&lock_image_file(&recorded_path).unwrap())
        .unwrap()
    {
        ImageMappingReading::SameFile(id) => id,
        reading => panic!("correct loaded file did not match: {reading:?}"),
    };

    fs::rename(&recorded_path, &renamed).unwrap();
    // Copy the same bytes to the exact same old path. Only the file object is
    // different; a pathname or SHA-256 comparison cannot detect replacement.
    fs::copy(&this_test, &recorded_path).unwrap();
    let replacement = lock_image_file(&recorded_path).unwrap();
    assert_ne!(
        loaded_id,
        cerebellum_windows::file_identity(replacement.read_only_handle()).unwrap()
    );
    assert!(
        matches!(
            process.image_mapping(&replacement).unwrap(),
            ImageMappingReading::NtStatus(_)
        ),
        "different file at the original image path matched"
    );
    assert_eq!(
        process
            .image_mapping(&lock_image_file(&renamed).unwrap())
            .unwrap(),
        ImageMappingReading::SameFile(loaded_id),
        "the moved file still backs the loaded image"
    );
}

#[test]
fn windows_image_mapping_observes_an_in_place_write_to_a_running_image() {
    let (fixture, original) = running_image();
    let process = retain_image_process(fixture.child.as_ref().unwrap().id()).unwrap();
    let before = fs::read(&original).unwrap();
    let locked = lock_image_file(&original).unwrap();
    let identity = cerebellum_windows::file_identity(locked.read_only_handle()).unwrap();
    assert_eq!(
        process.image_mapping(&locked).unwrap(),
        ImageMappingReading::SameFile(identity)
    );
    drop(locked);

    // This is an ordinary append to the owned fixture. Do not hold a locking
    // file handle during it: the observation must be about the image section.
    fs::OpenOptions::new()
        .append(true)
        .share_mode(0x7) // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        .open(&original)
        .and_then(|mut file| file.write_all(b"owned fixture append"))
        .expect("a running image allowed a same-object append on the reviewed hosts");
    let locked = lock_image_file(&original).unwrap();
    assert_eq!(
        cerebellum_windows::file_identity(locked.read_only_handle()).unwrap(),
        identity
    );
    let after = fs::read(&original).unwrap();
    let mapping = process.image_mapping(&locked).unwrap();
    assert_eq!(
        after.strip_prefix(before.as_slice()),
        Some(b"owned fixture append".as_slice())
    );
    assert_eq!(mapping, ImageMappingReading::SameFile(identity));
    println!("same-object append permitted; class 44 after append: {mapping:?}");
}

#[test]
fn windows_the_change_number_tells_a_write_whose_times_were_set_back() {
    use cerebellum_windows::{file_change_number, file_change_time, set_file_times};
    use std::os::windows::fs::MetadataExt;

    let (fixture, original) = running_image();
    // Overwriting needs more access than appending, and the reviewed hosts
    // refuse it for a running image. Write to a copy that nothing maps.
    let running = fs::OpenOptions::new()
        .write(true)
        .share_mode(0x7)
        .open(&original);
    println!("open a running image to overwrite it: {running:?}");
    drop(running);
    let copy = fixture.dir.join("copy.exe");
    fs::copy(&original, &copy).unwrap();
    let facts = || {
        let locked = lock_image_file(&copy).unwrap();
        let file = locked.read_only_handle();
        let metadata = file.metadata().unwrap();
        (
            (
                metadata.len(),
                metadata.last_write_time(),
                file_change_time(file).unwrap(),
            ),
            file_change_number(file).unwrap(),
        )
    };
    let (stamp, number) = facts();
    if number == 0 {
        println!("not measured: this volume keeps no change journal");
        return;
    }
    assert_eq!(facts(), (stamp, number), "reading the file changed it");

    let mut file = fs::OpenOptions::new().write(true).open(&copy).unwrap();
    file.write_all(b"MZ").unwrap();
    file.sync_all().unwrap();
    set_file_times(&file, stamp.1 as i64, stamp.2).unwrap();
    drop(file);
    let (after, new_number) = facts();
    assert_eq!(after, stamp, "the stamp alone shows the write");
    assert_ne!(new_number, number, "the write left no change number");
}
