use super::*;
use cortexkit_test_support::ScratchDir;

#[test]
fn unregister_removes_only_the_owned_manifest_and_keeps_its_directory() {
    let scratch = ScratchDir::new("unregister-ownership");
    let home = fs::canonicalize(scratch.path()).unwrap();
    // LOCALAPPDATA is an ordinary path, without the prefix that canonicalize adds.
    #[cfg(windows)]
    let home = windows::chrome_path(&home);
    let executable = home.join("host.exe");
    let other_executable = home.join("other.exe");
    fs::write(&executable, b"this program").unwrap();
    fs::write(&other_executable, b"another program").unwrap();
    let directory = home.join("NativeMessagingHosts");
    let path = write_manifest_at(&directory, &executable).unwrap();
    let original = fs::read(&path).unwrap();
    let expected = manifest_executable_text(&executable).unwrap();

    for contents in [
        json!({"name": NATIVE_HOST_NAME, "path": manifest_executable_text(&other_executable).unwrap()}).to_string(),
        json!({"name": "some.other.host", "path": expected}).to_string(),
        "not valid JSON".to_owned(),
    ] {
        fs::write(&path, &contents).unwrap();
        remove_owned_manifest(&path, &expected).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), contents);
    }

    fs::write(&path, &original).unwrap();
    remove_owned_manifest(&path, &expected).unwrap();
    assert!(!path.exists());
    assert!(directory.is_dir());
    remove_owned_manifest(&path, &expected).unwrap();
    assert!(!path.exists());
    assert!(directory.is_dir());
    assert_eq!(write_manifest_at(&directory, &executable).unwrap(), path);
    assert_eq!(fs::read(path).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn unregister_refuses_a_symbolic_link_to_the_directory_or_manifest() {
    use std::os::unix::fs::symlink;

    let scratch = ScratchDir::new("unregister-symlink");
    let home = fs::canonicalize(scratch.path()).unwrap();
    let executable = home.join("host");
    fs::write(&executable, b"this program").unwrap();
    let expected = manifest_executable_text(&executable).unwrap();
    let destination = home.join("destination");
    let original_path = write_manifest_at(&destination, &executable).unwrap();
    let original = fs::read(&original_path).unwrap();

    let linked_directory = home.join("linked-directory");
    symlink(&destination, &linked_directory).unwrap();
    let path_through_link = linked_directory.join(original_path.file_name().unwrap());
    let other_directory = home.join("other-directory");
    fs::create_dir(&other_directory).unwrap();
    let linked_manifest = manifest_path_at(&other_directory).unwrap();
    symlink(&original_path, &linked_manifest).unwrap();

    for (path, link) in [
        (path_through_link, linked_directory),
        (linked_manifest.clone(), linked_manifest),
    ] {
        let error = remove_owned_manifest(&path, &expected).unwrap_err();
        assert!(error.contains("refusing symlink"), "{error}");
        assert!(error.contains(&format!("{link:?}")), "{error}");
        assert!(fs::symlink_metadata(link).unwrap().is_symlink());
        assert_eq!(fs::read(&original_path).unwrap(), original);
    }
}
