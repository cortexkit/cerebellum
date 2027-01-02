//! Rejects test code that spawns a browser outside the reviewed paths. On
//! macOS, unit-test spawns through the test helper are checked for headless
//! mode and recorded.

use super::disclaimed_binary_paths::{tokens, Token, TokenKind};
use super::support::source_scan;
use std::path::{Path, PathBuf};

const BRIDGE_PROCESS_TEST: &str =
    "cerebellum-chrome/src/user_browser_bridge/linux/tests/process.rs";
const WINDOWS_LAUNCH_TEST: &str = "cerebellum/tests/desktop/windows_app_state_tests/launch.rs";
const WINDOWS_PROCESS_SECURITY_TEST: &str =
    "cerebellum/tests/browsers/own/windows_launch/real_browser_tests/process_security.rs";
const WINDOWS_INSTALL_GUARD_TEST: &str =
    "cerebellum/tests/browsers/own/windows_launch/real_browser_tests/guard_tests.rs";
const WINDOWS_FIRST_START_SIGNATURE: &str = r#"
    fn first_start(image: &Path, profile: &Path) {
        let mut command = std::process::
"#;
const WINDOWS_FIRST_START: &str = r#"
    Command::new(image);
    command
        .args(["--headless=new", "--no-first-run", "--dump-dom"])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut chrome = cerebellum_windows::spawn::spawn_command(&mut command)
"#;
const LINUX_DESKTOP_LAUNCH_TEST: &str = "cerebellum/tests/desktop/linux_launch_tests.rs";
const LINUX_X11_PICTURE_TEST: &str = "cerebellum/tests/desktop/linux_picture_tests.rs";
const MODULE_LOCK_TEST: &str = "cerebellum/src/module_liveness.rs";
const MODULE_LOCK_FIXTURE: &str = r#"
    const FIXTURE_PREFIX: &str = "cerebellum-module-liveness-";
    const HOLDER_EXE: &str = if cfg!(windows) {
        "ckdev-module-lock-holder.exe"
    } else {
        "ckdev-module-lock-holder"
    };
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let mut nonce = [0; 16];
            getrandom::getrandom(&mut nonce).unwrap();
            #[cfg(windows)]
            let temporary = std::env::temp_dir();
            #[cfg(not(windows))]
            let temporary = PathBuf::from("/tmp");
            let path = temporary.join(format!(
                "{FIXTURE_PREFIX}{:032x}",
                u128::from_ne_bytes(nonce)
            ));
            cerebellum_core::private_fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
"#;
const MODULE_LOCK_IMAGE: &str = r#"
    let fixture = Fixture::new();
    let data_home = fixture.0.join("data");
    cerebellum_core::private_fs::create_dir(&data_home).unwrap();
    let image = fixture.0.join(HOLDER_EXE);
    fs::copy(std::env::current_exe().unwrap(), &image).unwrap();
    let mut command =
"#;
const MODULE_LOCK_SPAWN: &str = r#"
    Command::new(image);
    command
        .args([
            "--exact",
            "module_liveness::tests::module_startup_lock_holder",
            "--ignored",
            "--nocapture",
        ])
        .env("RUST_TEST_THREADS", "1")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    let mut child = cerebellum_windows::spawn::spawn_tokio_command(&mut command).unwrap();
    #[cfg(not(windows))]
    let mut child = command.spawn().unwrap();
"#;
const SHUTDOWN_TEST: &str = "cerebellum/src/main/shutdown_tests.rs";
const SHUTDOWN_FIXTURE: &str = r#"
    const CHILD_EXE: &str = if cfg!(windows) {
        "ckdev-shutdown-child.exe"
    } else {
        "ckdev-shutdown-child"
    };
    const WITH_HOLD: &str = "CEREBELLUM_TEST_SHUTDOWN_HOLD";
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            #[cfg(windows)]
            let temporary = std::env::temp_dir();
            #[cfg(not(windows))]
            let temporary = PathBuf::from("/tmp");
            let mut nonce = [0; 16];
            getrandom::getrandom(&mut nonce).unwrap();
            let path = temporary.join(format!(
                "cerebellum-shutdown-{:032x}",
                u128::from_ne_bytes(nonce)
            ));
            cerebellum_core::private_fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
"#;
const SHUTDOWN_IMAGE: &str = r#"
    let fixture = Fixture::new();
    let image = fixture.0.join(CHILD_EXE);
    std::fs::copy(std::env::current_exe().unwrap(), &image).unwrap();
    let mut command =
"#;
const SHUTDOWN_SPAWN: &str = r#"
    Command::new(image);
    command
        .args([
            "--exact",
            "shutdown_tests::shutdown_child",
            "--ignored",
            "--nocapture",
        ])
        .env("RUST_TEST_THREADS", "1")
        .env_remove(WITH_HOLD)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if held {
        command.env(WITH_HOLD, "1");
    }
    #[cfg(windows)]
    let mut child = cerebellum_windows::spawn::spawn_tokio_command(&mut command).unwrap();
    #[cfg(not(windows))]
    let mut child = command.spawn().unwrap();
"#;
const MACOS_PEER_TEST: &str = "cerebellum-macos/src/peer_attestation.rs";
const MACOS_BARRED_STAND_IN_TEST: &str =
    "cerebellum-browser/src/browser_launch_service/automatic/fixtures/boundaries.rs";
const BARRED_STAND_IN_SOURCE: &str = r#"
    fn prepare_macos_install(path: &Path) -> (PathBuf, PathBuf) {
    use sha2::{Digest, Sha256};
    use std::process::Stdio;
    let bundle = path.join("Fixture.app/Contents");
    fs::create_dir_all(bundle.join("MacOS")).unwrap();
    fs::write(bundle.join("Info.plist"), "disposable command-line fixture").unwrap();
    let selected = bundle.join("MacOS/Google Chrome");
    let staging = path.join("replacement");
    let source = path.join("fixture.c");
    fs::write(&source, STAND_IN).unwrap();
    for (number, fixture) in [(1, &selected), (2, &staging)] {
        let built = std::process::
"#;
const BARRED_STAND_IN_BUILD: &str = r#"
    Command::new("/usr/bin/cc")
        .arg(format!("-DNUMBER={number}"))
        .arg("-o")
        .arg(fixture)
        .arg(&source)
        .stdin(Stdio::null())
        .status().unwrap();
        assert!(built.success(), "the fixture didn't compile: {built}");
        let mut signer = std::process::
"#;
const BARRED_STAND_IN_SIGN: &str = r#"
    Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--identifier", "ckdev.barred-shell",])
        .arg(fixture)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn().unwrap()
"#;
const HARDENED_PEER_SIGN: &str = r#"
    Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--options", "runtime", "--entitlements",])
        .arg(&plist)
        .arg(&signed)
        .output()
"#;
// The macOS ability launcher is production code that the standalone signing
// test binary also compiles with `#[path]`, which makes it test code here. It
// spawns, once, the absolute helper path its caller passes; only a test build
// adds the launcher fixture's child-test arguments.
const ABILITY_LAUNCHER: &str = "cerebellum-ability-service/src/ability_helper/macos.rs";
const ABILITY_LAUNCHER_SPAWN: &str = "spawn_barred_socket(path, arguments)";
const ABILITY_LAUNCHER_ARGUMENTS: &str = r#"
    #[cfg(test)]
    let arguments = self.fixture.arguments.as_slice();
    #[cfg(not(test))]
    let arguments = &[];
"#;
// The only test binary that compiles that launcher. Its signed images are
// copies of its own running executable, and it starts helpers at exactly one
// place, right after checking that the helper path names its own build.
const ABILITY_SIGNING_TEST: &str = "cerebellum/tests/ability_helper_signing.rs";
const ABILITY_SIGNING_COPIES: &str = r#"
    let original = std::env::current_exe().unwrap();
    let staging = image.0.join("fixture-image");
    let launcher = image.0.join("ckdev-ability-service");
    let helper = image.0.join(HARDENED_HELPER);
    copy_bounded(&original, &staging);
    strip_test_image(&staging);
    copy_bounded(&staging, &launcher);
    fs::rename(staging, &helper).unwrap();
"#;
const ABILITY_SIGNING_START: &str = r#"
    own_image(&std::env::current_exe().unwrap(), path)
        .unwrap_or_else(|error| panic!("refusing to start {}: {error}", path.display()));
    launcher.start(UnitKind::Fda, path)
"#;
const READERS_INVENTORY_TEST: &str = "cerebellum/tests/it/readers_review_inventory.rs";
const READERS_METADATA_QUERY: &str = r#"
    Command::new(env!("CARGO"))
        .current_dir(root)
        .args([
            "metadata", "--locked", "--format-version", "1", "--filter-platform", target,
            "--manifest-path", &format!("crates/{package}/Cargo.toml"),
        ])
        .output()
"#;
const READERS_FEATURES_QUERY: &str = r#"
    Command::new(env!("CARGO"))
        .current_dir(root)
        .args([
            "tree", "--locked", "--no-dedupe", "--prefix", "none", "--format", "{p}|{f}",
            "--target", DARWIN_TARGETS[0],
        ])
        .args(args)
        .output()
"#;
const READERS_DEP_INFO_CHECK: &str = r#"
    Command::new(env!("CARGO"));
    command.current_dir(root).args([
        "check", "--release", "--locked", "--message-format", "json", "--target", target,
        "--target-dir", target_dir, "-p", package, "--bin", binary,
    ]);
"#;
const X11_DECODER_SPAWN: &str = r#"
    Command::new("/usr/bin/timeout")
        .args(["5s", &std::env::var("CK_X11_DECODE_PICTURE").unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn().unwrap()
"#;

fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("read browser test sources") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

fn test_module_files(files: &[PathBuf]) -> Vec<PathBuf> {
    let mut selected = source_scan::test_only_module_files(files);
    loop {
        let previous = selected.len();
        for file in files {
            let source = std::fs::read_to_string(file).expect("read test module declarations");
            let tests = if selected.contains(file)
                || file.components().any(|part| part.as_os_str() == "tests")
            {
                source
            } else {
                source_scan::test_source(&source)
            };
            let words = tokens(&tests);
            // Explicit #[path] test modules do not follow Rust's usual file
            // naming rules. Follow their helpers as well as conventional modules.
            for attribute in words.windows(6) {
                if attribute[0].text == "#"
                    && attribute[1].text == "["
                    && attribute[2].text == "path"
                    && attribute[3].text == "="
                    && attribute[4].kind == TokenKind::Literal
                    && attribute[5].text == "]"
                {
                    let module = file
                        .parent()
                        .unwrap()
                        .join(&attribute[4].text)
                        .canonicalize()
                        .expect("explicit test module exists");
                    for candidate in files {
                        // Compare resolved paths: a file reached through a
                        // symlink (macOS /var and /tmp, a target directory on
                        // another volume) must still match its #[path] module.
                        let Ok(resolved) = candidate.canonicalize() else {
                            continue;
                        };
                        if (resolved == module || resolved.starts_with(module.with_extension("")))
                            && !selected.contains(candidate)
                        {
                            selected.push(candidate.clone());
                        }
                    }
                }
            }
        }
        if selected.len() == previous {
            return selected;
        }
    }
}

fn last_simple_binding(before: &[Token], name: &str) -> Option<usize> {
    before
        .windows(3)
        .rposition(|words| words[0].text == "let" && words[1].text == name && words[2].text == "=")
}

fn fixture_binding(path: &str, before: &[Token], name: &str) -> bool {
    let Some(binding) = last_simple_binding(before, name) else {
        return false;
    };
    let expression: Vec<&str> = before[binding + 3..]
        .iter()
        .map(|token| token.text.as_str())
        .collect();
    expression.starts_with(&["std", "::", "env", "::", "current_exe", "(", ")"])
        || (path == "cerebellum/tests/conformance.rs"
            && expression.starts_with(&["support", "::", "daemon_binary", "(", "ckdev-cerebellum"]))
        // Windows' own tool for access lists, taken from the system directory. The
        // test that starts the module in folders it can't make private uses it to
        // set those folders up. It never launches a browser.
        || (path == "cerebellum/tests/conformance.rs"
            && name == "icacls"
            && expression.starts_with(&[
                "cerebellum_windows", "::", "windows_system_directory", "(", ")",
                ".", "unwrap", "(", ")", ".", "join", "(", "icacls.exe", ")", ";",
            ]))
        // Offline CLI inspection launches the module fixture, never a browser.
        || (path == "cerebellum/tests/manifest_flag.rs"
            && expression.starts_with(&["support", "::", "daemon_binary", "(", "ckdev-cerebellum-manifest"]))
        // Here the module prints its manifest and stops at a full pipe.
        || (path == "cerebellum/tests/windows_closed_program.rs"
            && expression.starts_with(&[
                "cortexkit_test_support", "::", "ckdev_binary", "(",
                "env", "!", "(", "CARGO_BIN_EXE_ck-cerebellum", ")", ")", ";",
            ]))
        // The ACL proof starts the CI-built module; its registration pipe never
        // acknowledges HELLO, so the browser service is not started.
        || (path == WINDOWS_PROCESS_SECURITY_TEST && name == "binary"
            && expression.starts_with(&["stage_production_binary", "(", "exe", ")", "?", ";"]))
        // `ck-cerebellum doctor` reads files and prints a document; it never
        // launches a browser.
        || (matches!(path, "cerebellum/tests/doctor.rs" | "cerebellum/tests/doctor_windows.rs")
            && expression.starts_with(&["support", "::", "daemon_binary", "(", "ckdev-cerebellum-doctor"]))
        // The managed-settings cases relaunch a ckdev- copy of the calling
        // test binary in a fenced process, never a browser.
        || (path == "cerebellum/tests/support/managed_settings.rs"
            && name == "exe"
            && expression.starts_with(&[
                "super", "::", "support", "::", "daemon_binary", "(", "ckdev-cerebellum-settings",
            ]))
        // The live registration suite's launcher runs the module the test
        // names in NONCE_LAUNCH_PROGRAM (the test-built ck-cerebellum), never
        // a browser; any other source for its program is refused.
        || (path == "cerebellum/tests/support/nonce_launcher.rs"
            && name == "program"
            && expression.starts_with(&[
                "std", "::", "env", "::", "var_os", "(", "NONCE_LAUNCH_PROGRAM", ")",
            ]))
        // These tests relaunch only a ckdev- copy of their own test executable,
        // never an arbitrary binary or browser.
        || (matches!(path,
                "cerebellum/src/desktop_tests/operator_confirm_tests.rs"
                | "cerebellum-browser/src/windows_launch/launcher/tests/teardown.rs"
                | "cerebellum/tests/doctor_windows.rs")
            && expression.starts_with(&[
                "cortexkit_test_support", "::", "ckdev_binary", "(",
                "std", "::", "env", "::", "current_exe", "(", ")",
                ".", "unwrap", "(", ")", ")", ";",
            ]))
        || (path == "cerebellum-browser/src/browser_launch_service.rs"
            && expression.starts_with(&[
                "crate",
                "::",
                "content_named_fixture",
                "::",
                "content_named_fixture",
                "(",
                "chromium-named",
                ",",
                "Chromium",
                ",",
                "&",
                "bytes",
            ]))
        || (path == "cerebellum-macos/src/launch.rs"
            && expression.starts_with(&["relocated_test_executable", "(", ")"]))
        || (path == "cerebellum-macos/tests/preview_hide.rs"
            && name == "child"
            && preview_skip_relocation(before, binding, &expression))
        || (path == "cerebellum-macos/src/pinned_executable.rs"
            && name == "launch"
            && pinned_helper_relocation(before, binding, &expression))
}

// The interactive Windows runner supplies a separate signed GUI fixture to
// check that an unrelated window isn't granted access. It isn't a browser.
fn windows_unrelated_fixture_binding(before: &[Token]) -> bool {
    let Some(binding) = last_simple_binding(before, "executable") else {
        return false;
    };
    before.get(binding + 3..binding + 8).is_some_and(|value| {
        value[2].kind == TokenKind::Literal
            && value.iter().map(|token| token.text.as_str()).eq([
                "required",
                "(",
                "CK_WINDOWS_LAUNCH_UNRELATED_EXE",
                ")",
                ";",
            ])
    })
}

// The pin regression launches a private copy of its own test binary, not a
// browser. Approve only the reviewed fixture construction and pin selection.
fn pinned_helper_relocation(before: &[Token], binding: usize, expression: &[&str]) -> bool {
    if !expression.starts_with(&[
        "pin", ".", "path_for", "(", "&", "fixture", ".", "module", ")", ".", "unwrap", "(", ")",
        ";",
    ]) {
        return false;
    }
    let words: Vec<&str> = before[..binding]
        .iter()
        .map(|token| token.text.as_str())
        .collect();
    let last_binding = |name| {
        words
            .windows(3)
            .rposition(|w| w == ["let", name, "="])
            .map(|at| &words[at + 3..])
    };
    let own_fixture = last_binding("fixture")
        .is_some_and(|value| value.starts_with(&["Fixture", "::", "new", "(", ")", ";"]));
    let pinned = last_binding("pin")
        .is_some_and(|value| value.starts_with(&["fixture", ".", "pin", "(", ")", ";"]));
    let copy = [
        "fs",
        "::",
        "copy",
        "(",
        "std",
        "::",
        "env",
        "::",
        "current_exe",
        "(",
        ")",
        ".",
        "unwrap",
        "(",
        ")",
        ",",
        "&",
        "module",
        ")",
    ];
    own_fixture && pinned && words.windows(copy.len()).any(|w| w == copy)
}

// Integration tests cannot call launch.rs's cfg(test) relocation helper.
// preview_hide instead copies its own binary into a private /tmp directory;
// approve that provenance only, never an arbitrary executable named `child`.
fn preview_skip_relocation(before: &[Token], binding: usize, expression: &[&str]) -> bool {
    let child = ["directory", ".", "join", "(", "preview-hide", ")", ";"];
    if !expression.starts_with(&child) {
        return false;
    }
    let words: Vec<&str> = before[..binding]
        .iter()
        .map(|token| token.text.as_str())
        .collect();
    let last_binding = |name| {
        words
            .windows(3)
            .rposition(|w| w == ["let", name, "="])
            .map(|at| &words[at + 3..])
    };
    let own_binary = last_binding("executable").is_some_and(|value| {
        value.starts_with(&["std", "::", "env", "::", "current_exe", "(", ")"])
    });
    let private_directory = last_binding("directory").is_some_and(|value| {
        value.starts_with(&[
            "std",
            "::",
            "path",
            "::",
            "PathBuf",
            "::",
            "from",
            "(",
            "format",
            "!",
            "(",
            "/tmp/cerebellum-preview-skip-{}-{nonce}",
            ",",
            "std",
            "::",
            "process",
            "::",
            "id",
            "(",
            ")",
        ])
    });
    let create = [
        "std",
        "::",
        "fs",
        "::",
        "DirBuilder",
        "::",
        "new",
        "(",
        ")",
        ".",
        "mode",
        "(",
        "0o700",
        ")",
        ".",
        "create",
        "(",
        "&",
        "directory",
        ")",
    ];
    let copy = [
        "std",
        "::",
        "fs",
        "::",
        "copy",
        "(",
        "executable",
        ",",
        "&",
        "child",
        ")",
    ];
    own_binary
        && private_directory
        && words.windows(create.len()).any(|w| w == create)
        && expression[child.len()..]
            .windows(copy.len())
            .any(|w| w == copy)
}

fn token_positions<'a>(words: &'a [Token], snippet: &str) -> impl Iterator<Item = usize> + 'a {
    let pattern = tokens(snippet);
    words
        .windows(pattern.len())
        .enumerate()
        .filter_map(move |(index, window)| {
            window
                .iter()
                .zip(&pattern)
                .all(|(actual, expected)| {
                    actual.kind == expected.kind && actual.text == expected.text
                })
                .then_some(index)
        })
}

fn copied_test_spawn(
    words: &[Token],
    command: usize,
    fixture: &str,
    image: &str,
    spawn: &str,
) -> bool {
    // The test can only copy its own executable into a newly created private
    // directory and run the named ignored test, never an arbitrary path.
    token_positions(&words[..command], fixture).count() == 1
        && token_positions(&words[..command], image)
            .last()
            .is_some_and(|start| start + tokens(image).len() == command)
        && token_positions(&words[command..], spawn).next() == Some(0)
}

fn macos_peer_fixture_spawn(words: &[Token], command: usize) -> bool {
    let has = |snippet| token_positions(words, snippet).next().is_some();
    // The code-signing flag test can only sign a private copy of its own image
    // and relaunch that copy (or the original) as the ignored socket client.
    has(r#"std::fs::DirBuilder::new().mode(0o700).create(&directory).unwrap()"#)
        && has(r#"
            let mut executable = std::env::current_exe().unwrap();
            if hardened {
                let signed = directory.join("hardened-peer");
                std::fs::copy(&executable, &signed).unwrap();
        "#)
        && has("executable = signed; }")
        && token_positions(words, "executable").count() == 4
        && token_positions(words, "signed").count() == 4
        && (token_positions(words, HARDENED_PEER_SIGN).eq([command])
            || token_positions(
                words,
                r#"Command::new(executable).args([
                    "--exact", "peer_attestation::tests::socket_client_fixture", "--ignored",
                ])"#,
            )
            .eq([command]))
}

fn macos_barred_stand_in_spawn(words: &[Token], command: usize) -> bool {
    // Approve only the two commands that compile the test's own small program
    // into its private temporary directory and sign it there.
    let start = token_positions(words, BARRED_STAND_IN_SOURCE).collect::<Vec<_>>();
    let [start] = start[..] else { return false };
    let build = start + tokens(BARRED_STAND_IN_SOURCE).len();
    let sign = build + tokens(BARRED_STAND_IN_BUILD).len();
    (command == build || command == sign)
        && token_positions(words, BARRED_STAND_IN_BUILD).eq([build])
        && token_positions(words, BARRED_STAND_IN_SIGN).eq([sign])
        && words.iter().any(|word| {
            word.kind == TokenKind::Literal
                && word.text.contains("int main(int count, char **arguments)")
                && !["exec", "spawn", "system", "fork", "popen"]
                    .iter()
                    .any(|start| word.text.contains(start))
        })
        && token_positions(words, "prepare_macos_install").count() == 2
        && token_positions(words, "prepare_macos_install(&path)").count() == 1
        && token_positions(words, "let path =").count() == 1
        && token_positions(
            words,
            r#"
            let root = Path::new("/tmp").join(format!(
                "ckdev-barred-fixture-{}-{nonce}-{}",
                std::process::id(),
                NEXT_FIXTURE.fetch_add(1, SeqCst),
            ));
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            let path = root.canonicalize().unwrap();
            "#,
        )
        .count()
            == 1
}

fn windows_copied_chrome_first_start(words: &[Token], command: usize) -> bool {
    // The install guard warms only the two Chrome copies from its test home,
    // using the fixed headless command and a profile in that same home.
    token_positions(words, WINDOWS_FIRST_START_SIGNATURE)
        .map(|start| start + tokens(WINDOWS_FIRST_START_SIGNATURE).len())
        .eq([command])
        && token_positions(words, WINDOWS_FIRST_START).eq([command])
        && token_positions(words, "first_start(").count() == 2
        && token_positions(
            words,
            r#"
            let images = TestHome::new();
            let program_files = images.0.join("program-files");
            let machine = program_files.join(r"Google\Chrome\Application");
            let per_user = images.0.join(r"per-user\Application");
            let source = installed_chrome();
            copy_application(source.parent().unwrap(), &machine);
            copy_application(source.parent().unwrap(), &per_user);
        "#,
        )
        .count()
            == 1
        && token_positions(
            words,
            r#"
            for (image, bypassed) in [
                (per_user.join("chrome.exe"), true),
                (machine.join("chrome.exe"), false),
            ] {
                first_start(&image, &images.0.join("first-start"));
        "#,
        )
        .count()
            == 1
}

fn ability_launcher_spawn(words: &[Token], spawn: usize) -> bool {
    token_positions(words, ABILITY_LAUNCHER_SPAWN).eq([spawn])
        && token_positions(words, ABILITY_LAUNCHER_ARGUMENTS).count() == 1
        && token_positions(words, "let arguments").count() == 2
        && token_positions(words, "if !path.is_absolute()").count() == 1
}

/// Whether the signing test binary still launches only images of its own
/// build: both signed images are copied from its running executable, and its
/// single launcher start follows the own-image check on that executable.
fn ability_signing_provenance(source: &str) -> bool {
    let words = tokens(source);
    let count = |snippet| token_positions(&words, snippet).count();
    count(ABILITY_SIGNING_COPIES) == 1
        && count(ABILITY_SIGNING_START) == 1
        && count(".start(") == 1
        && count("::start(") == 0
}

fn linux_bridge_fixture_spawn(words: &[Token], command: usize) -> bool {
    let has = |snippet| token_positions(words, snippet).next().is_some();
    match words.get(command + 4).map(|word| word.text.as_str()) {
        // The parent and client re-exec only copies of the test binary, not a
        // browser. Check both launch sites, including the client path handed
        // down by the parent-launching test via CK_FIXTURE_CLIENT.
        Some("image") => {
            token_positions(words, "Command::new(image)").eq([command])
                && token_positions(words, "fixture_command").count() == 3
                && token_positions(words, ".connect(").count() == 11
                && token_positions(words, "fixture.connect(&fixture.host, true)").count() == 8
                && has(r#"let copy = copy_into(&fixture.host, "elsewhere");
                    let mut elsewhere = fixture.connect(&copy, true);"#)
                && has("fixture.connect(&fixture.host, false)")
                && has(r#"
                    fn fixture_command(image: impl AsRef<std::ffi::OsStr>) -> Command {
                        let mut command = Command::new(image);
                        command.args(["--exact", FIXTURE, "--ignored", "--nocapture"]).stdout(Stdio::null());
                        command
                    }
                "#)
                && has(r#"
                    let variable = |name| std::env::var_os(name).expect("missing fixture input");
                    if variable("CK_FIXTURE_ROLE") == "parent" {
                        let status = fixture_command(variable("CK_FIXTURE_CLIENT"))
                "#)
                && has(r#"
                    fixture_command(&self.parent)
                        .env("CK_FIXTURE_ROLE", "parent")
                        .env("CK_FIXTURE_CLIENT", image)
                "#)
                && has(r#"
                    for image in [&fixture.unsigned, &fixture.parent, &fixture.invalid] {
                        let _listener = fixture.bind(image);
                        let mut peer = fixture.connect(image, true);
                "#)
                && has(r#"
                    let unsigned = folder.join(HOST_NAME);
                    fs::copy(std::env::current_exe().unwrap(), &unsigned).unwrap();
                    let parent = copy_and_sign(&unsigned, "test-parent", "parent");
                    let host = copy_and_sign(&unsigned, "host", "host");
                    let invalid = copy_into(&host, "invalid");
                "#)
                && has("let fixture = Self { root, parent, host, unsigned, invalid, };")
                && has(r#"
                    fn copy_and_sign(unsigned: &Path, role: &str, folder: &str) -> PathBuf {
                        let destination = copy_into(unsigned, folder);
                "#)
                && has(r#"
                    sign_image(&destination, TEST_SIGNER, role.parse().unwrap(), target).unwrap();
                    destination
                    }
                "#)
                && has(r#"
                    let destination = folder.join(HOST_NAME);
                    fs::copy(unsigned, &destination).unwrap();
                    destination
                    }
                "#)
        }
        _ => false,
    }
}

fn violations(path: &str, source: &str) -> Vec<String> {
    let tokens = tokens(source);
    let mut found = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.kind != TokenKind::Identifier {
            continue;
        }
        let at = |offset: usize| tokens.get(index + offset).map(|token| token.text.as_str());
        if token.text == "Command" && at(1) == Some("as") {
            found.push(format!(
                "{}: Command aliases bypass the test launch scan",
                token.line
            ));
        }
        let raw_barrier = matches!(token.text.as_str(), "cerebellum_macos" | "cerebellum_linux")
            && at(1) == Some("::")
            && at(2).is_some_and(|name| name.starts_with("spawn_barred"));
        let bare_barrier = token.text.starts_with("spawn_barred")
            && at(1) == Some("(")
            && !index.checked_sub(1).is_some_and(|previous| {
                matches!(tokens[previous].text.as_str(), "fn" | "." | "::")
            });
        let platform_launcher = matches!(
            token.text.as_str(),
            "MacOsProcessLauncher" | "LinuxProcessLauncher"
        ) && at(1) == Some("::")
            && at(2) == Some("new");
        // On macOS, unit tests reach the platform launcher's cfg(test) spawn
        // helper, which checks for headless mode. Integration tests link the
        // shipped library, where that helper is absent, so they must not
        // construct a platform launcher at all.
        if platform_launcher && !path.starts_with("cerebellum-browser/src/") {
            found.push(format!(
                "{}: platform launcher bypasses the test seam",
                token.line
            ));
        }
        if raw_barrier || bare_barrier {
            let argument = if bare_barrier { 2 } else { 4 };
            let fixed_fixture = at(argument) == Some("Path")
                && at(argument + 1) == Some("::")
                && at(argument + 2) == Some("new")
                && at(argument + 3) == Some("(")
                && matches!(at(argument + 4), Some("/bin/sleep" | "/bin/sh"));
            let name = if at(argument) == Some("&") {
                at(argument + 1)
            } else {
                at(argument)
            };
            let self_fixture = path == "cerebellum-macos/src/launch.rs"
                && name.is_some_and(|name| fixture_binding(path, &tokens[..index], name));
            let ability_launcher =
                path == ABILITY_LAUNCHER && bare_barrier && ability_launcher_spawn(&tokens, index);
            if !fixed_fixture && !self_fixture && !ability_launcher {
                found.push(format!(
                    "{}: raw browser barrier bypasses test_browser",
                    token.line
                ));
            }
        }
        if token.text != "Command" || at(1) != Some("::") || at(2) != Some("new") {
            continue;
        }
        let argument = tokens.get(index + 4);
        let fixed_cli = argument.is_some_and(|arg| {
            arg.kind == TokenKind::Literal
                && matches!(
                    arg.text.as_str(),
                    "/bin/sh"
                        | "/bin/sleep"
                        | "/bin/ps"
                        | "/bin/kill"
                        | "kill"
                        | "/usr/bin/sqlite3"
                        | "/usr/sbin/ioreg"
                        | "/usr/sbin/sysctl"
                )
        });
        let self_reexec = at(4) == Some("std")
            && at(5) == Some("::")
            && at(6) == Some("env")
            && at(7) == Some("::")
            && at(8) == Some("current_exe");
        // Permit known self-reexec bindings, not arbitrary variables with the
        // same names. A new dynamic executable needs review of its provenance.
        let name = if at(4) == Some("&") { at(5) } else { at(4) };
        let relocated_fixture =
            name.is_some_and(|name| fixture_binding(path, &tokens[..index], name));
        let copied_test = match path {
            MODULE_LOCK_TEST => copied_test_spawn(
                &tokens,
                index,
                MODULE_LOCK_FIXTURE,
                MODULE_LOCK_IMAGE,
                MODULE_LOCK_SPAWN,
            ),
            SHUTDOWN_TEST => copied_test_spawn(
                &tokens,
                index,
                SHUTDOWN_FIXTURE,
                SHUTDOWN_IMAGE,
                SHUTDOWN_SPAWN,
            ),
            _ => false,
        };
        let bridge_fixture =
            path == BRIDGE_PROCESS_TEST && linux_bridge_fixture_spawn(&tokens, index);
        let windows_fixture = path == WINDOWS_LAUNCH_TEST
            && argument
                .is_some_and(|arg| arg.kind == TokenKind::Identifier && arg.text == "executable")
            && at(5) == Some(")")
            && windows_unrelated_fixture_binding(&tokens[..index]);
        let windows_first_start =
            path == WINDOWS_INSTALL_GUARD_TEST && windows_copied_chrome_first_start(&tokens, index);
        // The hosted test compiles one fixture executable, checksums its package
        // records, and mounts/unmounts its private package database.
        let desktop_fixture = path == LINUX_DESKTOP_LAUNCH_TEST
            && at(5) == Some(")")
            && argument.is_some_and(|arg| {
                arg.kind == TokenKind::Literal
                    && matches!(
                        arg.text.as_str(),
                        "/usr/bin/cc" | "/usr/bin/md5sum" | "/usr/bin/mount" | "/usr/bin/umount"
                    )
            });
        // The private picture runner compiles decode-picture.c and supplies its
        // path. Approve only that bounded stdin-to-stdout decoder invocation,
        // not timeout itself or any other command it could wrap.
        let x11_decoder = path == LINUX_X11_PICTURE_TEST
            && token_positions(&tokens, X11_DECODER_SPAWN).eq([index]);
        let macos_peer_fixture =
            path == MACOS_PEER_TEST && macos_peer_fixture_spawn(&tokens, index);
        let macos_barred_stand_in =
            path == MACOS_BARRED_STAND_IN_TEST && macos_barred_stand_in_spawn(&tokens, index);
        // The inventory reads Cargo's resolved graph. Allow metadata only,
        // not Cargo commands that could build or start a browser fixture.
        let reader_metadata = path == READERS_INVENTORY_TEST
            && token_positions(&tokens, READERS_METADATA_QUERY).eq([index]);
        // It also asks Cargo for the features of each build, which runs nothing.
        let reader_features = path == READERS_INVENTORY_TEST
            && token_positions(&tokens, READERS_FEATURES_QUERY).eq([index]);
        // The macOS inventory type-checks the release packages to read rustc's
        // dependency files. That runs their build scripts, never a browser.
        let reader_dep_info = path == READERS_INVENTORY_TEST
            && token_positions(&tokens, READERS_DEP_INFO_CHECK).eq([index]);
        if !fixed_cli
            && !self_reexec
            && !relocated_fixture
            && !copied_test
            && !bridge_fixture
            && !windows_fixture
            && !windows_first_start
            && !desktop_fixture
            && !x11_decoder
            && !macos_peer_fixture
            && !macos_barred_stand_in
            && !reader_metadata
            && !reader_features
            && !reader_dep_info
        {
            found.push(format!(
                "{}: Command executable must use a reviewed fixture or test_browser",
                token.line
            ));
        }
    }
    found
}

#[test]
fn module_lock_holder_approval_requires_the_private_copy_and_exact_selector() {
    let source = format!("{MODULE_LOCK_FIXTURE}\n{MODULE_LOCK_IMAGE} {MODULE_LOCK_SPAWN}");
    assert!(violations(MODULE_LOCK_TEST, &source).is_empty());
    assert_eq!(violations("other.rs", &source).len(), 1);
    for (from, to) in [
        ("std::env::current_exe().unwrap()", "caller_path"),
        ("fixture.0.join(HOLDER_EXE)", "caller_path"),
        (
            "cerebellum_core::private_fs::create_dir(&path)",
            "fs::create_dir(&path)",
        ),
        (
            "let mut command =",
            "let image = caller_path; let mut command =",
        ),
        ("--ignored", "--include-ignored"),
        (".env(\"RUST_TEST_THREADS\", \"1\")", ""),
        (
            "module_liveness::tests::module_startup_lock_holder",
            "caller_test",
        ),
    ] {
        assert!(source.contains(from), "missing test input: {from}");
        assert_eq!(
            violations(MODULE_LOCK_TEST, &source.replace(from, to)).len(),
            1,
            "replacement: {from} -> {to}"
        );
    }
}

#[test]
fn shutdown_approval_requires_the_private_copy_and_exact_selector() {
    let source = include_str!("../../src/main/shutdown_tests.rs");
    assert!(violations(SHUTDOWN_TEST, source).is_empty());
    assert_eq!(violations("other.rs", source).len(), 1);
    for (from, to) in [
        ("std::env::current_exe().unwrap()", "caller_path"),
        ("fixture.0.join(CHILD_EXE)", "caller_path"),
        ("--ignored", "--include-ignored"),
        ("shutdown_tests::shutdown_child", "caller_test"),
    ] {
        assert!(source.contains(from), "missing test input: {from}");
        assert_eq!(
            violations(SHUTDOWN_TEST, &source.replace(from, to)).len(),
            1,
            "replacement: {from} -> {to}"
        );
    }
}

#[test]
fn macos_barred_stand_in_approval_is_tied_to_its_own_compiled_fixture() {
    let source = include_str!(
        "../../../cerebellum-browser/src/browser_launch_service/automatic/fixtures/boundaries.rs"
    );
    assert!(violations(MACOS_BARRED_STAND_IN_TEST, source).is_empty());
    for (own, other) in [
        (".arg(fixture)", ".arg(\"/Applications/Google Chrome.app\")"),
        (
            "prepare_macos_install(&path)",
            "prepare_macos_install(configured_executable())",
        ),
        ("(1, &selected)", "(1, &configured_executable())"),
        ("/usr/bin/cc", "/usr/bin/open"),
        (
            "    close(ran);",
            "    execv(\"/usr/bin/open\", arguments);",
        ),
    ] {
        assert!(source.contains(own), "fixture changed: {own}");
        assert!(
            !violations(MACOS_BARRED_STAND_IN_TEST, &source.replace(own, other)).is_empty(),
            "unexpected operand was allowed: {other}"
        );
    }
    assert!(!violations(MACOS_PEER_TEST, source).is_empty());
}

#[test]
fn windows_install_guard_first_start_is_headless_and_uses_its_own_copy() {
    let source = include_str!("../browsers/own/windows_launch/real_browser_tests/guard_tests.rs");
    assert!(violations(WINDOWS_INSTALL_GUARD_TEST, source).is_empty());
    for (own, other) in [
        ("--headless=new", "--disable-gpu"),
        (
            "&image, &images.0.join",
            "&installed_chrome(), &images.0.join",
        ),
        ("profile.display()", "unreviewed_profile.display()"),
    ] {
        assert!(source.contains(own), "fixture changed: {own}");
        assert_eq!(
            violations(WINDOWS_INSTALL_GUARD_TEST, &source.replace(own, other)).len(),
            1
        );
    }
    assert_eq!(violations(WINDOWS_PROCESS_SECURITY_TEST, source).len(), 1);
}

#[test]
fn macos_peer_fixture_approval_is_tied_to_its_own_copied_image() {
    let source = r#"
        std::fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
        let mut executable = std::env::current_exe().unwrap();
        if hardened {
            let signed = directory.join("hardened-peer");
            std::fs::copy(&executable, &signed).unwrap();
            let plist = directory.join("entitlements.plist");
            std::fs::write(&plist, entitlements).unwrap();
            let output = Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-", "--options", "runtime", "--entitlements",])
                .arg(&plist).arg(&signed).output().unwrap();
            executable = signed;
        }
        Command::new(executable).args([
            "--exact", "peer_attestation::tests::socket_client_fixture", "--ignored",
        ]).spawn().unwrap();
    "#;
    assert!(violations(MACOS_PEER_TEST, source).is_empty());
    assert_eq!(violations("cerebellum/tests/other.rs", source).len(), 2);
    let other_image = source.replace("std::env::current_exe().unwrap()", "browser_path()");
    assert_eq!(violations(MACOS_PEER_TEST, &other_image).len(), 2);
}

#[test]
fn ability_launcher_approval_is_tied_to_its_one_spawn_and_the_signing_binary() {
    let launcher = include_str!("../../../cerebellum-ability-service/src/ability_helper/macos.rs");
    assert!(violations(ABILITY_LAUNCHER, launcher).is_empty());
    assert_eq!(
        violations(
            "cerebellum-ability-service/src/ability_helper/other.rs",
            launcher
        )
        .len(),
        1
    );
    for (from, to) in [
        (
            ABILITY_LAUNCHER_SPAWN,
            "spawn_barred_socket(browser, arguments)",
        ),
        (
            ABILITY_LAUNCHER_SPAWN,
            "spawn_barred_socket(path, browser_arguments)",
        ),
        ("self.fixture.arguments.as_slice()", "browser_arguments()"),
        ("let arguments = &[];", "let arguments = &[\"--headed\"];"),
        ("if !path.is_absolute()", "if path.as_os_str().is_empty()"),
    ] {
        let changed = launcher.replacen(from, to, 1);
        assert_ne!(changed, launcher, "{from} is not in the launcher");
        assert_eq!(violations(ABILITY_LAUNCHER, &changed).len(), 1, "{to}");
    }
    let another = format!("{launcher}\nfn again() {{ let _ = {ABILITY_LAUNCHER_SPAWN}; }}");
    assert_eq!(violations(ABILITY_LAUNCHER, &another).len(), 2);

    let signing = include_str!("../ability_helper_signing.rs");
    assert!(ability_signing_provenance(signing));
    for (from, to) in [
        (
            "let original = std::env::current_exe().unwrap();",
            "let original = browser_path();",
        ),
        (
            "own_image(&std::env::current_exe().unwrap(), path)",
            "own_image(&browser_path(), path)",
        ),
        (
            "own_image(&std::env::current_exe().unwrap(), path)",
            "Ok::<(), String>(())",
        ),
        (
            "launcher.start(UnitKind::Fda, path)",
            "launcher.start(UnitKind::Fda, &browser)",
        ),
    ] {
        let changed = signing.replacen(from, to, 1);
        assert_ne!(changed, signing, "{from} is not in the signing test");
        assert!(!ability_signing_provenance(&changed), "{to}");
    }
    for another_start in [
        "launcher.start(UnitKind::Fda, &path).await;",
        "Launcher::start(&launcher, UnitKind::Fda, &path).await;",
    ] {
        let planted = format!("{signing}\nasync fn again() {{ {another_start} }}");
        assert!(!ability_signing_provenance(&planted), "{another_start}");
    }
}

#[test]
fn only_the_signing_binary_compiles_the_ability_launcher_into_a_test() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let launcher = crates.join(ABILITY_LAUNCHER).canonicalize().unwrap();
    let mut files = Vec::new();
    for package in ["cerebellum", "cerebellum-macos"] {
        for directory in ["tests", "examples"] {
            rust_files(&crates.join(package).join(directory), &mut files);
        }
    }
    let includers: Vec<String> = files
        .iter()
        .filter(|file| test_module_files(&[(*file).clone(), launcher.clone()]).contains(&launcher))
        .map(|file| {
            file.strip_prefix(crates)
                .unwrap()
                .to_str()
                .unwrap()
                .replace(std::path::MAIN_SEPARATOR, "/")
        })
        .collect();
    assert_eq!(includers, [ABILITY_SIGNING_TEST]);
    let signing = std::fs::read_to_string(crates.join(ABILITY_SIGNING_TEST)).unwrap();
    assert!(ability_signing_provenance(&signing));
}

#[test]
fn readers_inventory_approval_is_tied_to_cargo_metadata() {
    assert!(violations(READERS_INVENTORY_TEST, READERS_METADATA_QUERY).is_empty());
    assert_eq!(
        violations("cerebellum/tests/other.rs", READERS_METADATA_QUERY).len(),
        1
    );
    let runs_code = READERS_METADATA_QUERY.replace("\"metadata\"", "\"run\"");
    assert_eq!(violations(READERS_INVENTORY_TEST, &runs_code).len(), 1);
}

#[test]
fn readers_features_approval_is_tied_to_cargo_tree() {
    assert!(violations(READERS_INVENTORY_TEST, READERS_FEATURES_QUERY).is_empty());
    assert_eq!(
        violations("cerebellum/tests/other.rs", READERS_FEATURES_QUERY).len(),
        1
    );
    let runs_code = READERS_FEATURES_QUERY.replace("\"tree\"", "\"run\"");
    assert_eq!(violations(READERS_INVENTORY_TEST, &runs_code).len(), 1);
}

#[test]
fn readers_dep_info_approval_is_tied_to_a_release_check() {
    assert!(violations(READERS_INVENTORY_TEST, READERS_DEP_INFO_CHECK).is_empty());
    assert_eq!(
        violations("cerebellum/tests/other.rs", READERS_DEP_INFO_CHECK).len(),
        1
    );
    for (from, to) in [("\"check\"", "\"run\""), ("\"--bin\"", "\"--example\"")] {
        let changed = READERS_DEP_INFO_CHECK.replace(from, to);
        assert_eq!(
            violations(READERS_INVENTORY_TEST, &changed).len(),
            1,
            "{to}"
        );
    }
}

#[test]
fn x11_decoder_fixture_approval_covers_only_the_bounded_decoder() {
    assert!(violations(LINUX_X11_PICTURE_TEST, X11_DECODER_SPAWN).is_empty());
    assert_eq!(
        violations("cerebellum/tests/other.rs", X11_DECODER_SPAWN).len(),
        1
    );
    let browser = X11_DECODER_SPAWN.replace(
        r#"&std::env::var("CK_X11_DECODE_PICTURE").unwrap()"#,
        r#""chromium""#,
    );
    assert_eq!(violations(LINUX_X11_PICTURE_TEST, &browser).len(), 1);
    let appended_argument = X11_DECODER_SPAWN.replace(".spawn()", r#".arg("--headless").spawn()"#);
    assert_eq!(
        violations(LINUX_X11_PICTURE_TEST, &appended_argument).len(),
        1
    );
}

#[test]
fn desktop_launch_fixture_approval_covers_only_its_fixed_build_and_mount_commands() {
    for cli in [
        "/usr/bin/cc",
        "/usr/bin/md5sum",
        "/usr/bin/mount",
        "/usr/bin/umount",
    ] {
        let source = format!("Command::new({cli:?});");
        assert!(violations(LINUX_DESKTOP_LAUNCH_TEST, &source).is_empty());
        assert_eq!(violations("cerebellum/tests/other.rs", &source).len(), 1);
    }
    for source in [
        "Command::new(\"/usr/bin/chromium\");",
        "Command::new(\"mount\");",
        "Command::new(executable);",
        "Command::new(\"/usr/bin/cc\".replace(\"cc\", \"chromium\"));",
    ] {
        assert_eq!(violations(LINUX_DESKTOP_LAUNCH_TEST, source).len(), 1);
    }
}

#[test]
fn manifest_cli_fixture_is_narrowly_recognized() {
    let module = r#"let binary = support::daemon_binary("ckdev-cerebellum-manifest", fixture); Command::new(&binary);"#;
    let browser =
        r#"let binary = support::daemon_binary("chromium", fixture); Command::new(&binary);"#;
    assert!(violations("cerebellum/tests/manifest_flag.rs", module).is_empty());
    assert_eq!(
        violations("cerebellum/tests/manifest_flag.rs", browser).len(),
        1
    );
    assert_eq!(violations("cerebellum/tests/other.rs", module).len(), 1);
}

#[test]
fn nonce_launcher_accepts_only_the_program_its_test_names() {
    let own = r#"let program = std::env::var_os("NONCE_LAUNCH_PROGRAM").expect("x"); std::process::Command::new(program);"#;
    let other = r#"let program = std::env::var_os("CHROME").expect("x"); std::process::Command::new(program);"#;
    let path = "cerebellum/tests/support/nonce_launcher.rs";
    assert!(violations(path, own).is_empty());
    assert_eq!(violations(path, other).len(), 1);
    assert_eq!(violations("cerebellum/tests/other.rs", own).len(), 1);
    assert!(violations(path, include_str!("../support/nonce_launcher.rs")).is_empty());
}

#[test]
fn operator_script_reexec_accepts_only_a_copy_of_its_own_test_executable() {
    let own = r#"let binary = cortexkit_test_support::ckdev_binary(std::env::current_exe().unwrap()); Command::new(&binary);"#;
    let other =
        r#"let binary = cortexkit_test_support::ckdev_binary(browser); Command::new(&binary);"#;
    let path = "cerebellum/src/desktop_tests/operator_confirm_tests.rs";
    assert!(violations(path, own).is_empty());
    assert_eq!(violations(path, other).len(), 1);
    assert_eq!(violations("cerebellum/tests/other.rs", own).len(), 1);
}

#[test]
fn pinned_cursor_reexec_accepts_only_its_own_copied_test_binary() {
    let path = "cerebellum-macos/src/pinned_executable.rs";
    let source = include_str!("../../../cerebellum-macos/src/pinned_executable.rs");
    assert!(violations(path, source).is_empty());
    for (own, other) in [
        (
            "fs::copy(std::env::current_exe().unwrap(), &module)",
            "fs::copy(browser, &module)",
        ),
        (
            "let fixture = Fixture::new();",
            "let fixture = Fixture::from(browser);",
        ),
        ("let pin = fixture.pin();", "let pin = browser.pin();"),
        ("pin.path_for(&fixture.module)", "pin.path_for(&browser)"),
    ] {
        assert!(source.contains(own), "fixture changed: {own}");
        assert_eq!(violations(path, &source.replace(own, other)).len(), 1);
    }
    assert_eq!(violations("cerebellum/tests/other.rs", source).len(), 1);
}

/// The crates that start browsers, and the one whose tests are those of the
/// permission rules.
const LAUNCH_SCAN_CRATES: [&str; 6] = [
    "cerebellum",
    "cerebellum-ability-service",
    "cerebellum-browser",
    "cerebellum-chrome",
    "cerebellum-macos",
    "cerebellum-permissions",
];

/// The launches in test code that bypass the headless helper, and how many files
/// the scan read of each crate.
fn test_launch_bypasses(crates: &Path) -> (Vec<String>, [usize; LAUNCH_SCAN_CRATES.len()]) {
    let mut files = Vec::new();
    let mut scanned = [0; LAUNCH_SCAN_CRATES.len()];
    for (package, scanned) in LAUNCH_SCAN_CRATES.iter().zip(&mut scanned) {
        let before = files.len();
        for name in ["src", "tests", "examples"] {
            let directory = crates.join(package).join(name);
            // Chrome and the ability service have unit tests under src.
            let optional = name == "examples"
                || (matches!(*package, "cerebellum-ability-service" | "cerebellum-chrome")
                    && name == "tests");
            if directory.is_dir() || !optional {
                rust_files(&directory, &mut files);
            }
        }
        *scanned = files.len() - before;
    }
    let test_modules = test_module_files(&files);
    let mut failures = Vec::new();
    for file in files {
        // The allowlist uses repository-relative paths with `/` on every host.
        let relative = file
            .strip_prefix(crates)
            .unwrap()
            .to_str()
            .unwrap()
            .replace(std::path::MAIN_SEPARATOR, "/");
        if matches!(
            relative.as_str(),
            "cerebellum-browser/src/test_browser.rs" | "cerebellum/tests/it/tests_never_headed.rs"
        ) {
            continue;
        }
        let source = std::fs::read_to_string(&file).expect("read test source");
        let source = if relative.contains("/tests/") || test_modules.contains(&file) {
            source
        } else {
            // Cargo runs example test functions, not their manually invoked main functions.
            source_scan::test_source(&source)
        };
        failures.extend(
            violations(&relative, &source)
                .into_iter()
                .map(|failure| format!("{relative}:{failure}")),
        );
    }
    (failures, scanned)
}

#[test]
fn test_browser_spawns_cannot_bypass_the_headless_helper() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (failures, scanned) = test_launch_bypasses(crates);
    assert!(
        scanned.iter().all(|files| *files > 20),
        "the scan must visit the real source tree of each of {LAUNCH_SCAN_CRATES:?}: {scanned:?}"
    );
    assert!(
        failures.is_empty(),
        "test browser launch bypasses:\n{}",
        failures.join("\n")
    );
}

#[test]
fn permission_request_has_only_the_management_launch_and_the_copy_prompt() {
    use std::collections::BTreeMap;

    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    rust_files(crates, &mut files);
    assert!(files.len() > 100, "scan must visit the crate sources");
    let sources: Vec<_> = files
        .iter()
        .map(|file| {
            let relative = file
                .strip_prefix(crates)
                .unwrap()
                .to_str()
                .unwrap()
                .replace(std::path::MAIN_SEPARATOR, "/");
            (relative, std::fs::read_to_string(file).unwrap())
        })
        .collect();
    let module = "cerebellum/src/permission_setup/restart.rs";
    let macos = "cerebellum-macos/src/macos.rs";
    let macos_lib = "cerebellum-macos/src/lib.rs";
    let request = "cerebellum/src/management_dispatch/permission_request/macos.rs";
    let arg = concat!("--permission-request-", "screen-copy");

    // Include definitions and reexports so an alias or a second call cannot
    // become another route to a native question.
    for (marker, allowed) in [
        (
            concat!("CGRequest", "ScreenCaptureAccess"),
            vec![(macos, 1)],
        ),
        (
            concat!("request_screen_", "capture_access"),
            vec![(macos, 1), (macos_lib, 1), (module, 1)],
        ),
        (arg, vec![(module, 1)]),
        (
            concat!("SCREEN_", "REQUEST_ARG"),
            vec![
                (module, 3),
                ("cerebellum/src/permission_setup/restart/tests.rs", 4),
            ],
        ),
        (
            concat!("request_screen_", "copy"),
            vec![(module, 1), (request, 2)],
        ),
        (concat!("permission_prompt", "::ask"), vec![(request, 1)]),
    ] {
        let observed: BTreeMap<_, _> = sources
            .iter()
            .filter_map(|(path, source)| {
                let count = source.matches(marker).count();
                (count != 0).then_some((path.as_str(), count))
            })
            .collect();
        assert_eq!(
            observed,
            allowed.into_iter().collect::<BTreeMap<_, _>>(),
            "{marker}"
        );
    }

    // Code can also invoke the binary without going through a Rust launcher.
    fn scan_scripts(directory: &Path, arg: &str) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                scan_scripts(&path, arg);
            } else if kind.is_file() {
                let source = std::fs::read(&path).unwrap();
                assert!(
                    !source
                        .windows(arg.len())
                        .any(|bytes| bytes == arg.as_bytes()),
                    "{} runs the screen permission copy outside management",
                    path.display()
                );
            }
        }
    }
    let repo = crates.parent().unwrap();
    for path in ["scripts", ".github"] {
        scan_scripts(&repo.join(path), arg);
    }
}

#[test]
fn the_launch_scan_reads_the_test_code_of_the_permission_rules() {
    let scratch = source_scan::scratch_directory("launch-scan");
    for package in LAUNCH_SCAN_CRATES {
        for directory in ["src", "tests"] {
            std::fs::create_dir_all(scratch.join(package).join(directory)).unwrap();
        }
    }
    let launch = "fn start(browser: &str) { std::process::Command::new(browser).spawn(); }\n";
    let rules = scratch.join("cerebellum-permissions/src");
    std::fs::write(
        rules.join("lib.rs"),
        format!("#[cfg(any(test, permission_fixtures))]\nmod planted;\n{launch}"),
    )
    .unwrap();
    std::fs::write(rules.join("planted.rs"), launch).unwrap();
    let (failures, scanned) = test_launch_bypasses(&scratch);
    std::fs::remove_dir_all(&rules).unwrap();
    let gone = std::panic::catch_unwind(|| test_launch_bypasses(&scratch));
    std::fs::remove_dir_all(&scratch).unwrap();

    assert_eq!(scanned, [0, 0, 0, 0, 0, 2]);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(
        failures[0].starts_with("cerebellum-permissions/src/planted.rs:1:"),
        "{failures:?}"
    );
    assert!(
        gone.is_err(),
        "the scan passed without the permission rules"
    );
}

#[test]
fn detects_literal_dynamic_and_barrier_browser_launches() {
    for source in [
        r#"Command::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome").spawn();"#,
        "std::process::Command :: new (&configured_executable).spawn();",
        "cerebellum_macos::spawn_barred(&chrome, &args, &[], 3, 4);",
        "cerebellum_linux::spawn_barred(&browser, &args);",
        "spawn_barred(&chrome, &args, &[], 3, 4);",
        "MacOsProcessLauncher::new(3, 4);",
        "use std::process::Command as Browser; Browser::new(&chrome).spawn();",
    ] {
        assert!(
            !violations("cerebellum/tests/planted.rs", source).is_empty(),
            "missed {source}"
        );
    }
}

#[test]
fn only_the_system_access_list_tool_is_allowed_in_the_conformance_tests() {
    let path = "cerebellum/tests/conformance.rs";
    let source = r#"
        let icacls = cerebellum_windows::windows_system_directory().unwrap().join("icacls.exe");
        Command::new(icacls);
    "#;
    assert!(violations(path, source).is_empty());
    for (path, source) in [
        ("cerebellum/tests/other.rs", source.to_owned()),
        (path, source.replace("icacls.exe", "chrome.exe")),
        (path, source.replace("icacls", "program")),
        (
            path,
            source.replace("windows_system_directory", "installed_directory"),
        ),
    ] {
        assert!(
            !violations(path, &source).is_empty(),
            "missed {path}: {source}"
        );
    }
}

#[test]
fn only_the_reviewed_preview_skip_self_binary_relocation_is_allowed() {
    let path = "cerebellum-macos/tests/preview_hide.rs";
    let source = r#"
        let executable = std::env::current_exe().unwrap();
        let directory = std::path::PathBuf::from(format!(
            "/tmp/cerebellum-preview-skip-{}-{nonce}", std::process::id()
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
        let child = directory.join("preview-hide");
        std::fs::copy(executable, &child).unwrap();
        Command::new(&child).output();
    "#;
    assert!(violations(path, source).is_empty());
    assert_eq!(
        violations("cerebellum-macos/tests/unreviewed.rs", source).len(),
        1
    );
    for (old, new) in [
        ("std::env::current_exe()", "configured_executable()"),
        ("copy(executable, &child)", "copy(browser, &child)"),
        ("copy(executable, &child)", "metadata(&child)"),
        (
            "directory.join(\"preview-hide\")",
            "directory.join(\"browser\")",
        ),
        (
            "/tmp/cerebellum-preview-skip-{}-{nonce}",
            "/tmp/shared-{}-{nonce}",
        ),
        (".mode(0o700)", ".mode(0o777)"),
        (
            "Command::new",
            "let child = configured_executable(); Command::new",
        ),
    ] {
        let planted = source.replace(old, new);
        assert_ne!(source, planted, "control did not mutate {old}");
        assert_eq!(
            violations(path, &planted).len(),
            1,
            "unreviewed binding escaped: {new}"
        );
    }
}

#[test]
fn only_the_reviewed_windows_unrelated_fixture_spawn_is_allowed() {
    let path = WINDOWS_LAUNCH_TEST;
    let source = r#"
        let executable = required("CK_WINDOWS_LAUNCH_UNRELATED_EXE");
        std::process::Command::new(executable).spawn();
    "#;
    let failures = violations(path, source);
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(violations("cerebellum/tests/launch.rs", source).len(), 1);

    for (old, new) in [
        ("CK_WINDOWS_LAUNCH_UNRELATED_EXE", "BROWSER"),
        ("executable", "different_executable"),
        (
            "\"CK_WINDOWS_LAUNCH_UNRELATED_EXE\"",
            "CK_WINDOWS_LAUNCH_UNRELATED_EXE",
        ),
        (
            "required(\"CK_WINDOWS_LAUNCH_UNRELATED_EXE\");",
            "required(\"CK_WINDOWS_LAUNCH_UNRELATED_EXE\").replace(\"fixture\", \"browser\");",
        ),
        (
            "Command::new(executable)",
            "Command::new(executable.replace(\"fixture\", \"browser\"))",
        ),
    ] {
        let planted = source.replace(old, new);
        assert_ne!(source, planted, "control did not mutate {old}");
        assert_eq!(violations(path, &planted).len(), 1, "missed {new}");
    }
}

#[test]
fn only_the_staged_windows_module_is_allowed_for_the_process_security_proof() {
    let source = r#"
        let binary = stage_production_binary(exe)?;
        let command = Command::new(&binary);
    "#;
    assert!(violations(WINDOWS_PROCESS_SECURITY_TEST, source).is_empty());
    assert_eq!(violations("cerebellum/tests/other.rs", source).len(), 1);
    let unrelated = source.replace("stage_production_binary(exe)?", "chrome");
    assert_eq!(
        violations(WINDOWS_PROCESS_SECURITY_TEST, &unrelated).len(),
        1
    );
}

#[test]
fn only_the_reviewed_linux_bridge_fixture_spawns_are_allowed() {
    let source =
        include_str!("../../../cerebellum-chrome/src/user_browser_bridge/linux/tests/process.rs");
    assert_eq!(
        violations(BRIDGE_PROCESS_TEST, source),
        Vec::<String>::new()
    );
    assert_eq!(
        violations("cerebellum/tests/unreviewed.rs", source).len(),
        1
    );

    for (old, new) in [
        ("fs::copy(std::env::current_exe()", "fs::copy(browser_exe()"),
        (
            "copy_and_sign(&unsigned, \"test-parent\"",
            "copy_and_sign(&browser, \"test-parent\"",
        ),
        ("fixture_command(&self.parent)", "fixture_command(&browser)"),
        (
            "fixture.connect(&fixture.host, false)",
            "fixture.connect(&browser, false)",
        ),
        (
            ".env(\"CK_FIXTURE_CLIENT\", image)",
            ".env(\"CK_FIXTURE_CLIENT\", browser)",
        ),
        (
            "copy_into(&fixture.host, \"elsewhere\")",
            "copy_into(&browser, \"elsewhere\")",
        ),
        (
            "fs::copy(unsigned, &destination)",
            "fs::copy(browser, &destination)",
        ),
    ] {
        let planted = source.replace(old, new);
        assert_ne!(source, planted, "control did not mutate {old}");
        assert!(
            !violations(BRIDGE_PROCESS_TEST, &planted).is_empty(),
            "unreviewed launch escaped: {new}"
        );
    }
}

#[test]
fn test_selection_includes_cfg_test_and_leaves_manual_probes_alone() {
    let source = r#"
        fn main() { Command::new(&chrome).spawn(); }
        #[cfg(all(test, target_os = "macos"))]
        mod tests { fn browser() { Command::new(&chrome).spawn(); } }
    "#;
    let tests = source_scan::test_source(source);
    assert_eq!(violations("cerebellum/examples/probe.rs", &tests).len(), 1);
    assert!(violations(
        "cerebellum/tests/planted.rs",
        "test_browser::spawn_barred(&chrome, &args, &[], 3, 4);"
    )
    .is_empty());
    assert!(violations(
        "cerebellum/tests/planted.rs",
        r#"// Command::new(&chrome)
        const NOTE: &str = "cerebellum_macos::spawn_barred(&chrome)";"#
    )
    .is_empty());
}

#[test]
fn follows_explicitly_named_test_helpers() {
    let tree = source_scan::scratch_directory("headless-source-scan");
    let root = tree.join("lib.rs");
    let helper = tree.join("fixture_shared.rs");
    std::fs::write(
        &root,
        "#[cfg(test)] #[path = \"fixture_shared.rs\"] mod tests;",
    )
    .unwrap();
    std::fs::write(
        &helper,
        "fn launch() { Command::new(&configured).spawn(); }",
    )
    .unwrap();
    let modules = test_module_files(&[root, helper.clone()]);
    assert!(modules.contains(&helper));
    assert_eq!(
        violations(
            "cerebellum/src/fixture_shared.rs",
            &std::fs::read_to_string(helper).unwrap()
        )
        .len(),
        1
    );
    std::fs::remove_dir_all(tree).unwrap();
}
