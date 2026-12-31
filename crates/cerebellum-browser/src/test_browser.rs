//! Unit-test browser launches through this helper normally use
//! `--headless=new`, so Chrome opens no window on the person's screen. Headless
//! Chrome still checks in as a foreground app and shows in the Dock while it
//! runs, so keep real-browser tests opt-in (`#[ignore]`) rather than part of an
//! ordinary test run.

#[cfg(any(
    test,
    target_os = "linux",
    target_os = "macos",
    all(windows, windows_agent_browser_reviewed)
))]
use std::ffi::OsString;

#[cfg(target_os = "linux")]
use cerebellum_linux as cdp_fixture_platform;
#[cfg(target_os = "macos")]
use cerebellum_macos as cdp_fixture_platform;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub const CDP_FIXTURE_PATH: &str = "/bin/bash";

/// A fixed shell answers DevTools pipe frames for launch and navigation tests.
/// The script does not invoke other programs or open a window or network socket.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn spawn_cdp_fixture(
    command_fd: std::os::fd::RawFd,
    response_fd: std::os::fd::RawFd,
) -> Result<cdp_fixture_platform::BarredChild, cdp_fixture_platform::SpawnError> {
    let script = r#"
while IFS= read -r -d '' command <&3; do
    id=${command#*\"id\":}; id=${id%%[!0-9]*}
    session=
    case "$command" in *'"sessionId":"fixture-session"'*) session=',"sessionId":"fixture-session"';; esac
    case "$command" in
        *'"Browser.getVersion"'*) result='{"product":"Chrome/151.0.0.0","protocolVersion":"1.3"}';;
        *'"Target.createTarget"'*) result='{"targetId":"fixture-target"}';;
        *'"Target.attachToTarget"'*) result='{"sessionId":"fixture-session"}';;
        *'"Page.getNavigationHistory"'*) result='{"currentIndex":0,"entries":[{"url":"https://example.com/fixture"}]}';;
        *'"Page.getFrameTree"'*) result='{"frameTree":{"frame":{"id":"fixture-frame","url":"https://example.com/fixture"}}}';;
        *) result='{}';;
    esac
    printf '{"id":%s,"result":%s%s}\000' "$id" "$result" "$session" >&4
    case "$command" in *'"Browser.close"'*) break;; esac
done
"#;
    cdp_fixture_platform::spawn_barred(
        std::path::Path::new(CDP_FIXTURE_PATH),
        &["-c".into(), script.into()],
        &[],
        command_fd,
        response_fd,
    )
}

#[cfg(all(windows, windows_agent_browser_reviewed))]
pub fn windows_headful_ci() -> bool {
    std::env::var_os("CI").as_deref() == Some(std::ffi::OsStr::new("true"))
        && std::env::var_os("CK_WINDOWS_BROWSER_HEADFUL_CI").as_deref()
            == Some(std::ffi::OsStr::new("1"))
}

#[cfg(all(windows, windows_agent_browser_reviewed))]
pub(crate) fn spawn_windows_barred(
    spawn: cerebellum_windows::spawn::PreparedSpawn,
    pipe: cerebellum_windows::PreparedDevToolsPipe,
    attempt: std::num::NonZeroUsize,
    arguments: &[OsString],
    headful_ci: bool,
) -> Result<
    (
        cerebellum_windows::spawn::DevToolsProcess,
        cerebellum_windows::OverlappedPipe,
        cerebellum_windows::DevToolsPipeReader,
    ),
    cerebellum_windows::spawn::SpawnError,
> {
    if !headful_ci {
        assert_headless(arguments);
    }
    spawn.spawn(pipe, attempt)
}

#[cfg(any(
    test,
    target_os = "linux",
    target_os = "macos",
    all(windows, windows_agent_browser_reviewed)
))]
fn assert_headless(arguments: &[OsString]) {
    assert!(
        arguments.iter().any(|arg| arg == "--headless=new"),
        "test browser requires --headless=new"
    );
    assert!(
        arguments.iter().any(|arg| arg == "--remote-debugging-pipe"),
        "test browser requires --remote-debugging-pipe"
    );
    assert!(
        !arguments.iter().any(|arg| {
            let arg = arg.to_string_lossy();
            arg.starts_with("--headless") && arg != "--headless=new"
        }),
        "test browser must not override --headless=new"
    );
}

