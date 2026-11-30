use super::*;
use cerebellum_bridge_protocol::{windows, HostParentAttestation, PlatformParentAttestation};
use cerebellum_windows::{
    create_test_pipe_instance_default_security, measure_image_check, open_named_pipe_client,
    process_parents, retain_process_handle_for_image, system_time_100ns, trace_image_checks,
    ImageCheckTrace, OverlappedPipe,
};
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::windows::io::AsHandle;
use std::process::Stdio;

const CHILD: &str = "windows::fixture_entry";
const FIRST_PROBE: &str = "first-probe";
const CHROME_TIMEOUT_OBSERVATION: Duration = Duration::from_secs(45);

// How long the fixture waits for Chrome to write its DevToolsActivePort file.
// A fresh hosted runner's first Chrome start is slow, and the follow-up watch
// below tells a slow start from a hang: run 46447606277 (30 Nov) saw a cold
// start reach readiness at 25.5 s with Chrome running throughout, after earlier
// cold starts of 7 s. Later starts take 0.2-0.5 s. This is a fixture wait, not
// the product's launch deadline, which stays a setting.
const CHROME_START_LIMIT: Duration = Duration::from_secs(60);

// A cold Windows catalog and trust cache can delay the first parent check.
// Run 46108328089 measured 53.7 ms for the cmd catalog hash, 271.2 ms for
// CryptCATAdminEnumCatalogFromHash, and 50.8 ms and 203.3 ms for the two
// WinVerifyTrust calls. The same-process repeat took 34 ms. Allow 1 s only
// for the runner's first probe, not for each new child process.
const FIRST_STEP1_LIMIT: Duration = Duration::from_millis(1_000);

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} is not bound")))
}

fn pipe_name(root: &Path) -> OsString {
    format!(r"\\.\pipe\{}", root.file_name().unwrap().to_str().unwrap()).into()
}

fn read_packet(pipe: &OverlappedPipe) -> Vec<u8> {
    let until = Some(Instant::now() + READY_LIMIT);
    let mut packet = Vec::new();
    while packet.len() < 4096 {
        let mut byte = [0];
        assert_eq!(
            pipe.read(&mut byte, until).unwrap(),
            1,
            "pipe closed without a packet"
        );
        if byte == *b"\n" {
            return packet;
        }
        packet.push(byte[0]);
    }
    panic!("fixture packet exceeded its bound");
}

fn write_packet(pipe: &OverlappedPipe, packet: &impl std::fmt::Display) {
    let bytes = format!("{packet}\n");
    let written = pipe
        .write(bytes.as_bytes(), Some(Instant::now() + READY_LIMIT))
        .unwrap();
    assert_eq!(written, bytes.len());
}

#[test]
#[ignore = "subprocess entry point"]
fn fixture_entry() {
    let root = env_path("CK_IMAGE_TEST_ROOT");
    match std::env::var("CK_IMAGE_TEST_ENTRY").unwrap().as_str() {
        "server" => run_server(&root, &pipe_name(&root)),
        FIRST_PROBE => run_probe(&root, &pipe_name(&root), FIRST_STEP1_LIMIT),
        "probe" => run_probe(&root, &pipe_name(&root), CHECK_LIMIT),
        "cmd-roundtrip" => {
            println!("fixture probe reached stdout");
            eprintln!("fixture probe reached stderr");
        }
        entry => panic!("unknown fixture entry: {entry}"),
    }
}

