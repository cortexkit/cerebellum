//! Platform dispatch for claims about a configured browser executable.

#[cfg(target_os = "linux")]
use std::ffi::OsString;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::{
    collections::BTreeSet,
    io::{self, Read},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use crate::browser_launch::{PreSpawnIdentityVerification, VerifiedExecutableIdentity};

#[cfg(target_os = "linux")]
use crate::browser_launch::{LinuxDryRunObservation, LinuxProcessLauncher};

#[cfg(target_os = "linux")]
pub(crate) fn probe_configured_executable(
    launcher: &mut LinuxProcessLauncher,
    path: &Path,
    arguments: &[OsString],
    environment: &[(OsString, OsString)],
    expected: &str,
) -> Result<LinuxDryRunObservation, Value> {
    launcher
        .probe_configured_executable(path, arguments, environment, expected)
        .map_err(|error| {
            json!({
                "outcome": "identity_unverifiable",
                "reason": format!("{error:?}"),
            })
        })
}

#[cfg(target_os = "linux")]
pub(crate) fn validate_configured_executable_at_load(
    launcher: &mut LinuxProcessLauncher,
    path: &Path,
    arguments: &[OsString],
    environment: &[(OsString, OsString)],
    expected: &str,
) -> Result<std::path::PathBuf, Value> {
    let expected = expected.to_ascii_lowercase();
    let observation =
        probe_configured_executable(launcher, path, arguments, environment, &expected)?;
    let Some(final_image) = observation.next_exec.as_ref() else {
        if observation.observed.image_sha256 == expected {
            return Ok(observation.observed.resolved_path);
        }
        return Err(json!({
            "outcome": "executable_identity_mismatch",
            "claim_kind": "image_digest",
            "expected_identity": expected,
            "final_image_path": observation.observed.resolved_path,
            "final_image_sha256": observation.observed.image_sha256,
        }));
    };
    Err(json!({
        "outcome": "executable_identity_mismatch",
        "claim_kind": "image_digest",
        "expected_identity": expected,
        "final_image_path": final_image.resolved_path,
        "final_image_sha256": final_image.image_sha256,
    }))
}

pub fn verify_configured_executable(
    path: &Path,
    expected: &str,
) -> Result<(VerifiedExecutableIdentity, PreSpawnIdentityVerification), Value> {
    #[cfg(target_os = "macos")]
    {
        verify_code_signed_executable(Path::new("/usr/bin/codesign"), path, expected)
            .map(|identity| (identity, PreSpawnIdentityVerification::Established))
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(json!({
                "outcome": "identity_unverifiable",
                "reason": "configured_digest_invalid",
                "claim_kind": "image_digest",
            }));
        }
        Ok((
            VerifiedExecutableIdentity::ImageDigest {
                sha256: expected.to_ascii_lowercase(),
            },
            PreSpawnIdentityVerification::Unavailable,
        ))
    }
}

/// Read every signed slice of the file, then check it against configuration.
///
/// `codesign` invoked without `--arch` reports ONE slice of a universal file,
/// and the slice it picks need not be the one the kernel executes: on macOS 27
/// `/bin/sleep` is `x86_64 arm64e arm64e.x1`, the default read names
/// `arm64e.x1`, and an Apple Silicon machine runs `arm64e`. Storing that one
/// slice as "the identity of this file" made an honest launch look like a
/// substituted binary. Which slice runs is kernel policy, so this reads them
/// all and leaves the choice unpredicted.
#[cfg(target_os = "macos")]
fn verify_code_signed_executable(
    verifier: &Path,
    path: &Path,
    expected: &str,
) -> Result<VerifiedExecutableIdentity, Value> {
    // One deadline for the whole verification rather than one per read: the
    // number of reads is the file's slice count, so a per-read budget would let
    // a universal binary multiply it by four.
    let deadline = Instant::now() + VERIFIER_DEADLINE;
    let verified = collect_signing_identity(|architecture| {
        let mut command = signing_command(verifier, path, architecture);
        verifier_output(deadline, move || command.spawn()).map(|bytes| signing_details(&bytes))
    })?;
    if !verified.matches_configured(expected) {
        return Err(json!({
            "outcome": "executable_identity_mismatch",
            "claim_kind": verified.claim_kind(),
            "expected_identity": expected,
            "observed_identity": verified.display_identity(),
        }));
    }
    Ok(verified)
}

/// Read slice hashes for installed code on the resolver's bounded worker.
/// The caller checks the bundle's signature; display output is not a verdict.
/// Spawn can stall, so keep it on this worker rather than freeing the reader
/// slot while a separate thread is still trying to start the helper.
#[cfg(target_os = "macos")]
pub(crate) fn installed_slice_identity(
    path: &Path,
    budget: crate::browser_choice::resolution::ResolutionBudget,
) -> Result<VerifiedExecutableIdentity, Value> {
    installed_slices(budget, Instant::now, |architecture, deadline| {
        let mut command = signing_command(Path::new("/usr/bin/codesign"), path, architecture);
        run_verifier_child(deadline, || command.spawn())
    })
}

