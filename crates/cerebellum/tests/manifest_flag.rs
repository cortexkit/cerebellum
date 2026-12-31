use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::Value;

#[allow(dead_code)]
mod support;

struct TestHome(std::path::PathBuf);

impl TestHome {
    fn new() -> Self {
        // Tests run in parallel threads of one process, and the clock can return
        // the same reading to two of them, so a counter keeps each home distinct.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "cerebellum-manifest-home-{}-{unique}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn binary() -> &'static Path {
    static BINARY: OnceLock<std::path::PathBuf> = OnceLock::new();
    BINARY.get_or_init(|| {
        let binary = cortexkit_test_support::ckdev_binary(env!("CARGO_BIN_EXE_ck-cerebellum"));
        let binary = support::daemon_binary("ckdev-cerebellum-manifest", binary);
        // Pay macOS's first-execution signature scan before measuring CLI latency.
        #[allow(
            clippy::disallowed_methods,
            reason = "this CLI probe only launches daemon children; it cannot launch a browser in-process"
        )]
        let output = Command::new(&binary).arg("--version").output().unwrap();
        assert!(output.status.success());
        binary
    })
}

fn inspect(home: &Path) -> Value {
    let stdout = printed("--manifest", home);
    serde_json::from_slice(&stdout).expect("stdout is one JSON manifest, without logs")
}

/// What the program prints for one flag, without a daemon and with nothing in its homes.
fn printed(flag: &str, home: &Path) -> Vec<u8> {
    #[allow(
        clippy::disallowed_methods,
        reason = "this CLI probe only launches daemon children; it cannot launch a browser in-process"
    )]
    let mut child = Command::new(binary())
        .arg(flag)
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_RUNTIME_DIR", home.join("runtime"))
        // If the inspection path reads the launch nonce, its source appears in provenance.
        .env(
            subc_os::LAUNCH_NONCE_ENV,
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the program");
    let mut stdout = child.stdout.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let mut stderr = child.stderr.take().unwrap();
    let err = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > Duration::from_secs(3) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("{flag} exceeded three seconds without a daemon");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = out.join().unwrap();
    let stderr = err.join().unwrap();
    assert!(status.success(), "{flag} failed: {stderr:?}");
    assert!(stderr.is_empty(), "{flag} wrote stderr: {stderr:?}");
    stdout
}

#[test]
fn manifest_flag_is_isolated_and_reports_build_provenance() {
    let home = TestHome::new();
    let manifest = inspect(home.path());
    let provenance = &manifest["provenance"];
    if let Some(sha) = provenance["build_git_sha"].as_str() {
        assert_eq!(sha.len(), 40);
        assert!(sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert!(provenance.get("build_git_sha_absence_reason").is_none());
    } else {
        assert!(provenance["build_git_sha_absence_reason"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));
    }
    assert!(provenance.get("launch_nonce_source").is_none());
    assert!(manifest["computer_plane_release"].is_object());
    assert_eq!(
        std::fs::read_dir(home.path()).unwrap().count(),
        0,
        "inspection created home/store directories"
    );
}

/// A release publishes the file, so it has to be what the program says about itself.
#[test]
fn causes_flag_prints_the_published_list_and_reads_no_settings() {
    let home = TestHome::new();
    let config_dir = home.path().join("config/cortexkit");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("cerebellum.jsonc"), "{ invalid").unwrap();
    let list = String::from_utf8(printed("--causes", home.path())).unwrap();
    // The published list gets Notes' word together with its other texts.
    if !cfg!(notes_reviewed) {
        assert_eq!(
            list,
            include_str!("../../../docs/module/causes-cerebellum.json")
        );
    }
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(&config_dir).unwrap().count(), 1);
}

#[test]
fn printed_build_provenance_matches_hello() {
    let home = TestHome::new();
    let printed = inspect(home.path());
    let hello = cerebellum::manifest::build("cerebellum");
    let mut provenance = serde_json::to_value(hello.provenance).unwrap();
    // Launch delivery is runtime-only; inspection deliberately never reads the nonce.
    provenance
        .as_object_mut()
        .unwrap()
        .remove("launch_nonce_source");
    assert_eq!(printed["provenance"], provenance);
}

#[test]
fn invalid_configuration_does_not_change_the_manifest_or_write_files() {
    let home = TestHome::new();
    let expected = inspect(home.path());
    let config_dir = home.path().join("config/cortexkit");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config = config_dir.join("cerebellum.jsonc");
    let invalid = "{ invalid configuration";
    std::fs::write(&config, invalid).unwrap();
    assert_eq!(inspect(home.path()), expected);
    assert_eq!(std::fs::read_to_string(&config).unwrap(), invalid);
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(&config_dir).unwrap().count(), 1);
}