fn run_probe(root: &Path, name: &OsStr, step1_limit: Duration) {
    let key = parse_public_key(TEST_PEER_PUBLIC_KEY_HEX).unwrap();
    println!(
        "step 1 parent starting: Unix epoch ms = {}, probe pid = {}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
        std::process::id(),
    );
    let attest = || windows::attest_parent(&native_parent_key());
    let (step1, evidence) = time_parent_check("step 1 parent", attest);
    let evidence = match evidence {
        Ok(evidence) => evidence,
        Err(error) => {
            fs::write(root.join("refused"), error.to_string()).unwrap();
            assert_sample_budget("step 1 parent", step1, step1_limit);
            return;
        }
    };
    evidence.check_before_connect().unwrap();
    let (handle, connected_at) = open_named_pipe_client(name).unwrap();
    let step2_start = Instant::now();
    windows::observe_server_peer(&handle, connected_at)
        .unwrap()
        .verify_cerebellum(&key)
        .unwrap();
    let step2 = step2_start.elapsed();
    let pipe = OverlappedPipe::new(handle);
    let mut attestation = evidence.attestation().clone();
    let HostParentAttestation::Platform(PlatformParentAttestation::Windows {
        chrome,
        launcher,
        ..
    }) = &mut attestation
    else {
        panic!("the real browser chain must produce a native attestation");
    };
    assert_eq!(
        chrome.pid,
        std::env::var("CK_IMAGE_TEST_CHROME_PID")
            .unwrap()
            .parse::<u32>()
            .unwrap()
    );
    assert_ne!(launcher.pid, chrome.pid);
    if root.join("stale-generation").exists() {
        chrome.creation_100ns = chrome.creation_100ns.checked_add(1).unwrap();
    }
    write_packet(&pipe, &1);
    write_packet(&pipe, &serde_json::to_string(&attestation).unwrap());
    let (step3, parent, refusal): (Duration, Duration, Option<String>) =
        serde_json::from_slice(&read_packet(&pipe)).unwrap();
    let checks = [step1, step2, step3, parent];
    if let Some(refusal) = refusal {
        fs::write(root.join("refused"), refusal).unwrap();
        assert_budget(checks, step1_limit);
    } else {
        // Repeat only after all four budgeted checks, in the original probe process.
        let label = "step 1 parent same-process repeat";
        let (warm, repeat) = time_parent_check(label, attest);
        if let Err(error) = repeat {
            println!("step 1 parent same-process repeat refused: {error}");
        }
        assert_budget(checks, step1_limit);
        assert_sample_budget(label, warm, CHECK_LIMIT);
        fs::write(root.join("accepted"), b"accepted").unwrap();
    }
}

fn assert_sample_budget(name: &str, elapsed: Duration, limit: Duration) {
    println!("{name}: {elapsed:?} (limit {limit:?})");
    assert!(elapsed <= limit, "{name} took {elapsed:?}");
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn only_the_first_step_one_can_take_one_second() {
        assert_budget(
            [1_000, 500, 499, 1].map(Duration::from_millis),
            FIRST_STEP1_LIMIT,
        );
    }

    #[test]
    #[should_panic(expected = "step 1 parent took")]
    fn cold_step_one_still_has_a_ceiling() {
        assert_budget(
            [1_001, 1, 1, 1].map(Duration::from_millis),
            FIRST_STEP1_LIMIT,
        );
    }

    #[test]
    #[should_panic(expected = "step 1 parent took")]
    fn warm_step_one_keeps_the_regular_ceiling() {
        assert_budget([501, 1, 1, 1].map(Duration::from_millis), CHECK_LIMIT);
    }

    #[test]
    #[should_panic(expected = "step 3 parent took")]
    fn step_three_parent_is_not_granted_the_cold_allowance() {
        assert_budget(
            [1_000, 1, 1, 501].map(Duration::from_millis),
            FIRST_STEP1_LIMIT,
        );
    }

    #[test]
    #[should_panic(expected = "four checks took")]
    fn cold_sequence_keeps_the_two_second_ceiling() {
        assert_budget(
            [1_000, 500, 500, 1].map(Duration::from_millis),
            FIRST_STEP1_LIMIT,
        );
    }
}