#[cfg(target_os = "macos")]
fn installed_slices(
    budget: crate::browser_choice::resolution::ResolutionBudget,
    mut now: impl FnMut() -> Instant,
    mut read: impl FnMut(Option<&str>, Instant) -> Result<Vec<u8>, Value>,
) -> Result<VerifiedExecutableIdentity, Value> {
    let start = now();
    let deadline = start
        + budget
            .remaining_at(start, VERIFIER_DEADLINE)
            .ok_or_else(|| identity_unverifiable("verifier_timed_out"))?;
    collect_signing_identity(|architecture| {
        if now() >= deadline {
            return Err(identity_unverifiable("verifier_timed_out"));
        }
        let bytes = read(architecture, deadline);
        if now() >= deadline {
            return Err(identity_unverifiable("verifier_timed_out"));
        }
        installed_signing_details(&bytes?, architecture.is_some())
    })
}

#[cfg(target_os = "macos")]
fn collect_signing_identity(
    mut read: impl FnMut(Option<&str>) -> Result<SigningDetails, Value>,
) -> Result<VerifiedExecutableIdentity, Value> {
    let whole_file = read(None)?;
    let Some(architectures) = whole_file
        .format
        .as_deref()
        .and_then(signed_slice_architectures)
    else {
        // Never fall back to the unqualified read: that read is exactly the
        // one that named the wrong slice, so using it here would restore the
        // defect for every file whose format this code cannot enumerate.
        return Err(identity_unverifiable("verifier_failed"));
    };

    let mut signing_identifier: Option<String> = None;
    let mut slice_code_hashes = BTreeSet::new();
    for architecture in &architectures {
        let slice = read(Some(architecture))?;
        let (Some(identifier), Some(code_hash)) = (slice.identifier, slice.code_hash) else {
            return Err(identity_unverifiable("verifier_failed"));
        };
        // Asking for an architecture the file does not contain returns some
        // other slice rather than failing, so the answer is checked against
        // the question. Without this, a silently substituted slice would leave
        // the real one out of the set and refuse the launch it should admit.
        if slice.format.as_deref().and_then(signed_slice_architectures)
            != Some(vec![architecture.clone()])
        {
            return Err(identity_unverifiable("verifier_failed"));
        }
        // Slices that disagree about who signed them are not one program, and
        // there would be no single identifier to compare against config.
        match &signing_identifier {
            None => signing_identifier = Some(identifier),
            Some(first) if first != &identifier => {
                return Err(identity_unverifiable("verifier_failed"))
            }
            Some(_) => {}
        }
        slice_code_hashes.insert(code_hash);
    }
    let Some(signing_identifier) = signing_identifier else {
        return Err(identity_unverifiable("verifier_failed"));
    };

    Ok(VerifiedExecutableIdentity::CodeSignedFile {
        signing_identifier,
        slice_code_hashes,
    })
}

/// The signing facts one `codesign -d` read reported.
#[cfg(target_os = "macos")]
struct SigningDetails {
    identifier: Option<String>,
    format: Option<String>,
    code_hash: Option<String>,
}

/// How long the whole identity verification may spend inside the verifier.
///
/// A healthy `codesign -d` answers in tens of milliseconds. The bound exists
/// because the verifier is a SUBPROCESS WHOSE LATENCY IS NOT OURS: measured on
/// macOS 27.0, `codesign -d` on an unsigned file under `$TMPDIR` never returns
/// while the identical bytes under `/tmp` answer instantly, with `syspolicyd`
/// burning CPU throughout. Unbounded, that hangs a browser launch forever --
/// and it did hang this crate's own suite indefinitely, which is how it was
/// found. A refusal that arrives is worth more than a verdict that never does.
#[cfg(target_os = "macos")]
const VERIFIER_DEADLINE: Duration = Duration::from_secs(5);

/// How often the deadline is checked while the verifier runs.
#[cfg(target_os = "macos")]
const VERIFIER_POLL_INTERVAL: Duration = Duration::from_millis(10);