#[cfg(target_os = "macos")]
pub fn spawn_for_test(
    executable: &std::path::Path,
    arguments: &[OsString],
    environment: &[(OsString, OsString)],
    command_fd: std::os::fd::RawFd,
    response_fd: std::os::fd::RawFd,
) -> Result<cerebellum_macos::BarredChild, cerebellum_macos::SpawnError> {
    if matches!(executable.to_str(), Some("/bin/sleep" | "/bin/sh")) {
        // Fixed command-line fixtures exercise image attestation, not a browser.
        return cerebellum_macos::spawn_barred(
            executable,
            arguments,
            environment,
            command_fd,
            response_fd,
        );
    }
    spawn_barred(executable, arguments, environment, command_fd, response_fd)
}

#[cfg(target_os = "macos")]
pub fn spawn_barred(
    executable: &std::path::Path,
    arguments: &[OsString],
    environment: &[(OsString, OsString)],
    command_fd: std::os::fd::RawFd,
    response_fd: std::os::fd::RawFd,
) -> Result<cerebellum_macos::BarredChild, cerebellum_macos::SpawnError> {
    assert_headless(arguments);
    record(executable, arguments, None);
    let child = cerebellum_macos::spawn_barred(
        executable,
        arguments,
        environment,
        command_fd,
        response_fd,
    )?;
    record(executable, arguments, Some(child.generation().pid));
    Ok(child)
}

#[cfg(target_os = "linux")]
pub fn spawn_barred(
    executable: &std::path::Path,
    arguments: &[OsString],
    environment: &[(OsString, OsString)],
    command_fd: std::os::fd::RawFd,
    response_fd: std::os::fd::RawFd,
) -> Result<cerebellum_linux::BarredChild, cerebellum_linux::SpawnError> {
    assert_headless(arguments);
    cerebellum_linux::spawn_barred(executable, arguments, environment, command_fd, response_fd)
}

#[cfg(target_os = "macos")]
fn record(executable: &std::path::Path, arguments: &[OsString], pid: Option<u32>) {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    use std::sync::{Mutex, OnceLock};

    static AUDIT: OnceLock<Mutex<std::fs::File>> = OnceLock::new();
    let mut audit = AUDIT
        .get_or_init(|| {
            let directory = "/tmp/cereb-headless-spawns";
            if let Err(error) = std::fs::DirBuilder::new().mode(0o700).create(directory) {
                assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
            }
            let metadata =
                std::fs::symlink_metadata(directory).expect("test browser audit directory");
            assert!(
                metadata.file_type().is_dir(),
                "test browser audit must be a directory, not a link"
            );
            assert_eq!(
                metadata.permissions().mode() & 0o077,
                0,
                "test browser audit directory must be private"
            );
            let path = format!("{directory}/{}.jsonl", std::process::id());
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .expect("create private test browser spawn audit");
            eprintln!("test browser spawn audit: {path}");
            Mutex::new(file)
        })
        .lock()
        .expect("test browser spawn audit lock");
    // Only launch metadata is recorded, never data read from a browser profile.
    let entry = serde_json::json!({
        "event": if pid.is_some() { "spawned" } else { "attempt" },
        "test": std::thread::current().name(),
        "executable": executable,
        "arguments": arguments.iter().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>(),
        "pid": pid,
    });
    writeln!(audit, "{entry}").expect("write test browser spawn audit");
    audit.flush().expect("flush test browser spawn audit");
}

#[test]
fn accepts_only_new_headless_with_a_pipe() {
    assert_headless(&["--headless=new".into(), "--remote-debugging-pipe".into()]);
}

#[test]
#[should_panic(expected = "test browser requires --headless=new")]
fn headed_browser_is_refused_before_spawn() {
    assert_headless(&["--remote-debugging-pipe".into()]);
}

#[cfg(target_os = "macos")]
#[test]
#[should_panic(expected = "test browser requires --headless=new")]
fn a_headed_launch_panics_before_the_platform_spawn() {
    let _ = spawn_barred(
        std::path::Path::new("/nonexistent/cerebellum-test-browser-guard"),
        &["--remote-debugging-pipe".into()],
        &[],
        -1,
        -1,
    );
}

#[test]
#[should_panic(expected = "test browser requires --remote-debugging-pipe")]
fn a_debugging_port_is_not_a_pipe() {
    assert_headless(&["--headless=new".into(), "--remote-debugging-port=0".into()]);
}

#[test]
#[should_panic(expected = "test browser must not override --headless=new")]
fn a_headless_override_is_refused() {
    assert_headless(&[
        "--headless=new".into(),
        "--remote-debugging-pipe".into(),
        "--headless=false".into(),
    ]);
}