#[test]
fn browser_advertisement_depends_on_the_build_not_configuration() {
    let home = TestHome::new();
    let without_file = inspect(home.path());
    let config_dir = home.path().join("config/cortexkit");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config = config_dir.join("cerebellum.jsonc");
    let text = r#"{"browser":{"launch_handshake_deadline_ms":10000,"termination_grace_period_ms":5000,"browser_idle_timeout_ms":60000,"browser_exit_observation_deadline_ms":5000,"navigation_settle_deadline_ms":30000}}"#;
    std::fs::write(&config, text).unwrap();
    let manifest = inspect(home.path());
    assert_eq!(manifest, without_file);
    assert_eq!(
        manifest["provides"]
            .as_array()
            .unwrap()
            .iter()
            .any(|provider| {
                provider["tools"].as_array().is_some_and(|tools| {
                    tools.iter().any(|tool| {
                        tool["name"]
                            .as_str()
                            .is_some_and(|name| name.starts_with("browser"))
                    })
                })
            }),
        cfg!(any(
            target_os = "macos",
            target_os = "linux",
            all(windows, windows_agent_browser_reviewed),
        )),
        "browser advertisement follows the build's enabled browser support"
    );
    assert!(manifest.get("browser_surface_refused").is_none());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(&config_dir).unwrap().count(), 1);
}

fn help_output(flag: &str) -> std::process::Output {
    #[allow(
        clippy::disallowed_methods,
        reason = "this CLI probe only launches daemon children; it cannot launch a browser in-process"
    )]
    let output = Command::new(binary()).arg(flag).output().unwrap();
    assert!(output.status.success(), "{flag} failed: {output:?}");
    assert!(output.stderr.is_empty(), "{flag} wrote stderr: {output:?}");
    output
}

#[test]
fn help_prints_usage_without_a_daemon_or_homes() {
    // Bare `--help` carries no `--subc` file; it must answer before startup
    // instead of falling through to the missing-connection error.
    let stdout = String::from_utf8(help_output("--help").stdout).unwrap();
    for expected in [
        "--subc <connection-file>",
        "--version",
        "--manifest",
        "--causes",
        "--help, -h",
        "The CortexKit daemon starts it",
    ] {
        assert!(
            stdout.contains(expected),
            "--help hid {expected}: {stdout:?}"
        );
    }
}

#[test]
fn short_help_flag_matches_long_help() {
    let long = help_output("--help").stdout;
    let short = help_output("-h").stdout;
    assert_eq!(short, long, "-h printed different usage than --help");
}

// Close the reader before the program starts. Even a one-line answer must
// encounter the write error; a reader like `head` could exit too late.
fn closed_reader() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    writer.into()
}

#[allow(
    clippy::disallowed_methods,
    reason = "these flags exit before the daemon or a browser can start"
)]
fn run_with_streams(args: &[&str], stdout: Stdio, stderr: Stdio) -> std::process::Output {
    Command::new(binary())
        .args(args)
        .stdout(stdout)
        .stderr(stderr)
        .output()
        .unwrap()
}

#[test]
fn closed_reader_does_not_change_the_status_of_help_or_version() {
    for args in [
        &["--help"][..],
        &["-h"],
        &["--version"],
        #[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
        &["doctor", "--help"],
    ] {
        let open = run_with_streams(args, Stdio::piped(), Stdio::piped());
        assert!(
            open.status.success() && !open.stdout.is_empty(),
            "{args:?}: {open:?}"
        );
        let closed = run_with_streams(args, closed_reader(), Stdio::piped());
        assert_eq!(closed.status, open.status, "{args:?}: {closed:?}");
        assert!(closed.stderr.is_empty(), "{args:?}: {closed:?}");
    }
    let bad = run_with_streams(&["--no-such-option"], Stdio::piped(), closed_reader());
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty());
}

#[test]
fn closed_reader_fails_required_json_without_panicking() {
    for flag in ["--manifest", "--causes"] {
        let out = run_with_streams(&[flag], closed_reader(), Stdio::piped());
        assert_eq!(out.status.code(), Some(1), "{flag}: {out:?}");
        assert!(!out.stderr.is_empty(), "{flag}");
        let silent = run_with_streams(&[flag], closed_reader(), closed_reader());
        assert_eq!(silent.status.code(), Some(1), "{flag}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn full_disk_fails_even_for_ordinary_output() {
    for flag in ["--help", "--version", "--manifest", "--causes"] {
        let full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let out = run_with_streams(&[flag], full.into(), Stdio::piped());
        assert_eq!(out.status.code(), Some(1), "{flag}: {out:?}");
        assert!(!out.stderr.is_empty(), "{flag}");
    }
}

#[test]
fn unknown_option_is_refused_by_name() {
    #[allow(
        clippy::disallowed_methods,
        reason = "this CLI probe only launches daemon children; it cannot launch a browser in-process"
    )]
    let output = Command::new(binary())
        .arg("--no-such-option")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("unknown option \"--no-such-option\""),
        "refusal did not name the option: {stderr:?}"
    );
    assert!(
        stderr.contains("--help"),
        "refusal did not point at --help: {stderr:?}"
    );
}

#[test]
fn doctor_help_is_not_swallowed_by_top_level_help() {
    // `doctor --help` belongs to the doctor runner (it owns that parsing), so
    // the top-level usage must not answer it. Compare against the top-level
    // text rather than pinning the runner's answer, which lives elsewhere.
    let top = help_output("--help").stdout;
    #[allow(
        clippy::disallowed_methods,
        reason = "this CLI probe only launches daemon children; it cannot launch a browser in-process"
    )]
    let output = Command::new(binary())
        .args(["doctor", "--help"])
        .output()
        .unwrap();
    assert_ne!(
        output.stdout, top,
        "top-level --help swallowed `doctor --help`"
    );
}