#[cfg(target_os = "macos")]
fn signing_command(verifier: &Path, path: &Path, architecture: Option<&str>) -> Command {
    let mut command = Command::new(verifier);
    crate::launch_nonce::without_launch_nonce(&mut command);
    command.args(["-d", "--verbose=4"]);
    if let Some(architecture) = architecture {
        command.args(["--arch", architecture]);
    }
    command
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

#[cfg(target_os = "macos")]
fn signing_details(output: &[u8]) -> SigningDetails {
    let details = String::from_utf8_lossy(output);
    let mut parsed = SigningDetails {
        identifier: None,
        format: None,
        code_hash: None,
    };
    for line in details.lines() {
        if let Some(value) = line.strip_prefix("Identifier=") {
            parsed.identifier = Some(value.to_string());
        } else if let Some(value) = line.strip_prefix("Format=") {
            parsed.format = Some(value.to_string());
        } else if let Some(value) = line.strip_prefix("CDHash=") {
            parsed.code_hash = Some(value.to_ascii_lowercase());
        }
    }
    parsed
}

#[cfg(target_os = "macos")]
fn installed_signing_details(output: &[u8], slice: bool) -> Result<SigningDetails, Value> {
    let details = signing_details(output);
    let format = details.format.as_deref().unwrap_or_default();
    let format = format.strip_prefix("app bundle with ").unwrap_or(format);
    let architectures = signed_slice_architectures(format)
        .ok_or_else(|| identity_unverifiable("verifier_failed"))?;
    let valid_format = (format.starts_with("Mach-O thin (") && architectures.len() == 1)
        || (!slice
            && format.starts_with("Mach-O universal (")
            && architectures.len() > 1
            && architectures.iter().collect::<BTreeSet<_>>().len() == architectures.len());
    let valid_hash = details
        .code_hash
        .as_deref()
        .is_some_and(|hash| hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    if !valid_format || (slice && !valid_hash) {
        return Err(identity_unverifiable("verifier_failed"));
    }
    Ok(details)
}

#[cfg(target_os = "macos")]
fn verifier_output(
    deadline: Instant,
    spawn: impl FnOnce() -> io::Result<Child> + Send + 'static,
) -> Result<Vec<u8>, Value> {
    // macOS can block in spawn while evaluating system policy. Only wait for
    // the worker's reply, never for the worker itself or its child cleanup.
    let (result, reply) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("browser-signing-read".into())
        .spawn(move || {
            let _ = result.send(run_verifier_child(deadline, spawn));
        })
        .map_err(|_| identity_unverifiable("verifier_failed"))?;
    match reply.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(outcome) => outcome,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(identity_unverifiable("verifier_timed_out")),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(identity_unverifiable("verifier_failed")),
    }
}

#[cfg(target_os = "macos")]
fn run_verifier_child(
    deadline: Instant,
    spawn: impl FnOnce() -> io::Result<Child>,
) -> Result<Vec<u8>, Value> {
    if Instant::now() >= deadline {
        return Err(identity_unverifiable("verifier_timed_out"));
    }
    let mut child = spawn().map_err(|error| {
        identity_unverifiable(if error.kind() == io::ErrorKind::NotFound {
            "verifier_missing"
        } else {
            "verifier_failed"
        })
    })?;
    let outcome = read_verifier_stderr(&mut child, deadline);
    if outcome.is_err() && !matches!(child.try_wait(), Ok(Some(_))) {
        // A child stuck in the kernel may not exit promptly even after SIGKILL.
        // Give it one chance to be reaped without blocking this worker on it.
        let _ = child.kill();
        thread::sleep(VERIFIER_POLL_INTERVAL);
        let _ = child.try_wait();
    }
    outcome
}

#[cfg(target_os = "macos")]
fn read_verifier_stderr(child: &mut Child, deadline: Instant) -> Result<Vec<u8>, Value> {
    use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};

    if Instant::now() >= deadline {
        return Err(identity_unverifiable("verifier_timed_out"));
    }
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| identity_unverifiable("verifier_failed"))?;
    let flags = fcntl_getfl(&stderr).map_err(|_| identity_unverifiable("verifier_failed"))?;
    fcntl_setfl(&stderr, flags | OFlags::NONBLOCK)
        .map_err(|_| identity_unverifiable("verifier_failed"))?;

    // Drain while the child runs so a full pipe cannot stop it from exiting.
    // Keep checking the deadline after exit too: a descendant can keep the
    // write end open, making a blocking read wait indefinitely for EOF.
    let mut output = Vec::new();
    let mut buffer = [0; 8192];
    let mut eof = false;
    loop {
        if Instant::now() >= deadline {
            return Err(identity_unverifiable("verifier_timed_out"));
        }
        if let Some(status) = child
            .try_wait()
            .map_err(|_| identity_unverifiable("verifier_failed"))?
        {
            if !status.success() {
                return Err(identity_unverifiable("verifier_failed"));
            }
            if eof {
                return Ok(output);
            }
        }
        if !eof {
            match stderr.read(&mut buffer) {
                Ok(0) => {
                    eof = true;
                    continue;
                }
                Ok(n) => {
                    output.extend_from_slice(&buffer[..n]);
                    continue;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return Err(identity_unverifiable("verifier_failed")),
            }
        }
        thread::sleep(
            VERIFIER_POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

/// The architecture slices a `codesign` `Format=` value names, in file order.
///
/// The shapes seen in the wild all carry the slice list in parentheses:
/// `Mach-O universal (x86_64 arm64e arm64e.x1)`, `Mach-O thin (arm64)`, and
/// `app bundle with Mach-O universal (x86_64 arm64)`. Anything else -- a
/// `generic` signature over something that is not Mach-O, or a shape a later
/// macOS invents -- returns `None`, which callers must treat as "this file's
/// slices are unknown" rather than falling back to a single read.
///
/// Only macOS produces these strings, but parsing them needs no platform, so
/// this is not gated and its behaviour can be tested on any host.
pub fn signed_slice_architectures(format: &str) -> Option<Vec<String>> {
    let opened = format.find('(')?;
    let closed = format.rfind(')')?;
    let listed = format.get(opened + 1..closed)?;
    let architectures: Vec<String> = listed.split_whitespace().map(str::to_string).collect();
    if architectures.is_empty() || !architectures.iter().all(|name| is_architecture_name(name)) {
        return None;
    }
    Some(architectures)
}

/// Whether a token can be an architecture name rather than, say, a flag.
///
/// The names go back to `codesign` as `--arch` arguments, so a token that
/// could be read as an option is refused before it is passed as one.
fn is_architecture_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '.'
        })
}

