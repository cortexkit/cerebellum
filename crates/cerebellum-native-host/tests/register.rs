#[cfg(target_os = "macos")]
mod macos {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use cerebellum_bridge_protocol::{EXTENSION_ORIGIN, NATIVE_HOST_NAME};
    use serde_json::{json, Value};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = PathBuf::from(format!(
                "/tmp/cknh-register-{label}-{}-{nonce}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(fs::canonicalize(path).unwrap())
        }

        fn home(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn binary() -> PathBuf {
        cortexkit_test_support::ckdev_binary(env!("CARGO_BIN_EXE_ck-cerebellum-native-host"))
    }

    fn register(home: &Path) -> Output {
        run(home, &["--register"])
    }

    fn run(home: &Path, args: &[&str]) -> Output {
        Command::new(binary())
            .args(args)
            .env("HOME", home)
            .output()
            .expect("run native-host registration")
    }

    fn manifest_path(home: &Path) -> PathBuf {
        home.join(format!(
            "Library/Application Support/Google/Chrome/NativeMessagingHosts/{NATIVE_HOST_NAME}.json"
        ))
    }

    fn chrome_directory(home: &Path) -> PathBuf {
        home.join("Library/Application Support/Google/Chrome")
    }

    fn assert_success(output: &Output) {
        assert!(output.status.success(), "registration failed: {output:?}");
        assert!(output.stdout.is_empty(), "registration wrote stdout");
        assert!(output.stderr.is_empty(), "registration wrote stderr");
    }

    fn assert_refusal(output: &Output, reason: &str) {
        assert_eq!(output.status.code(), Some(1), "refusal: {output:?}");
        assert!(output.stdout.is_empty(), "a refusal wrote stdout");
        let stderr = String::from_utf8(output.stderr.clone()).unwrap();
        assert!(
            stderr.ends_with('\n'),
            "refusal lacked its newline: {stderr:?}"
        );
        assert_eq!(stderr.bytes().filter(|byte| *byte == b'\n').count(), 1);
        assert!(
            stderr.contains(reason),
            "refusal did not name {reason}: {stderr:?}"
        );
    }

    #[test]
    fn registration_waits_for_chrome_to_create_its_own_folder() {
        let scratch = Scratch::new("not-opened");
        let output = register(scratch.home());

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(
            output.stdout,
            b"Google Chrome wasn't opened yet. Open it once; Browser and Computer Use connects to it by itself afterwards.\n"
        );
        assert!(output.stderr.is_empty(), "{output:?}");
        assert_eq!(fs::read_dir(scratch.home()).unwrap().count(), 0);
    }

    #[test]
    fn fresh_registration_writes_the_pinned_manifest_privately() {
        let scratch = Scratch::new("fresh");
        fs::create_dir_all(chrome_directory(scratch.home())).unwrap();
        let output = register(scratch.home());
        assert_success(&output);

        let path = manifest_path(scratch.home());
        let bytes = fs::read(&path).unwrap();
        let actual: Value = serde_json::from_slice(&bytes).unwrap();
        let executable = fs::canonicalize(binary()).unwrap();
        assert_eq!(
            actual,
            json!({
                "name": NATIVE_HOST_NAME,
                "description": "CortexKit Chrome bridge",
                "path": executable,
                "type": "stdio",
                "allowed_origins": [EXTENSION_ORIGIN],
            })
        );
        let mut pretty = serde_json::to_vec_pretty(&actual).unwrap();
        pretty.push(b'\n');
        assert_eq!(
            bytes, pretty,
            "manifest was not pretty JSON plus one newline"
        );
        let metadata = fs::symlink_metadata(path).unwrap();
        assert!(metadata.file_type().is_file());
        assert_eq!(metadata.nlink(), 1);
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn registration_with_an_extra_argument_reports_it_without_starting_the_relay() {
        let scratch = Scratch::new("extra-argument");
        for (extra, reason) in [
            ("--bogus", "unknown option"),
            ("bogus", "unexpected argument"),
        ] {
            let output = run(scratch.home(), &["--register", extra]);

            assert_eq!(output.status.code(), Some(2), "refusal: {output:?}");
            assert!(output.stdout.is_empty(), "a refusal wrote stdout");
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(
                stderr.lines().next(),
                Some(format!("{reason} \"{extra}\"").as_str()),
                "refusal did not name the extra argument: {stderr:?}"
            );
        }
        assert_eq!(fs::read_dir(scratch.home()).unwrap().count(), 0);
    }

    #[test]
    fn registration_reports_the_path_and_os_error_when_its_target_folder_is_a_file() {
        let scratch = Scratch::new("blocked-directory");
        let path = manifest_path(scratch.home());
        let directory = path.parent().unwrap();
        fs::create_dir_all(directory.parent().unwrap()).unwrap();
        fs::write(directory, b"keep these bytes").unwrap();
        let error = fs::symlink_metadata(&path).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotADirectory);

        let output = register(scratch.home());

        assert_refusal(&output, &format!("{path:?}: {error}"));
        assert_eq!(fs::read(directory).unwrap(), b"keep these bytes");
    }

    #[test]
    fn registration_fails_when_the_chrome_folder_is_unwritable() {
        let scratch = Scratch::new("unwritable");
        let chrome = chrome_directory(scratch.home());
        fs::create_dir_all(&chrome).unwrap();
        fs::set_permissions(&chrome, fs::Permissions::from_mode(0o500)).unwrap();
        let output = register(scratch.home());
        fs::set_permissions(&chrome, fs::Permissions::from_mode(0o700)).unwrap();

        assert_refusal(&output, "could not create manifest directory");
        assert!(!chrome.join("NativeMessagingHosts").exists());
    }

    #[test]
    fn identical_registration_is_a_filesystem_no_op() {
        let scratch = Scratch::new("idempotent");
        fs::create_dir_all(chrome_directory(scratch.home())).unwrap();
        assert_success(&register(scratch.home()));
        let path = manifest_path(scratch.home());
        let original = fs::read(&path).unwrap();
        let old_time = UNIX_EPOCH + Duration::from_secs(12_345);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        let inode = fs::metadata(&path).unwrap().ino();

        assert_success(&register(scratch.home()));

        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(
            metadata.ino(),
            inode,
            "an identical rerun replaced the file"
        );
        assert_eq!(metadata.modified().unwrap(), old_time);
        assert_eq!(fs::read(path).unwrap(), original);
    }

    #[test]
    fn registration_refuses_a_symlink_target() {
        let scratch = Scratch::new("symlink");
        let path = manifest_path(scratch.home());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let outside = scratch.home().join("outside.json");
        fs::write(&outside, b"keep these bytes").unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();

        let output = register(scratch.home());

        assert_refusal(&output, "symlink");
        assert_eq!(fs::read(outside).unwrap(), b"keep these bytes");
        assert!(fs::symlink_metadata(path).unwrap().file_type().is_symlink());
    }

    #[test]
    fn registration_refuses_a_hard_linked_target() {
        let scratch = Scratch::new("hard-link");
        let path = manifest_path(scratch.home());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"keep these bytes").unwrap();
        let other = scratch.home().join("other-name.json");
        fs::hard_link(&path, &other).unwrap();

        let output = register(scratch.home());

        assert_refusal(&output, "more than one link");
        assert_eq!(fs::read(path).unwrap(), b"keep these bytes");
        assert_eq!(fs::read(other).unwrap(), b"keep these bytes");
    }

    #[test]
    fn unregister_then_register_restores_the_original_manifest() {
        let scratch = Scratch::new("unregister");
        fs::create_dir_all(chrome_directory(scratch.home())).unwrap();
        assert_success(&register(scratch.home()));
        let path = manifest_path(scratch.home());
        let original = fs::read(&path).unwrap();

        assert_success(&run(scratch.home(), &["--unregister"]));
        assert!(!path.exists());
        assert!(path.parent().unwrap().is_dir());
        assert_success(&run(scratch.home(), &["--unregister"]));
        assert_success(&register(scratch.home()));
        assert_eq!(fs::read(path).unwrap(), original);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn unregister_removes_both_linux_manifests_without_requiring_the_build_gate() {
    use std::fs;

    use cerebellum_bridge_protocol::NATIVE_HOST_NAME;

    let scratch = cortexkit_test_support::ScratchDir::new("cknh-unregister");
    let binary =
        cortexkit_test_support::ckdev_binary(env!("CARGO_BIN_EXE_ck-cerebellum-native-host"));
    let base = scratch.path().join("chrome-config");
    let chrome = base.join("google-chrome/NativeMessagingHosts");
    let chromium = base.join("chromium/NativeMessagingHosts");
    let name = format!("{NATIVE_HOST_NAME}.json");
    let contents =
        serde_json::json!({"name": NATIVE_HOST_NAME, "path": fs::canonicalize(&binary).unwrap()});
    for directory in [&chrome, &chromium] {
        fs::create_dir_all(directory).unwrap();
        fs::write(directory.join(&name), contents.to_string()).unwrap();
    }

    let run = || {
        std::process::Command::new(&binary)
            .arg("--unregister")
            .env("HOME", scratch.path().join("home"))
            .env("XDG_CONFIG_HOME", scratch.path().join("xdg"))
            .env("CHROME_CONFIG_HOME", &base)
            .output()
            .unwrap()
    };
    let output = run();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    for directory in [&chrome, &chromium] {
        assert!(!directory.join(&name).exists());
        assert!(directory.is_dir());
    }

    let blocked = chrome.join(&name);
    fs::create_dir(&blocked).unwrap();
    fs::write(chromium.join(&name), contents.to_string()).unwrap();
    let output = run();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr.lines().count(), 1, "{stderr:?}");
    assert!(stderr.contains(&format!("{blocked:?}")), "{stderr:?}");
    assert!(blocked.is_dir());
    assert!(!chromium.join(&name).exists());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn registration_with_an_unbound_gate_prints_the_neutral_message_and_exits_two() {
    #[cfg(target_os = "linux")]
    let revision = option_env!("CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION");
    #[cfg(target_os = "windows")]
    let revision = option_env!("CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION");
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let revision = None;
    if cerebellum_bridge_protocol::bridge_enabled(revision) {
        assert!(cerebellum_native_host::check_build_gate().is_ok());
        return;
    }
    const MESSAGE: &str = "native messaging is not enabled in this build";
    let error = cerebellum_native_host::run().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(error.to_string(), MESSAGE);
    let home =
        std::env::temp_dir().join(format!("cknh-register-unsupported-{}", std::process::id()));
    #[allow(
        clippy::disallowed_methods,
        reason = "this standalone registration probe only runs the native messaging host"
    )]
    let output = std::process::Command::new(cortexkit_test_support::ckdev_binary(env!(
        "CARGO_BIN_EXE_ck-cerebellum-native-host"
    )))
    .arg("--register")
    .env("HOME", &home)
    .output()
    .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, format!("{MESSAGE}\n").as_bytes());
    assert!(!home.exists());
}