fn time_parent_check<T>(label: &str, check: impl FnOnce() -> T) -> (Duration, T) {
    let ((elapsed, result), trace) = trace_image_checks(|| {
        let started = Instant::now();
        let result = check();
        (started.elapsed(), result)
    });
    println!(
        "{label} timing trace (pid {}): {elapsed:?}",
        std::process::id()
    );
    let mut accounted = Duration::ZERO;
    for item in trace {
        match item {
            ImageCheckTrace::Phase {
                name,
                depth,
                elapsed,
                children_elapsed,
            } => {
                if depth == 0 {
                    accounted += elapsed;
                }
                let indent = 2 * (depth + 1);
                if children_elapsed.is_zero() {
                    println!("{:indent$}{name}: {elapsed:?}", "");
                } else {
                    let own = elapsed.saturating_sub(children_elapsed);
                    println!(
                        "{:indent$}{name}: {elapsed:?} ({own:?} outside nested phases)",
                        ""
                    );
                }
            }
            ImageCheckTrace::TrustStatus {
                depth,
                status,
                chain_errors,
            } => {
                println!(
                    "{:indent$}WinVerifyTrust status: {status:#010x}, chain errors: {chain_errors:#010x}",
                    "",
                    indent = 2 * (depth + 1),
                );
            }
        }
    }
    let outside = elapsed.saturating_sub(accounted);
    println!("  accounted by top-level phases: {accounted:?}; outside phases: {outside:?}");
    (elapsed, result)
}

fn native_parent_key() -> windows::VerifyingKey {
    measure_image_check("fixture public key parse", || {
        parse_public_key(NATIVE_PARENT_KEY).unwrap()
    })
}

fn run_server(root: &Path, name: &OsStr) {
    let key = parse_public_key(TEST_PEER_PUBLIC_KEY_HEX).unwrap();
    let handle = create_test_pipe_instance_default_security(name, 4096).unwrap();
    let pipe = OverlappedPipe::new(handle);
    fs::write(root.join("listening"), []).unwrap();
    // The pipe may not have a client yet. Poll only until the probe connects;
    // the first packet is the barrier after its own peer verification.
    let handle = pipe.handle().unwrap();
    wait_for("the fixture pipe client", || {
        cerebellum_windows::named_pipe_client_pid(handle.as_handle()).ok()
    });
    let connected_at = system_time_100ns();
    assert_eq!(read_packet(&pipe), b"1");
    let step3_start = Instant::now();
    let signed_probe = windows::observe_client_peer(handle.as_ref(), connected_at)
        .unwrap()
        .verify_host(&key)
        .unwrap();
    let step3 = step3_start.elapsed();
    let attestation = serde_json::from_slice(&read_packet(&pipe)).unwrap();
    let (parent, refusal) = time_parent_check("step 3 parent separate-process recheck", || {
        signed_probe
            .recheck_parent(&attestation, &native_parent_key())
            .err()
            .map(|error| error.to_string())
    });
    write_packet(
        &pipe,
        &serde_json::to_string(&(step3, parent, refusal)).unwrap(),
    );
    // Keep the server handle alive until the probe consumes the receipt.
    wait_for("the probe result", || {
        (root.join("accepted").exists() || root.join("refused").exists()).then_some(())
    });
}

struct Browser(Running);

impl Drop for Browser {
    fn drop(&mut self) {
        if self.0 .0.try_wait().is_ok_and(|status| status.is_none()) {
            let _ = Command::new("taskkill.exe")
                .args(["/T", "/F", "/PID"])
                .arg(self.0 .0.id().to_string())
                .output();
        }
    }
}

fn start_chrome(scratch: &Scratch) -> Browser {
    try_start_chrome(scratch, TimeoutFollowUp::Observe)
        .unwrap_or_else(|diagnostics| panic!("{diagnostics}"))
        .0
}

enum TimeoutFollowUp {
    Observe,
    ReportOnly,
}

