use super::*;
use crate::private_fs::{create_dir_all, tighten_data_tree};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};

struct Fixture {
    root: PathBuf,
    folder: PathBuf,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "permission-file-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let folder = root.join("journal");
        let file = folder.join("agent-grants.json");
        create_dir_all(&folder).unwrap();
        fs::write(&file, b"permissions").unwrap();
        Self { root, folder, file }
    }

    fn refuses(&self, path: &Path) {
        let error = read(&self.root, &self.file).unwrap_err();
        assert_eq!(untrusted_entry(&error), Some(path));
    }

    fn trusts(&self) {
        assert_eq!(read(&self.root, &self.file).unwrap(), b"permissions");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn mode(path: &Path, bits: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
}

#[test]
fn writable_folder_or_file_is_refused_but_readable_folder_is_trusted() {
    let fx = Fixture::new();
    mode(&fx.root, 0o775);
    fx.refuses(&fx.root);
    mode(&fx.root, 0o755);
    mode(&fx.folder, 0o775);
    fx.refuses(&fx.folder);
    mode(&fx.folder, 0o755);
    mode(&fx.file, 0o666);
    fx.refuses(&fx.file);
    mode(&fx.file, 0o644);
    fx.trusts();
}

/// Closing the folder and file keeps the module working, but it also removes
/// the only sign that another account could have edited the file. A caller that
/// wants to know has to check first.
#[test]
fn only_a_check_before_startup_closes_them_sees_that_the_folder_or_file_was_open() {
    for (folder, file) in [(0o777, 0o666), (0o755, 0o666), (0o777, 0o600)] {
        let fx = Fixture::new();
        mode(&fx.folder, folder);
        mode(&fx.file, file);
        fx.refuses(if folder == 0o777 {
            &fx.folder
        } else {
            &fx.file
        });
        assert_eq!(tighten_data_tree(&fx.root), 0);
        fx.trusts();
    }
}

#[test]
fn an_absent_file_cannot_hide_a_writable_folder() {
    let fx = Fixture::new();
    fs::remove_file(&fx.file).unwrap();
    assert_eq!(
        read(&fx.root, &fx.file).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    mode(&fx.folder, 0o777);
    fx.refuses(&fx.folder);
}

#[test]
fn links_in_the_checked_path_are_refused() {
    use std::os::unix::fs::symlink;

    let fx = Fixture::new();
    let saved = fx.folder.join("saved");
    fs::rename(&fx.file, &saved).unwrap();
    symlink(&saved, &fx.file).unwrap();
    fx.refuses(&fx.file);
    let moved = fx.root.join("moved");
    fs::rename(&fx.folder, &moved).unwrap();
    symlink(&moved, &fx.folder).unwrap();
    fx.refuses(&fx.folder);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_extended_permissions_are_checked_even_when_mode_is_private() {
    fn add(path: &Path, rule: &str) {
        let status = std::process::Command::new("/bin/chmod")
            .args(["+a", rule])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    let fx = Fixture::new();
    add(&fx.folder, "everyone allow list,search");
    fx.trusts();
    add(&fx.file, "everyone allow write");
    fx.refuses(&fx.file);

    let fx = Fixture::new();
    add(&fx.folder, "everyone allow add_file");
    fx.refuses(&fx.folder);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_named_access_list_writes_are_in_the_mode_mask() {
    let fx = Fixture::new();
    let status = std::process::Command::new("setfacl")
        .args(["-m", "u:65534:rwx"])
        .arg(&fx.folder)
        .status();
    match status {
        Ok(status) => assert!(status.success()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            eprintln!("NOT VERIFIED: setfacl is not installed");
            return;
        }
        Err(error) => panic!("start setfacl: {error}"),
    }
    fx.refuses(&fx.folder);
    assert!(std::process::Command::new("setfacl")
        .args(["-m", "m:rx"])
        .arg(&fx.folder)
        .status()
        .unwrap()
        .success());
    fx.trusts();
}