#[cfg(target_os = "macos")]
fn identity_unverifiable(reason: &'static str) -> Value {
    json!({
        "outcome": "identity_unverifiable",
        "reason": reason,
        "claim_kind": "code_signed",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use crate::test_support::HANG_GUARD;

    #[cfg(target_os = "linux")]
    use std::ffi::OsString;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_config_probe_refuses_a_wrapper_pin_with_the_final_image_digest() {
        use std::fs;
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixStream;

        let root = std::env::temp_dir().join(format!(
            "cerebellum-linux-config-probe-{}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("create probe fixture directory");
        let wrapper = root.join("wrapper");
        fs::write(&wrapper, "#!/bin/sh\nexec /bin/sleep 30\n").expect("write wrapper fixture");
        let mut permissions = fs::metadata(&wrapper)
            .expect("wrapper metadata")
            .permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&wrapper, permissions).expect("make wrapper executable");
        let wrapper_digest = sha256_file_for_test(&wrapper);
        let (command_child, _command_parent) = UnixStream::pair().expect("command pair");
        let (_response_parent, response_child) = UnixStream::pair().expect("response pair");
        let mut launcher =
            LinuxProcessLauncher::new(command_child.as_raw_fd(), response_child.as_raw_fd());

        let refusal = validate_configured_executable_at_load(
            &mut launcher,
            &wrapper,
            &[OsString::from("--remote-debugging-pipe")],
            &[],
            &wrapper_digest,
        )
        .expect_err("a wrapper digest must be refused");

        assert_eq!(refusal["outcome"], "executable_identity_mismatch");
        assert_eq!(
            refusal["final_image_path"],
            fs::canonicalize("/bin/sleep")
                .expect("sleep path")
                .to_string_lossy()
                .as_ref()
        );
        assert_eq!(
            refusal["final_image_sha256"],
            sha256_file_for_test(Path::new("/bin/sleep"))
        );
        fs::remove_dir_all(root).expect("remove probe fixture directory");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_config_probe_accepts_a_pin_for_the_terminal_image_and_reaps_it() {
        use std::fs;
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixStream;

        let root = std::env::temp_dir().join(format!(
            "cerebellum-linux-config-probe-terminal-{}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("create terminal probe directory");
        let wrapper = root.join("terminal");
        fs::write(&wrapper, "#!/bin/sh\nexec /bin/sleep 30\n").expect("write terminal wrapper");
        let mut permissions = fs::metadata(&wrapper)
            .expect("terminal metadata")
            .permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&wrapper, permissions).expect("make terminal wrapper executable");
        let (command_child, _command_parent) = UnixStream::pair().expect("command pair");
        let (_response_parent, response_child) = UnixStream::pair().expect("response pair");
        let mut launcher =
            LinuxProcessLauncher::new(command_child.as_raw_fd(), response_child.as_raw_fd());
        let expected = sha256_file_for_test(Path::new("/bin/sleep"));

        let observation = probe_configured_executable(
            &mut launcher,
            &wrapper,
            &[OsString::from("--remote-debugging-pipe")],
            &[],
            &expected,
        )
        .expect("terminal image probe");
        assert_eq!(observation.next_exec, None);
        assert_eq!(observation.observed.image_sha256, expected);
        assert_eq!(
            cerebellum_linux::process_start_time(observation.generation.pid),
            cerebellum_linux::ProcessStartTime::NoSuchProcess
        );
        fs::remove_dir_all(root).expect("remove terminal probe directory");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_config_probe_deadline_reports_the_still_mismatching_image() {
        let refusal = linux_fixture_probe_refusal("/bin/sleep", &[OsString::from("30")]);
        assert_eq!(refusal["outcome"], "executable_identity_mismatch");
        assert_eq!(
            refusal["final_image_path"],
            std::fs::canonicalize("/bin/sleep")
                .unwrap()
                .to_string_lossy()
                .as_ref()
        );
        assert_eq!(
            refusal["final_image_sha256"],
            sha256_file_for_test(Path::new("/bin/sleep"))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_config_probe_exit_before_a_match_has_a_distinct_reason() {
        let refusal = linux_fixture_probe_refusal("/bin/true", &[]);
        assert_eq!(refusal["outcome"], "identity_unverifiable");
        assert_eq!(refusal["reason"], "ExitedBeforeFinalImage");
    }

    #[cfg(target_os = "linux")]
    fn linux_fixture_probe_refusal(path: &str, arguments: &[OsString]) -> Value {
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;

        let (command_child, _command_parent) = UnixStream::pair().unwrap();
        let (_response_parent, response_child) = UnixStream::pair().unwrap();
        let mut launcher =
            LinuxProcessLauncher::new(command_child.as_raw_fd(), response_child.as_raw_fd());
        validate_configured_executable_at_load(
            &mut launcher,
            Path::new(path),
            arguments,
            &[],
            &"0".repeat(64),
        )
        .expect_err("unmatched image must be refused")
    }

    #[cfg(target_os = "linux")]
    fn sha256_file_for_test(path: &Path) -> String {
        use sha2::{Digest, Sha256};
        let bytes = std::fs::read(path).expect("read digest fixture");
        format!("{:x}", Sha256::digest(bytes))
    }

    #[cfg(target_os = "macos")]
    fn genuine_mismatch() -> Value {
        verify_code_signed_executable(
            Path::new("/usr/bin/codesign"),
            Path::new("/bin/sh"),
            "identity-that-cannot-match-the-system-shell",
        )
        .expect_err("the system shell must not match the deliberately different identity")
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_blocked_verifier_spawn_observes_the_deadline() {
        let (entered, spawning) = mpsc::channel();
        let (release, blocked) = mpsc::channel::<()>();
        let (result, reply) = mpsc::channel();
        thread::spawn(move || {
            let outcome = verifier_output(Instant::now() + VERIFIER_DEADLINE, move || {
                entered.send(()).expect("report entry to the fake spawn");
                let _ = blocked.recv();
                Err(io::ErrorKind::NotFound.into())
            });
            let _ = result.send(outcome);
        });
        spawning
            .recv_timeout(HANG_GUARD)
            .expect("fake spawn entered");
        let outcome = reply.recv_timeout(HANG_GUARD);
        drop(release);
        let refusal = outcome
            .expect("the verifier did not return while spawn was blocked")
            .expect_err("a blocked spawn cannot establish an identity");
        assert_eq!(refusal["reason"], "verifier_timed_out");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_blocked_verifier_stderr_observes_the_deadline() {
        let (read, release) = io::pipe().expect("create pipe to release stderr holder");
        let (result, reply) = mpsc::channel();
        thread::spawn(move || {
            // The background shell inherits stderr and waits for EOF on fd 3.
            // The verifier itself exits successfully with some output available.
            let mut child = Command::new("/bin/sh")
                .args([
                    "-c",
                    "exec 3<&0; (read -r line <&3) & printf 'Identifier=example\\n' >&2",
                ])
                .stdin(read)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn fake verifier");
            assert!(child.wait().expect("wait for fake verifier").success());

            let outcome = verifier_output(Instant::now() + VERIFIER_DEADLINE, || Ok(child));
            let _ = result.send(outcome);
        });
        let outcome = reply.recv_timeout(HANG_GUARD);
        drop(release);
        let refusal = outcome
            .expect("the verifier did not return while stderr was held open")
            .expect_err("incomplete verifier output cannot establish an identity");
        assert_eq!(refusal["reason"], "verifier_timed_out");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_verifier_that_never_answers_times_out_rather_than_hanging() {
        // A fake verifier sleeps 600s (ten HANG_GUARDs), so its natural exit
        // cannot conceal a missing verifier deadline; the test guard only
        // catches a wait that never ends.
        let pid_file =
            std::env::temp_dir().join(format!("ckdev-verifier-sleeper-{}.pid", std::process::id()));
        let sleeper = crate::content_named_fixture::content_named_fixture(
            "slow-verifier-sleeper",
            "sleep",
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$$\" > '{}'\nexec /bin/sleep 600\n",
                pid_file.display()
            )
            .as_bytes(),
            0o755,
        );
        // Replace the shell, so the timeout kills the sleeper itself rather
        // than leaving a grandchild alive after killing its waiting parent.
        let verifier = crate::content_named_fixture::content_named_fixture(
            "slow-verifier",
            "codesign",
            format!("#!/bin/sh\nexec '{}'\n", sleeper.display()).as_bytes(),
            0o755,
        );
        let verifier = verifier.to_path_buf();
        let path = Path::new("/bin/sh").to_path_buf();
        let (result, reply) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let outcome = verify_code_signed_executable(&verifier, &path, "com.apple.sh");
            let _ = result.send(outcome);
        });
        let refusal = reply
            .recv_timeout(HANG_GUARD)
            .expect("the bounded verifier did not return before HANG_GUARD")
            .expect_err("a verifier that never answers cannot establish an identity");

        assert_eq!(refusal["outcome"], "identity_unverifiable");
        assert_eq!(refusal["reason"], "verifier_timed_out");
        assert_ne!(refusal["reason"], "verifier_failed");

        let pid = std::fs::read_to_string(&pid_file)
            .expect("sleeper recorded its pid")
            .trim()
            .parse::<u32>()
            .expect("sleeper pid");
        std::fs::remove_file(pid_file).expect("remove sleeper pid file");
        // The worker may finish killing the child after the caller returns.
        // Observe the exit under the shared hang guard.
        let deadline = std::time::Instant::now() + HANG_GUARD;
        while verifier_is_running(pid) {
            if std::time::Instant::now() >= deadline {
                // Do not leave a ten-minute sleeper behind on failure.
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
                panic!("the timed-out verifier left sleep pid {pid} running past HANG_GUARD");
            }
            std::thread::sleep(VERIFIER_POLL_INTERVAL);
        }
    }

    #[cfg(target_os = "macos")]
    fn verifier_is_running(pid: u32) -> bool {
        // The timeout only polls once to reap. An exit after that poll can
        // leave a zombie, for which kill -0 still succeeds despite no code
        // running and no open descriptors remaining.
        match cerebellum_macos::process_owner(pid) {
            cerebellum_macos::ProcessOwner::Running { zombie, .. } => !zombie,
            cerebellum_macos::ProcessOwner::NoSuchProcess => false,
            state => panic!("cannot read verifier pid {pid} state: {state:?}"),
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_killed_but_unreaped_verifier_is_not_still_running() {
        use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};
        use std::os::unix::process::ExitStatusExt;

        let mut sleeper = std::process::Command::new("/bin/sleep")
            .arg("600")
            .spawn()
            .expect("spawn sleeper");
        let pid = sleeper.id();
        assert!(verifier_is_running(pid), "a live sleeper must be detected");
        sleeper.kill().expect("send SIGKILL to sleeper");

        // Keep the child unreaped until its state has been inspected. This
        // reproduces a verifier exiting after the timeout's last try_wait.
        let deadline = std::time::Instant::now() + HANG_GUARD;
        loop {
            if waitid(
                WaitId::Pid(Pid::from_child(&sleeper)),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
            )
            .expect("observe sleeper exit without reaping")
            .is_some()
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the killed sleeper did not exit before HANG_GUARD"
            );
            std::thread::sleep(VERIFIER_POLL_INTERVAL);
        }
        let exists = std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .status()
            .expect("probe unreaped sleeper pid")
            .success();
        let running = verifier_is_running(pid);
        // Reap before asserting so a failing regression test leaves no zombie.
        let status = sleeper.wait().expect("reap killed sleeper");
        assert_eq!(status.signal(), Some(9), "the sleeper died from SIGKILL");
        assert!(exists, "the unreaped sleeper must still have a pid");
        assert!(
            !running,
            "the killed, unreaped verifier pid {pid} is not running"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn verifier_that_cannot_run_is_unverifiable_not_an_identity_mismatch() {
        let refusal = verify_code_signed_executable(
            Path::new("/path/where/codesign/does/not/exist"),
            Path::new("/bin/sh"),
            "com.apple.sh",
        )
        .expect_err("the nonexistent verifier must fail to run");

        assert_eq!(refusal["outcome"], "identity_unverifiable");
        assert_ne!(refusal["outcome"], "executable_identity_mismatch");
        assert_eq!(refusal["reason"], "verifier_missing");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn genuine_identity_mismatch_is_not_reported_as_unverifiable() {
        let refusal = genuine_mismatch();

        assert_eq!(refusal["outcome"], "executable_identity_mismatch");
        assert_ne!(refusal["outcome"], "identity_unverifiable");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn identity_mismatch_refusal_carries_the_claim_kind_as_a_field() {
        let refusal = genuine_mismatch();

        assert_eq!(refusal["claim_kind"], "code_signed");
        assert!(refusal["observed_identity"]
            .as_str()
            .is_some_and(|identity| identity.starts_with("identifier=com.apple.sh;cdhashes={")));
    }

    #[test]
    fn format_line_parsing() {
        assert_eq!(
            signed_slice_architectures("Mach-O universal (x86_64 arm64e arm64e.x1)"),
            Some(vec![
                "x86_64".to_string(),
                "arm64e".to_string(),
                "arm64e.x1".to_string(),
            ])
        );
        assert_eq!(
            signed_slice_architectures("Mach-O thin (arm64)"),
            Some(vec!["arm64".to_string()])
        );
        assert_eq!(
            signed_slice_architectures("app bundle with Mach-O universal (x86_64 arm64)"),
            Some(vec!["x86_64".to_string(), "arm64".to_string()])
        );
        // A signature over something that is not Mach-O names no slices, and
        // neither does a shape this parser has never seen. Both must refuse
        // rather than resolve to the one slice an unqualified read reports.
        assert_eq!(signed_slice_architectures("generic"), None);
        assert_eq!(signed_slice_architectures("Mach-O universal ()"), None);
        // Slice names are handed back to the verifier as arguments, so a name
        // that could be read as an option is not a name.
        assert_eq!(
            signed_slice_architectures("Mach-O universal (x86_64 --output)"),
            None
        );
    }

    /// Write an executable stand-in for `codesign` that prints the signing
    /// lines the real tool prints, so slice collection can be observed without
    /// depending on which slices this machine's system binaries happen to have.
    #[cfg(target_os = "macos")]
    fn fake_verifier(name: &str, script: &str) -> std::path::PathBuf {
        // Keep this under /tmp: on macOS 27, system-policy evaluation of a
        // newly written executable under the per-user $TMPDIR can block its
        // exec and prevent the fixture from ever returning its signing details.
        crate::content_named_fixture::content_named_fixture(
            name,
            "codesign",
            script.as_bytes(),
            0o700,
        )
    }

    #[cfg(target_os = "macos")]
    const TWO_SLICE_VERIFIER: &str = r#"#!/bin/sh
arch=""
while [ $# -gt 0 ]; do
  if [ "$1" = "--arch" ]; then arch="$2"; fi
  shift
done
if [ -z "$arch" ]; then
  echo 'Identifier=com.example.two-slice' >&2
  echo 'Format=Mach-O universal (x86_64 arm64e)' >&2
  echo 'CDHash=1111aaaa' >&2
else
  echo 'Identifier=com.example.two-slice' >&2
  echo "Format=Mach-O thin ($arch)" >&2
  if [ "$arch" = x86_64 ]; then echo 'CDHash=1111AAAA' >&2; else echo 'CDHash=2222bbbb' >&2; fi
fi
"#;

    #[cfg(target_os = "macos")]
    #[test]
    fn every_slice_of_a_universal_file_is_collected_before_spawn() {
        let verifier = fake_verifier("two-slice", TWO_SLICE_VERIFIER);

        let verified = verify_code_signed_executable(
            &verifier,
            Path::new("/bin/sleep"),
            "com.example.two-slice",
        )
        .expect("a two-slice file verifies against its signing identifier");

        // A verifier that read only the unqualified default slice would record
        // one hash here, which is the read that refused honest launches.
        assert_eq!(
            verified,
            VerifiedExecutableIdentity::CodeSignedFile {
                signing_identifier: "com.example.two-slice".to_string(),
                slice_code_hashes: BTreeSet::from(
                    ["1111aaaa".to_string(), "2222bbbb".to_string(),]
                ),
            }
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn slices_signed_by_different_identifiers_are_unverifiable() {
        let verifier = fake_verifier(
            "split-identifier",
            r#"#!/bin/sh
arch=""
while [ $# -gt 0 ]; do
  if [ "$1" = "--arch" ]; then arch="$2"; fi
  shift
done
if [ -z "$arch" ]; then
  echo 'Identifier=com.example.first' >&2
  echo 'Format=Mach-O universal (x86_64 arm64e)' >&2
else
  echo "Format=Mach-O thin ($arch)" >&2
  if [ "$arch" = x86_64 ]; then
    echo 'Identifier=com.example.first' >&2
  else
    echo 'Identifier=com.example.second' >&2
  fi
  echo 'CDHash=3333cccc' >&2
fi
"#,
        );

        let refusal =
            verify_code_signed_executable(&verifier, Path::new("/bin/sleep"), "com.example.first")
                .expect_err("slices that name different signers are not one program");

        assert_eq!(refusal["outcome"], "identity_unverifiable");
        assert_eq!(refusal["reason"], "verifier_failed");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_unparseable_format_refuses_instead_of_reading_one_slice() {
        let verifier = fake_verifier(
            "generic-format",
            "#!/bin/sh\necho 'Identifier=com.example.generic' >&2\necho 'Format=generic' >&2\necho 'CDHash=4444dddd' >&2\n",
        );

        let refusal = verify_code_signed_executable(
            &verifier,
            Path::new("/bin/sleep"),
            "com.example.generic",
        )
        .expect_err("a format naming no slices cannot be enumerated");

        assert_eq!(refusal["outcome"], "identity_unverifiable");
        assert_eq!(refusal["reason"], "verifier_failed");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn installed_slice_inventory_requires_complete_matching_architectures() {
        use crate::browser_choice::resolution::ResolutionBudget;

        const HASH_X86: &str = "11223344556677889900aabbccddeeff00112233";
        const HASH_ARM: &str = "223344556677889900aabbccddeeff0011223344";
        let start = Instant::now();
        let inventory = |format: &str, observations: &[(&str, &str, &str)]| {
            let mut reads = observations.iter();
            installed_slices(
                ResolutionBudget::until(start + Duration::from_secs(8)),
                || start,
                |requested, deadline| {
                    assert_eq!(deadline, start + Duration::from_secs(5));
                    if let Some(requested) = requested {
                        let (arch, observed, hash) = reads.next().unwrap();
                        assert_eq!(requested, *arch);
                        Ok(format!("Format=Mach-O thin ({observed})\nIdentifier=com.google.Chrome\nCDHash={hash}\n").into_bytes())
                    } else {
                        Ok(format!("Format={format}\n").into_bytes())
                    }
                },
            )
        };
        let universal = "Mach-O universal (x86_64 arm64)";
        for (format, readings, hashes) in [
            (
                universal,
                &[("x86_64", "x86_64", HASH_X86), ("arm64", "arm64", HASH_ARM)][..],
                BTreeSet::from([HASH_X86.to_owned(), HASH_ARM.to_owned()]),
            ),
            (
                "Mach-O thin (arm64)",
                &[("arm64", "arm64", HASH_ARM)][..],
                BTreeSet::from([HASH_ARM.to_owned()]),
            ),
        ] {
            assert_eq!(
                inventory(format, readings).unwrap(),
                VerifiedExecutableIdentity::CodeSignedFile {
                    signing_identifier: "com.google.Chrome".to_owned(),
                    slice_code_hashes: hashes,
                }
            );
        }
        for (format, readings) in [
            ("Mach-O universal (arm64)", &[][..]),
            ("Mach-O universal (arm64 arm64)", &[][..]),
            (universal, &[("x86_64", "arm64", HASH_ARM)][..]),
            (
                universal,
                &[("x86_64", "x86_64", HASH_X86), ("arm64", "arm64", "")][..],
            ),
        ] {
            assert_eq!(
                inventory(format, readings).unwrap_err()["reason"],
                "verifier_failed"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn installed_slice_inventory_discards_a_late_slice_under_the_same_deadline() {
        use crate::browser_choice::resolution::ResolutionBudget;
        use std::cell::Cell;

        let start = Instant::now();
        let deadline = start + Duration::from_millis(100);
        let now = Cell::new(start);
        let mut calls = Vec::new();
        let refusal = installed_slices(ResolutionBudget::until(deadline), || now.get(), |arch, limit| {
            assert_eq!(limit, deadline);
            calls.push(arch.map(str::to_owned));
            if arch.is_some() {
                now.set(deadline);
                Ok(b"Format=Mach-O thin (x86_64)\nIdentifier=com.google.Chrome\nCDHash=11223344556677889900aabbccddeeff00112233\n".to_vec())
            } else {
                Ok(b"Format=Mach-O universal (x86_64 arm64)\n".to_vec())
            }
        }).unwrap_err();
        assert_eq!(calls, [None, Some("x86_64".to_owned())]);
        assert_eq!(refusal["reason"], "verifier_timed_out");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn installed_slice_inventory_reads_a_native_executable_without_starting_it() {
        use crate::browser_choice::resolution::ResolutionBudget;

        let identity = installed_slice_identity(
            Path::new("/bin/sleep"),
            ResolutionBudget::until(Instant::now() + VERIFIER_DEADLINE),
        )
        .unwrap();
        assert!(
            matches!(identity, VerifiedExecutableIdentity::CodeSignedFile {
            signing_identifier, slice_code_hashes,
        } if signing_identifier == "com.apple.sleep" && !slice_code_hashes.is_empty())
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_system_binary_verifies_through_the_real_verifier() {
        let (verified, checkpoint) =
            verify_configured_executable(Path::new("/bin/sleep"), "com.apple.sleep")
                .expect("verify the system sleep binary");

        assert_eq!(checkpoint, PreSpawnIdentityVerification::Established);
        let VerifiedExecutableIdentity::CodeSignedFile {
            signing_identifier,
            slice_code_hashes,
        } = &verified
        else {
            panic!("a macOS executable verifies as a code-signed file");
        };
        assert_eq!(signing_identifier, "com.apple.sleep");
        // How many slices Apple ships varies by release, so the claim here is
        // only that the real tool was driven end to end. That the set contains
        // the slice the kernel actually runs is proved by the launch test that
        // spawns this binary and re-reads the running image.
        assert!(!slice_code_hashes.is_empty());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn platform_without_a_verifier_uses_configured_digest_for_after_exec_attestation() {
        let (identity, checkpoint) = verify_configured_executable(
            Path::new("/bin/sh"),
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .expect("Linux compares the configured digest after exec");

        assert_eq!(
            identity,
            VerifiedExecutableIdentity::ImageDigest {
                sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                    .to_string(),
            }
        );
        assert_eq!(checkpoint, PreSpawnIdentityVerification::Unavailable);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn malformed_configured_digest_remains_unverifiable() {
        let refusal = verify_configured_executable(Path::new("/bin/sh"), &"g".repeat(64))
            .expect_err("an unusable digest must refuse");

        assert_eq!(refusal["outcome"], "identity_unverifiable");
        assert_eq!(refusal["reason"], "configured_digest_invalid");
        assert_eq!(refusal["claim_kind"], "image_digest");
    }
}