fn try_start_chrome(
    scratch: &Scratch,
    follow_up: TimeoutFollowUp,
) -> Result<(Browser, Duration), String> {
    let image = env_path("CK_IMAGE_TEST_WINDOWS_CHROME");
    let profile = scratch.join("profile");
    let marker = profile.join("DevToolsActivePort");
    let stderr = scratch.join("chrome-stderr");
    let profile_state = || chrome_profile_diagnostic(scratch, &profile, &marker, &stderr);
    let mut command = Command::new(&image);
    command
        .args([
            "--headless",
            "--no-sandbox",
            "--no-first-run",
            "--disable-background-networking",
            "--remote-debugging-port=0",
            "--enable-logging=stderr",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank");
    let stderr_file = fs::File::create(&stderr).map_err(|error| {
        format!(
            "could not capture stderr for {command:?}: {error}\n{}",
            profile_state()
        )
    })?;
    command.stderr(stderr_file);
    let started = Instant::now();
    let child = command.spawn().map_err(|error| {
        format!(
            "could not spawn {command:?} after {:?}: {error}\n{}",
            started.elapsed(),
            profile_state()
        )
    })?;
    let mut browser = Browser(Running(child));
    let pid = browser.0 .0.id();
    let ready = poll_until(Instant::now() + CHROME_START_LIMIT, || {
        match browser.0 .0.try_wait() {
            Ok(None) => marker.exists().then_some(Ok(())),
            Ok(Some(status)) => Some(Err(format!("Chrome exited before readiness: {status}"))),
            Err(error) => Some(Err(format!("could not query Chrome process: {error}"))),
        }
    });
    let readiness_checked_at = Instant::now();
    let elapsed = readiness_checked_at.duration_since(started);
    let timed_out = ready.is_none();
    let reason = match ready {
        Some(Ok(())) => {
            println!(
                "Chrome pid {pid} ready in {elapsed:?}: {marker:?}; {}",
                chrome_startup_environment()
            );
            return Ok((browser, elapsed));
        }
        Some(Err(reason)) => reason,
        None => format!(
            "timed out waiting for Chrome's disposable profile (limit {CHROME_START_LIMIT:?}); Chrome is {}",
            chrome_process_status(browser.0 .0.try_wait())
        ),
    };
    let failure = format!("{reason} (pid {pid}, elapsed {elapsed:?})");
    if timed_out && matches!(follow_up, TimeoutFollowUp::Observe) {
        println!(
            "{failure}\nlaunch command: {command:?}\nChrome children at the readiness deadline: {}\n{}",
            chrome_children(pid),
            profile_state()
        );
        observe_timed_out_chrome(
            &mut browser.0 .0,
            started,
            readiness_checked_at + CHROME_TIMEOUT_OBSERVATION,
            &marker,
            profile_state,
        );
        // Late readiness helps diagnose the timeout but cannot pass the test.
        return Err(failure);
    }
    Err(format!(
        "{failure}\nlaunch command: {command:?}\n{}",
        profile_state()
    ))
}

fn observe_timed_out_chrome(
    chrome: &mut Child,
    started: Instant,
    deadline: Instant,
    marker: &Path,
    profile_state: impl FnOnce() -> String,
) {
    let pid = chrome.id();
    let observed = poll_until(deadline, || {
        let status = chrome.try_wait();
        let marker_present = marker.exists();
        (marker_present || !matches!(status, Ok(None))).then_some((
            started.elapsed(),
            marker_present,
            status,
        ))
    });
    let (elapsed, marker_present, status) =
        observed.unwrap_or_else(|| (started.elapsed(), marker.exists(), chrome.try_wait()));
    let marker_state = if marker_present {
        "DevToolsActivePort first observed"
    } else {
        "DevToolsActivePort not observed"
    };
    println!(
        "Chrome timeout follow-up for pid {pid} at {elapsed:?} from launch: {marker_state}; Chrome is {}\n\
         Chrome children at the end of observation: {}\n{}",
        chrome_process_status(status),
        chrome_children(pid),
        profile_state()
    );
}

fn chrome_process_status(status: std::io::Result<Option<ExitStatus>>) -> String {
    match status {
        Ok(None) => "still running".into(),
        Ok(Some(status)) => format!("exited with {status}"),
        Err(error) => format!("in an unknown state (process query failed: {error})"),
    }
}

fn chrome_children(pid: u32) -> String {
    match process_parents() {
        Ok(parents) => {
            let mut children = parents
                .into_iter()
                .filter_map(|(child, parent)| (parent == pid).then_some(child))
                .collect::<Vec<_>>();
            children.sort_unstable();
            let readings = children
                .into_iter()
                .map(|child| {
                    let image = retain_process_handle_for_image(child)
                        .map_err(|error| format!("{error:?}"))
                        .and_then(|process| {
                            process.image_path().map_err(|error| error.to_string())
                        });
                    (child, image)
                })
                .collect::<Vec<_>>();
            format!("child PID and image path: {readings:?}")
        }
        Err(error) => format!("could not list child processes: {error}"),
    }
}

fn chrome_startup_environment() -> String {
    format!(
        "Chrome version={:?}; TEMP={:?}; TMP={:?}; temp_dir={:?}; LOCALAPPDATA={:?}",
        std::env::var_os("CK_IMAGE_TEST_WINDOWS_CHROME_VERSION"),
        std::env::var_os("TEMP"),
        std::env::var_os("TMP"),
        std::env::temp_dir(),
        std::env::var_os("LOCALAPPDATA"),
    )
}

fn chrome_profile_diagnostic(
    scratch: &Scratch,
    profile: &Path,
    marker: &Path,
    stderr: &Path,
) -> String {
    format!(
        "{}\nexpected marker {marker:?}: {:?}\n{}\n{}\n{}\nChrome stderr ({stderr:?}):\n{}",
        chrome_startup_environment(),
        fs::metadata(marker).map(|data| (data.is_file(), data.len())),
        directory_diagnostic(&scratch.0),
        directory_diagnostic(profile),
        directory_diagnostic(&profile.join("Default")),
        diagnostic(stderr),
    )
}

fn directory_diagnostic(path: &Path) -> String {
    let resolved = fs::canonicalize(path);
    let entries = fs::read_dir(path).map(|entries| {
        entries
            .take(40)
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Vec<_>>()
    });
    format!("directory {path:?} resolves to {resolved:?}; first 40 entries: {entries:?}")
}

#[test]
#[ignore = "diagnostic only; run by the Windows Chrome startup diagnostics step"]
fn chrome_startup_diagnostics() {
    const ATTEMPTS: usize = 20;
    let mut ready_times = Vec::with_capacity(ATTEMPTS);
    for attempt in 1..=ATTEMPTS {
        println!("Chrome startup sample {attempt}/{ATTEMPTS}:");
        let scratch = Scratch::new();
        match try_start_chrome(&scratch, TimeoutFollowUp::ReportOnly) {
            Ok((_browser, elapsed)) => ready_times.push(elapsed),
            Err(diagnostics) => println!("Chrome startup sample {attempt} failed: {diagnostics}"),
        }
    }

    ready_times.sort_unstable();
    let count = ready_times.len();
    println!(
        "Chrome startup summary: {count}/{ATTEMPTS} ready, {} failed",
        ATTEMPTS - count
    );
    if count == 0 {
        println!("Chrome readiness times: min, median, p95 and max unavailable (no ready samples)");
        return;
    }
    let median = (ready_times[(count - 1) / 2] + ready_times[count / 2]) / 2;
    let p95 = ready_times[(95 * count).div_ceil(100) - 1];
    println!(
        "Chrome readiness times (successful starts): min={:?}; median={median:?}; p95={p95:?}; max={:?}",
        ready_times[0],
        ready_times[count - 1]
    );
}

struct Suspended {
    child: Running,
    pid: u32,
}

impl Suspended {
    fn image(root: &Scratch, path: &Path) -> Self {
        // Holding the process before main lets the test inspect an actual
        // mapped image that would immediately exit without browser arguments.
        let report = root.join("suspended-pid");
        let stderr = root.join("suspended-stderr");
        let mut child = Running(
            Command::new(env_path("CK_IMAGE_TEST_WINDOWS_LAUNCHER"))
                .arg("suspend")
                .arg(path)
                .arg(&report)
                .stdin(Stdio::piped())
                .stderr(fs::File::create(&stderr).unwrap())
                .spawn()
                .unwrap(),
        );
        let pid = wait_for("the suspended process", || {
            if let Some(status) = child.0.try_wait().unwrap() {
                panic!(
                    "could not start {path:?}: launcher {status}\nstderr: {}",
                    diagnostic(&stderr)
                );
            }
            fs::read_to_string(&report).ok()?.parse().ok()
        });
        Self { child, pid }
    }
}

impl Drop for Suspended {
    fn drop(&mut self) {
        if let Some(mut input) = self.child.0.stdin.take() {
            let _ = writeln!(input);
        }
        assert!(self.child.wait("suspended image cleanup").success());
    }
}

fn diagnostic(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => format!("could not read {path:?}: {error}"),
    }
}

fn probe_command(
    scratch: &Scratch,
    parent_pid: u32,
    launcher: Option<&Path>,
    probe: &Path,
    entry: &str,
) -> Command {
    let test_args = format!("--exact {CHILD} --ignored --nocapture");
    let probe_stdout = scratch.join("probe-stdout");
    let probe_stderr = scratch.join("probe-stderr");
    let tail = if launcher.is_some() {
        // cmd strips the outer quotes and redirects the probe itself because
        // parent-fixture.exe launches cmd without passing its stdio handles.
        let mut tail = OsString::from("/D /S /C \"\"");
        tail.push(probe);
        tail.push(format!("\" {test_args} > \""));
        tail.push(&probe_stdout);
        tail.push("\" 2> \"");
        tail.push(&probe_stderr);
        tail.push("\"\"");
        tail
    } else {
        test_args.into()
    };
    let mut command = Command::new(env_path("CK_IMAGE_TEST_WINDOWS_LAUNCHER"));
    command
        .arg(parent_pid.to_string())
        .arg(launcher.unwrap_or(probe))
        // Carry cmd's quotes as data until the fixture calls CreateProcessW.
        .env("CK_IMAGE_TEST_WINDOWS_CHILD_TAIL", tail)
        .env("CK_IMAGE_TEST_ROOT", &scratch.0)
        .env("CK_IMAGE_TEST_ENTRY", entry)
        .env("CK_IMAGE_TEST_CHROME_PID", parent_pid.to_string());
    command
}

fn probe_status(scratch: &Scratch, command: &mut Command) -> ExitStatus {
    let launcher_stderr = scratch.join("launcher-stderr");
    let mut child = Running(
        command
            .stderr(fs::File::create(&launcher_stderr).unwrap())
            .spawn()
            .unwrap(),
    );
    let status = child.wait("the probe command");
    print!(
        "Windows probe launcher status: {status}\n{}",
        diagnostic(&launcher_stderr)
    );
    status
}

fn launch_probe(
    scratch: &Scratch,
    parent_pid: u32,
    launcher: Option<&Path>,
    probe: &Path,
    entry: &str,
    overrides: &[(&str, &Path)],
) {
    let status = probe_status(
        scratch,
        probe_command(scratch, parent_pid, launcher, probe, entry).envs(overrides.iter().copied()),
    );
    assert!(
        status.success(),
        "Windows probe launcher ({status}) failed\nprobe stdout: {}\nprobe stderr: {}",
        diagnostic(&scratch.join("probe-stdout")),
        diagnostic(&scratch.join("probe-stderr"))
    );
}

enum ParentCase {
    First,
    StaleGeneration,
    WrongPath,
}

fn run_case(
    parent_pid: u32,
    launcher: Option<&Path>,
    case: ParentCase,
    overrides: &[(&str, &Path)],
) -> Result<(), String> {
    let scratch = Scratch::new();
    let signed_probe = scratch.join("probe.exe");
    let signed_server = scratch.join("server.exe");
    let exe = std::env::current_exe().unwrap();
    sign_copy(&exe, &signed_probe, "host");
    sign_copy(&exe, &signed_server, "cerebellum");
    if matches!(case, ParentCase::StaleGeneration) {
        fs::write(scratch.join("stale-generation"), []).unwrap();
    }
    let mut server = Running(
        Command::new(signed_server)
            .args(["--exact", CHILD, "--ignored", "--nocapture"])
            .env("CK_IMAGE_TEST_ROOT", &scratch.0)
            .env("CK_IMAGE_TEST_ENTRY", "server")
            .spawn()
            .unwrap(),
    );
    wait_for("the fixture pipe", || {
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "fixture server failed to bind"
        );
        scratch.join("listening").exists().then_some(())
    });
    launch_probe(
        &scratch,
        parent_pid,
        launcher,
        &signed_probe,
        if matches!(case, ParentCase::First) {
            FIRST_PROBE
        } else {
            "probe"
        },
        overrides,
    );
    if launcher.is_some() {
        print!("{}", diagnostic(&scratch.join("probe-stdout")));
    }
    if scratch.join("refused").exists() {
        return Err(fs::read_to_string(scratch.join("refused")).unwrap());
    }
    assert_eq!(fs::read(scratch.join("accepted")).unwrap(), b"accepted");
    assert!(server.wait("the verified fixture server").success());
    Ok(())
}

fn wrong_path(result: Result<(), String>) {
    assert_eq!(
        result.unwrap_err(),
        "Windows image verification refused: UnexpectedPath"
    );
}

#[test]
#[ignore = "requires installed Chrome Stable; run by the real-browser CI job"]
fn cmd_launch_preserves_quoted_probe_path_and_redirection() {
    let scratch = Scratch::new();
    let chrome = start_chrome(&scratch);
    let cmd = env_path("CK_IMAGE_TEST_WINDOWS_CMD");
    let probe = scratch.join("probe with spaces.exe");
    fs::copy(std::env::current_exe().unwrap(), &probe).unwrap();
    launch_probe(
        &scratch,
        chrome.0 .0.id(),
        Some(&cmd),
        &probe,
        "cmd-roundtrip",
        &[],
    );
    let stdout = diagnostic(&scratch.join("probe-stdout"));
    let stderr = diagnostic(&scratch.join("probe-stderr"));
    assert!(stdout.contains("fixture probe reached stdout"), "{stdout}");
    assert!(stderr.contains("fixture probe reached stderr"), "{stderr}");
}

#[test]
#[ignore = "requires installed Chrome Stable; run by the real-browser CI job"]
fn chrome_cmd_and_probe_check_native_identity_and_deadlines() {
    let scratch = Scratch::new();
    let chrome = start_chrome(&scratch);
    let cmd = env_path("CK_IMAGE_TEST_WINDOWS_CMD");
    let pid = chrome.0 .0.id();
    run_case(pid, Some(&cmd), ParentCase::First, &[]).expect("Chrome / System32 cmd must pass");
    let error = run_case(pid, Some(&cmd), ParentCase::StaleGeneration, &[]).unwrap_err();
    assert_eq!(
        error,
        "Windows parent attestation does not match observed evidence"
    );
    wrong_path(run_case(pid, None, ParentCase::WrongPath, &[]));

    let fake_root = scratch.join("system-root");
    let fake_system32 = fake_root.join("System32");
    fs::create_dir_all(&fake_system32).unwrap();
    let fake_cmd = fake_system32.join("cmd.exe");
    fs::copy(&cmd, &fake_cmd).unwrap();
    wrong_path(run_case(pid, Some(&fake_cmd), ParentCase::WrongPath, &[]));
    wrong_path(run_case(
        pid,
        Some(&fake_cmd),
        ParentCase::WrongPath,
        &[("SystemRoot", &fake_root)],
    ));
}

fn copy_chrome_application(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let destination = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_chrome_application(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires Chrome Stable files; run by the real-browser CI job"]
fn signed_chrome_copies_fail_the_machine_path_predicate() {
    let scratch = Scratch::new();
    let native = env_path("CK_IMAGE_TEST_WINDOWS_CHROME");
    let system_cmd = env_path("CK_IMAGE_TEST_WINDOWS_CMD");
    let local_root = Scratch::new();
    let local = local_root.join(r"Google\Chrome\Application\chrome.exe");
    // Windows resolves Chrome's side-by-side assemblies when creating the
    // process, even when the new process stays suspended.
    let source = native.parent().unwrap();
    let target = local.parent().unwrap();
    copy_chrome_application(source, target)
        .unwrap_or_else(|error| panic!("copy Chrome from {source:?} to {target:?}: {error}"));
    let image = Suspended::image(&scratch, &local);
    wrong_path(run_case(
        image.pid,
        Some(&system_cmd),
        ParentCase::WrongPath,
        &[("LOCALAPPDATA", &local_root.0)],
    ));
    wrong_path(run_case(
        image.pid,
        Some(&system_cmd),
        ParentCase::WrongPath,
        &[("ProgramFiles", &local_root.0)],
    ));
}
