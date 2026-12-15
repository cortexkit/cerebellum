use super::*;
use cerebellum_windows::spawn::access_probe::{
    open_thread_with_access, thread_description, thread_ids, thread_start_address,
    thread_start_modules, PROCESS_SUSPEND_RESUME, PROCESS_VM_OPERATION, THREAD_GET_CONTEXT,
    THREAD_QUERY_INFORMATION, THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME,
};
use cerebellum_windows::spawn::{
    open_process_with_access, read_command_line_arguments, LaunchEnvironment, PreparedSpawn,
    PROCESS_CREATE_THREAD, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, PROCESS_VM_READ, PROCESS_VM_WRITE,
    THREAD_QUERY_LIMITED_INFORMATION,
};
use cerebellum_windows::{PreparedDevToolsPipe, ProcessHandleError, RetainedProcessHandle};
use std::{
    io,
    num::NonZeroUsize,
    os::windows::io::AsHandle,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

mod member_command_line;
mod production_session;

use member_command_line::{read_member_command_line, CommandLine};

const HELPER: &str = "windows_launch::real_browser_tests::process_security::process_access_helper";
const REQUEST: &str = "process-access-request.json";
const RESPONSE: &str = "process-access-response.json";
const WAIT_MS: u32 = 30_000;
const DAEMON_RIGHTS: u32 =
    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
const WRITE_DAC: u32 = 0x0004_0000;
const CHILD_PROBE_RIGHTS: [(&str, u32); 4] = [
    ("PROCESS_DUP_HANDLE", PROCESS_DUP_HANDLE),
    ("PROCESS_VM_WRITE", PROCESS_VM_WRITE),
    ("PROCESS_VM_READ", PROCESS_VM_READ),
    ("PROCESS_CREATE_THREAD", PROCESS_CREATE_THREAD),
];
// The three THREAD_* access bits have different meanings on a process object:
// PROCESS_VM_READ, PROCESS_CREATE_THREAD and PROCESS_VM_OPERATION, respectively.
const PROCESS_ONLY_RIGHTS: [(&str, u32); 3] = [
    ("PROCESS_VM_OPERATION", PROCESS_VM_OPERATION),
    ("PROCESS_SUSPEND_RESUME", PROCESS_SUSPEND_RESUME),
    ("WRITE_DAC", WRITE_DAC),
];
const THREAD_PROBE_RIGHTS: [(&str, u32); 4] = [
    ("THREAD_SET_CONTEXT", THREAD_SET_CONTEXT),
    ("THREAD_SUSPEND_RESUME", THREAD_SUSPEND_RESUME),
    ("THREAD_GET_CONTEXT", THREAD_GET_CONTEXT),
    ("WRITE_DAC", WRITE_DAC),
];

#[derive(serde::Serialize, serde::Deserialize)]
enum Request {
    Chrome {
        root: u32,
        primary_tid: u32,
        children: Vec<ChildTarget>,
    },
    Production {
        module: PathBuf,
        chrome: PathBuf,
    },
    Sibling {
        pid: u32,
        threads_only: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum ChildKind {
    Renderer,
    NetworkService,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct ChildTarget {
    kind: ChildKind,
    pid: u32,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ChildAccess {
    target: ChildTarget,
    opens: Vec<(String, String)>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct TargetAccess {
    object: String,
    id: u32,
    description: Option<String>,
    start_address: Option<usize>,
    start_module: Option<String>,
    starts_in_production_image: bool,
    opens: Vec<(String, String)>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct ProbeReadings {
    targets: Vec<TargetAccess>,
    children: Vec<ChildAccess>,
    post_close_threads: Option<Vec<TargetAccess>>,
}

type ProbeReply = Result<ProbeReadings, String>;

#[tokio::test]
#[ignore = "requires native installed Chrome; runs in the Windows CI real-browser phase"]
async fn windows_browser_real_restricts_same_user_process_access_and_sandboxes_renderers() {
    assert!(!crate::test_browser::windows_headful_ci());
    let page = FixturePage::new();
    let origin = page.origin();
    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    fixture.allow_page(&origin).await;
    let session = fixture.launch("durable").await;
    let url = format!("{origin}/security-test");
    let navigated = fixture
        .call(
            "navigate",
            json!({
                "url":url, "wait":"settle", "intent":"load the fixture page",
                "severity":{"tier":4,"credential":false,"financial":false},
            }),
        )
        .await;
    assert_ok(&navigated);
    assert_eq!(navigated["url_final"], url);
    let snapshot = read_marker(&mut fixture, "fixture-toggle-off").await;
    marker_line(observed_page_text(&snapshot).1, "fixture-toggle-off");

    let process = fixture
        .trace
        .live_process
        .lock()
        .unwrap()
        .upgrade()
        .unwrap();
    // Keep references to the job members through the access probe, so an
    // exited member's PID cannot be reused for a different process.
    let children = check_job_children(&process);
    let targets = children.as_ref().map_or_else(
        |_| Vec::new(),
        |children| children.iter().map(|(target, _)| *target).collect(),
    );
    let probe = run_medium_helper(Request::Chrome {
        root: process.pid(),
        primary_tid: fixture.trace.root_primary_tid.lock().unwrap().unwrap(),
        children: targets,
    });
    if let Ok(access) = &probe {
        report_targets(&access.targets);
        report_child_access(&access.children);
    }
    let child_check = children.map(drop);
    drop(process);
    fixture.close(&session, 1).await;
    probe.unwrap_or_else(|error| panic!("Chrome process access: {error}"));
    child_check.unwrap_or_else(|error| panic!("renderer sandbox: {error}"));
}

#[cfg(test)]
fn report_targets(targets: &[TargetAccess]) {
    for row in targets {
        eprintln!(
            "same-user {} {} {:?}: {:?}",
            row.object, row.id, row.description, row.opens
        );
    }
}

#[cfg(test)]
fn report_child_access(access: &[ChildAccess]) {
    for row in access {
        eprintln!(
            "same-user Chrome child OpenProcess: {:?} PID {}: {:?}",
            row.target.kind, row.target.pid, row.opens
        );
    }
    if !access
        .iter()
        .any(|row| row.target.kind == ChildKind::NetworkService)
    {
        eprintln!("same-user Chrome child OpenProcess: network service not observed as a separate job member");
    }
}

#[cfg(test)]
fn check_job_children(
    process: &DevToolsProcess,
) -> Result<Vec<(ChildTarget, RetainedProcessHandle)>, String> {
    let pids = process
        .job_process_ids()
        .map_err(|error| error.to_string())?;
    let mut readings = Vec::new();
    let mut children = Vec::new();
    for &pid in &pids {
        let member = match process.retain_job_member(pid) {
            Ok(member) => member,
            Err(error) => {
                // Job membership is a snapshot. Ignore only a PID no longer in it.
                if !process
                    .job_process_ids()
                    .map_err(|error| error.to_string())?
                    .contains(&pid)
                {
                    continue;
                }
                return Err(format!(
                    "could not retain live job member {pid}: {error}; job PIDs {pids:?}"
                ));
            }
        };
        let reading = read_member_command_line(
            || member.command_line_utf16(),
            || member.image_path(),
            || member.exit_signaled(),
            || std::thread::sleep(Duration::from_millis(20)),
        )
        .map_err(|error| {
            format!("command line for job member {pid}: {error}; job PIDs {pids:?}")
        })?;
        let (line, recovered) = match reading {
            CommandLine::Read(line) => (line, None),
            CommandLine::Recovered(line, evidence) => (line, Some(evidence)),
            CommandLine::Exited(evidence) => {
                eprintln!("renderer sandbox: job member {pid} exited; {evidence}");
                continue;
            }
        };
        let args = read_command_line_arguments(&line).map_err(|error| error.to_string())?;
        if let Some(evidence) = recovered {
            let process_type = args
                .iter()
                .find_map(|arg| arg.to_str()?.strip_prefix("--type="));
            eprintln!("renderer sandbox: command line recovered for job member {pid}; type {process_type:?}; {evidence}");
        }
        if args.iter().any(|arg| arg == "--type=renderer") {
            let (rid, _) = member
                .token_integrity_and_administrators()
                .map_err(|error| format!("integrity for renderer {pid}: {error}"))?;
            readings.push((pid, rid));
            children.push((
                ChildTarget {
                    kind: ChildKind::Renderer,
                    pid,
                },
                member,
            ));
        } else if args.iter().any(|arg| arg == "--type=utility")
            && args
                .iter()
                .any(|arg| arg == "--utility-sub-type=network.mojom.NetworkService")
        {
            children.push((
                ChildTarget {
                    kind: ChildKind::NetworkService,
                    pid,
                },
                member,
            ));
        }
    }
    if readings.is_empty() || readings.iter().any(|&(_, rid)| rid > 0x1000) {
        return Err(format!("expected one or more renderers, all low or untrusted; (PID, RID) {readings:?}; job PIDs {pids:?}"));
    }
    Ok(children)
}

#[test]
#[ignore = "requires the native production binary built by Windows CI"]
fn windows_browser_real_production_entry_restricts_dup_handle() {
    let exe = std::env::var_os("CK_WINDOWS_CEREBELLUM_FIXTURE")
        .expect("CI must supply the built production ck-cerebellum");
    let chrome = std::env::var_os("CK_WINDOWS_BROWSER_CHROME")
        .expect("CI must supply installed Chrome for the production snapshot");
    let readings = run_medium_helper(Request::Production {
        module: exe.into(),
        chrome: chrome.into(),
    })
    .unwrap();
    report_targets(&readings.targets);
    let post_close = readings
        .post_close_threads
        .expect("required post-close thread snapshot");
    report_post_close_threads(&post_close);
    // The fixture withholds the HELLO reply while the entry thread and Tokio
    // workers are already live but the browser service hasn't started yet.
    for description in ["main", "tokio-rt-worker"] {
        assert!(
            readings
                .targets
                .iter()
                .any(|target| target.description.as_deref() == Some(description)),
            "no cerebellum {description} thread in the production HELLO snapshot"
        );
    }
    for (phase, threads) in [
        ("HELLO", readings.targets.as_slice()),
        ("after close", &post_close),
    ] {
        let failures = production_thread_access_failures(threads);
        assert!(failures.is_empty(), "{phase}: {}", failures.join("; "));
    }
}

#[cfg(test)]
fn report_post_close_threads(threads: &[TargetAccess]) {
    let open = threads
        .iter()
        .filter(|thread| any_right_opened(&thread.opens))
        .count();
    eprintln!(
        "same-user cerebellum after Chrome close: {open} of {} threads opened for at least one of the four rights (threads outside the covered set are advisory)",
        threads.len()
    );
    for row in threads.iter().filter(|row| {
        row.opens
            .iter()
            .any(|(_, reading)| reading != "AccessDenied")
    }) {
        eprintln!(
            "same-user {} {} start_module={:?} description={:?}: {:?}",
            row.object, row.id, row.start_module, row.description, row.opens
        );
    }
}

fn any_right_opened(opens: &[(String, String)]) -> bool {
    opens.iter().any(|(_, reading)| reading == "opened")
}

fn is_named_production_thread(description: Option<&str>) -> bool {
    matches!(description, Some("main" | "tokio-rt-worker"))
}

fn production_thread_access_failures(targets: &[TargetAccess]) -> Vec<String> {
    let mut covered = targets
        .iter()
        .filter(|target| {
            is_named_production_thread(target.description.as_deref())
                || target.starts_in_production_image
        })
        .peekable();
    if covered.peek().is_none() {
        return vec!["no covered cerebellum threads in the production snapshot".into()];
    }
    covered
        .flat_map(|target| {
            target.opens.iter().filter_map(move |(name, reading)| {
                let failure = match reading.as_str() {
                    "AccessDenied" => return None,
                    "opened" => "unexpectedly granted access".into(),
                    error => format!("access observation failed: {error}"),
                };
                Some(format!(
                    "OpenThread({}, {name}) for {:?} in {:?}: {failure}",
                    target.id, target.description, target.start_module
                ))
            })
        })
        .collect()
}

#[test]
fn post_close_requires_denials_for_named_and_production_image_threads() {
    let binary = Path::new(r"\\?\C:\fixture\ck-cerebellum.exe");
    let threads = [
        (1, Some("main"), None, "AccessDenied"),
        (
            2,
            Some("tokio-rt-worker"),
            Some(r"C:\Windows\System32\ntdll.dll"),
            "The parameter is incorrect. (os error 87)",
        ),
        (3, None, Some(r"c:\fixture\CK-CEREBELLUM.EXE"), "opened"),
        (4, None, Some(r"C:\another\ck-cerebellum.exe"), "opened"),
    ]
    .map(|(id, description, image, write_dac)| TargetAccess {
        object: "cerebellum OpenThread".into(),
        id,
        description: description.map(str::to_owned),
        start_address: None,
        start_module: image.map(str::to_owned),
        starts_in_production_image: image.is_some_and(|image| same_production_image(image, binary)),
        opens: THREAD_PROBE_RIGHTS
            .into_iter()
            .map(|(name, _)| {
                (
                    name.into(),
                    if name == "WRITE_DAC" {
                        write_dac
                    } else {
                        "AccessDenied"
                    }
                    .into(),
                )
            })
            .collect(),
    });
    let failures = production_thread_access_failures(&threads);
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert!(failures[0].starts_with("OpenThread(2, WRITE_DAC)"));
    assert!(failures[0]
        .ends_with("access observation failed: The parameter is incorrect. (os error 87)"));
    assert!(failures[1].starts_with("OpenThread(3, WRITE_DAC)"));
    assert!(failures[1].ends_with("unexpectedly granted access"));
}

#[test]
fn post_close_requires_a_covered_production_thread() {
    let advisory = TargetAccess {
        object: "cerebellum OpenThread".into(),
        id: 1,
        description: None,
        start_address: None,
        start_module: None,
        starts_in_production_image: false,
        opens: THREAD_PROBE_RIGHTS
            .into_iter()
            .map(|(name, _)| (name.into(), "AccessDenied".into()))
            .collect(),
    };
    assert_eq!(
        production_thread_access_failures(&[advisory]),
        ["no covered cerebellum threads in the production snapshot"]
    );
}

fn run_medium_helper(request: Request) -> ProbeReply {
    let wait = if matches!(request, Request::Production { .. }) {
        120_000
    } else {
        WAIT_MS
    };
    let home = TestHome::new();
    fs::write(home.0.join(REQUEST), serde_json::to_vec(&request).unwrap()).unwrap();
    let binary = cortexkit_test_support::ckdev_binary(std::env::current_exe().unwrap());
    let binary = fs::canonicalize(binary).unwrap();
    let image = cerebellum_windows::identity::checked_path_forms(binary.as_os_str()).unwrap();
    let directory = cerebellum_windows::identity::checked_path_forms(home.0.as_os_str()).unwrap();
    let pipe = PreparedDevToolsPipe::new().unwrap();
    // The launcher needs a pipe pair; libtest treats the switches after `--`
    // as extra nonmatching filters, not as options. Only HELPER runs.
    let mut args = helper_args();
    args.extend([
        "--".into(),
        "--remote-debugging-pipe".into(),
        pipe.handle_argument(),
    ]);
    let env = LaunchEnvironment::from_source(std::env::vars_os()).unwrap();
    let prepared = PreparedSpawn::new(
        Path::new(image.spawn()),
        &args,
        Path::new(directory.spawn()),
        env,
    )
    .unwrap();
    let (mut helper, _, _) = prepared.spawn(pipe, NonZeroUsize::MIN).unwrap();
    assert_eq!(
        helper.token_integrity_and_administrators().unwrap(),
        (0x2000, false)
    );
    assert_eq!(
        helper.process().token_user_sid().unwrap(),
        cerebellum_windows::current_process_token_user_sid().unwrap()
    );
    helper.resume().unwrap();
    if helper.wait(wait).unwrap() != Some(0) {
        return Err("the medium-integrity helper did not exit successfully".into());
    }
    read_response(&home.0)
}

fn helper_args() -> Vec<OsString> {
    ["--exact", HELPER, "--ignored"].map(OsString::from).into()
}

#[test]
#[ignore = "private child of the Windows process access proof"]
fn process_access_helper() {
    let home = std::env::current_dir().unwrap();
    let Ok(bytes) = fs::read(home.join(REQUEST)) else {
        return;
    };
    let reply = match serde_json::from_slice::<Request>(&bytes).unwrap() {
        Request::Chrome {
            root,
            primary_tid,
            children,
        } => check_target_access(root, Some(primary_tid)).map(|targets| ProbeReadings {
            targets,
            children: children.into_iter().map(observe_child_access).collect(),
            ..ProbeReadings::default()
        }),
        Request::Production { module, chrome } => {
            check_production(&home, module, &chrome).map_err(|error| error.to_string())
        }
        Request::Sibling { pid, threads_only } => if threads_only {
            check_threads(pid, None, true)
        } else {
            check_target_access(pid, None)
        }
        .map(|targets| ProbeReadings {
            targets,
            ..ProbeReadings::default()
        }),
    };
    fs::write(home.join(RESPONSE), serde_json::to_vec(&reply).unwrap()).unwrap();
}

fn check_process_access(pid: u32, object: &str) -> Result<TargetAccess, String> {
    for (name, mask) in [
        ("SYNCHRONIZE", PROCESS_SYNCHRONIZE),
        ("daemon rights", DAEMON_RIGHTS),
    ] {
        let opened = open_process_with_access(pid, mask)
            .map_err(|error| format!("OpenProcess({name}) for {pid}: {error:?}"))?;
        if !matches!(opened.exit_signaled(), Ok(false)) {
            return Err(format!(
                "expected a live target when opening {pid} with {name}"
            ));
        }
    }
    open_process_with_access(pid, PROCESS_TERMINATE)
        .map_err(|error| format!("OpenProcess(PROCESS_TERMINATE) for {pid}: {error:?}"))?;
    let mut failures = Vec::new();
    let mut opens = Vec::new();
    for (name, mask) in CHILD_PROBE_RIGHTS.into_iter().chain(PROCESS_ONLY_RIGHTS) {
        match open_process_with_access(pid, mask) {
            Err(ProcessHandleError::AccessDenied) => {
                opens.push((name.into(), "AccessDenied".into()));
            }
            other => failures.push(format!(
                "OpenProcess({name}) for {pid}: expected access denied, got {other:?}"
            )),
        }
    }
    if failures.is_empty() {
        opens.push(("daemon rights".into(), "opened".into()));
        Ok(TargetAccess {
            object: object.into(),
            id: pid,
            description: None,
            start_address: None,
            start_module: None,
            starts_in_production_image: false,
            opens,
        })
    } else {
        Err(failures.join("; "))
    }
}

fn check_target_access(pid: u32, primary_tid: Option<u32>) -> Result<Vec<TargetAccess>, String> {
    let process_label = if primary_tid.is_some() {
        "Chrome root OpenProcess"
    } else {
        "cerebellum OpenProcess"
    };
    let mut rows = vec![check_process_access(pid, process_label)?];
    rows.extend(check_threads(pid, primary_tid, false)?);
    Ok(rows)
}

fn check_threads(
    pid: u32,
    primary_tid: Option<u32>,
    after_close: bool,
) -> Result<Vec<TargetAccess>, String> {
    let chrome = primary_tid.is_some();
    let tids =
        thread_ids(pid).map_err(|error| format!("thread snapshot for PID {pid}: {error}"))?;
    let minimum = if after_close { 1 } else { 2 };
    if tids.len() < minimum || primary_tid.is_some_and(|tid| !tids.contains(&tid)) {
        return Err(format!(
            "expected live threads for PID {pid} (primary {primary_tid:?}): {tids:?}"
        ));
    }
    let mut rows = Vec::with_capacity(tids.len());
    for tid in tids {
        let primary = Some(tid) == primary_tid;
        let query = open_thread_with_access(tid, THREAD_QUERY_LIMITED_INFORMATION);
        if primary && query.is_err() {
            return Err(format!(
                "Chrome primary OpenThread({tid}, THREAD_QUERY_LIMITED_INFORMATION): {query:?}"
            ));
        }
        let object = match (chrome, primary) {
            (true, true) => "Chrome primary OpenThread",
            (true, false) => "Chrome later root OpenThread",
            (false, _) => "cerebellum OpenThread",
        };
        let mut opens = Vec::new();
        for (name, mask) in THREAD_PROBE_RIGHTS {
            let result = open_thread_with_access(tid, mask);
            let reading = match &result {
                Ok(_) => "opened".into(),
                Err(error) if error.raw_os_error() == Some(5) => "AccessDenied".into(),
                Err(error) => error.to_string(),
            };
            if primary && reading != "AccessDenied" {
                return Err(format!(
                    "{object}({tid}, {name}): expected access denied, got {reading}"
                ));
            }
            opens.push((name.into(), reading));
        }
        let description = query
            .ok()
            .and_then(|handle| thread_description(&handle).ok());
        // All-denied rows already meet the invariant. For a different result,
        // resolve an unnamed thread's start image before treating it as advisory.
        let (description, start_address) = if after_close
            && !is_named_production_thread(description.as_deref())
            && opens.iter().any(|(_, reading)| reading != "AccessDenied")
        {
            let query = open_thread_with_access(tid, THREAD_QUERY_INFORMATION)
                .map_err(|error| {
                    format!("OpenThread({tid}, THREAD_QUERY_INFORMATION) failed while locating a thread with readings {opens:?}: {error}")
                })?;
            let start = thread_start_address(&query, pid)
                .map_err(|error| format!("start address of thread {tid}: {error}"))?;
            let description = thread_description(&query)
                .map_err(|error| format!("description of thread {tid}: {error}"))?;
            (Some(description), Some(start))
        } else {
            (description, None)
        };
        rows.push(TargetAccess {
            object: object.into(),
            id: tid,
            description,
            start_address,
            start_module: None,
            starts_in_production_image: false,
            opens,
        });
    }
    Ok(rows)
}

fn observe_child_access(target: ChildTarget) -> ChildAccess {
    let opens = [
        ("SYNCHRONIZE", PROCESS_SYNCHRONIZE),
        (
            "PROCESS_QUERY_LIMITED_INFORMATION",
            PROCESS_QUERY_LIMITED_INFORMATION,
        ),
        ("PROCESS_TERMINATE", PROCESS_TERMINATE),
        ("daemon rights", DAEMON_RIGHTS),
    ]
    .into_iter()
    .chain(CHILD_PROBE_RIGHTS)
    .map(|(name, mask)| {
        let result = match open_process_with_access(target.pid, mask) {
            Ok(handle) if mask == PROCESS_SYNCHRONIZE => {
                format!("opened; exit signaled: {:?}", handle.exit_signaled())
            }
            Ok(_) => "opened".into(),
            Err(error) => format!("{error:?}"),
        };
        (name.to_owned(), result)
    })
    .collect();
    ChildAccess { target, opens }
}

fn read_response(home: &Path) -> ProbeReply {
    let bytes =
        fs::read(home.join(RESPONSE)).map_err(|error| format!("no helper response: {error}"))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid helper response: {error}"))?
}

fn check_production(home: &Path, exe: PathBuf, chrome: &Path) -> io::Result<ProbeReadings> {
    use subc_os::registration_channel::{RegistrationPipe, DAEMON_PID_ENV, REGISTRATION_PIPE_ENV};
    use subc_transport::{connection_file, ConnectionInfo, Endpoint};

    let pipe = RegistrationPipe::new()?;
    let connection_path = home.join("connection.json");
    let connection = ConnectionInfo {
        schema: connection_file::SCHEMA_VERSION,
        wire_version: None,
        endpoints: vec![Endpoint {
            host: "127.0.0.1".into(),
            port: 1,
        }],
        key: connection_file::generate_key().map_err(io::Error::other)?,
        daemon_id: connection_file::generate_daemon_id().map_err(io::Error::other)?,
        pid: std::process::id(),
        daemon_ver: "process-access-fixture".into(),
    };
    connection_file::write_atomic(&connection_path, &connection).map_err(io::Error::other)?;
    let binary = stage_production_binary(exe)?;
    let production_image = fs::canonicalize(&binary)?;
    let stderr = home.join("module-stderr.txt");
    let mut command = Command::new(&binary);
    command
        .env(REGISTRATION_PIPE_ENV, pipe.name())
        .env(DAEMON_PID_ENV, std::process::id().to_string())
        .env("XDG_DATA_HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .arg("--subc")
        .arg(&connection_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&stderr)?);
    let mut module = ReapChild(cerebellum_windows::spawn::spawn_command(&mut command)?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut registration = {
        let _entered = runtime.enter();
        pipe.accept_tokio_pipe_server(module.0.id(), Instant::now() + Duration::from_secs(15))
            .map_err(|error| module_fixture_error(&mut module.0, &stderr, error))?
    };
    let hello_corr = runtime
        .block_on(async {
            let deadline = Duration::from_secs(5);
            subc_transport::authenticate_server(
                &mut registration,
                &connection.key,
                &connection.daemon_id,
                &connection.daemon_ver,
                deadline,
            )
            .await
            .map_err(io::Error::other)?;
            let hello =
                tokio::time::timeout(deadline, subc_transport::read_frame(&mut registration))
                    .await
                    .map_err(io::Error::other)?
                    .map_err(io::Error::other)?;
            hello
                .filter(|frame| frame.header.ty == FrameType::Hello)
                .map(|frame| frame.header.corr)
                .ok_or_else(|| {
                    io::Error::other("expected production module HELLO before the access probe")
                })
        })
        .map_err(|error| module_fixture_error(&mut module.0, &stderr, error))?;
    // Keep the authenticated pipe open without replying to HELLO. The module
    // waits for our reply before it can start the browser service.

    let mut readings = sibling_probe(home.join("sibling-at-hello"), module.0.id(), false)
        .map_err(|error| module_fixture_error(&mut module.0, &stderr, error))?;
    runtime
        .block_on(production_session::launch_and_close(
            &mut registration,
            hello_corr,
            chrome,
        ))
        .map_err(|error| module_fixture_error(&mut module.0, &stderr, error))?;
    let mut threads = sibling_probe(home.join("sibling-after-close"), module.0.id(), true)
        .map_err(|error| module_fixture_error(&mut module.0, &stderr, error))?
        .targets;
    let located: Vec<_> = threads
        .iter_mut()
        .filter_map(|row| row.start_address.take().map(|address| (address, row)))
        .collect();
    let addresses: Vec<_> = located.iter().map(|(address, _)| *address).collect();
    // The sibling still probes fresh opens without this handle. Resolve the
    // addresses here on the handle we already owned before the module hardened.
    let images = thread_start_modules(module.0.as_handle(), &addresses)
        .map_err(|error| module_fixture_error(&mut module.0, &stderr, error))?;
    for ((_, row), image) in located.into_iter().zip(images) {
        row.starts_in_production_image = image
            .as_deref()
            .is_some_and(|image| same_production_image(image, &production_image));
        row.start_module = image;
    }
    readings.post_close_threads = Some(threads);
    if module.0.try_wait()?.is_some() {
        return Err(module_fixture_error(
            &mut module.0,
            &stderr,
            "module exited before the fixture closed registration",
        ));
    }
    drop(registration);
    Ok(readings)
}

fn same_production_image(image: &str, binary: &Path) -> bool {
    // PSAPI can return a DOS path where canonicalize used the extended prefix.
    let binary = binary.to_string_lossy();
    image
        .strip_prefix(r"\\?\")
        .unwrap_or(image)
        .eq_ignore_ascii_case(binary.strip_prefix(r"\\?\").unwrap_or(&binary))
}

fn sibling_probe(sibling_home: PathBuf, pid: u32, threads_only: bool) -> io::Result<ProbeReadings> {
    fs::create_dir(&sibling_home)?;
    fs::write(
        sibling_home.join(REQUEST),
        serde_json::to_vec(&Request::Sibling { pid, threads_only })?,
    )?;
    // This helper already runs from a relocated test executable.
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(helper_args())
        .current_dir(&sibling_home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut sibling = ReapChild(cerebellum_windows::spawn::spawn_command(&mut command)?);
    // On timeout the outer test drops the Windows job, which terminates the
    // helper, the production module and the sibling probe.
    let status = sibling.0.wait()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "sibling access probe exited: {status}"
        )));
    }
    read_response(&sibling_home).map_err(io::Error::other)
}

fn module_fixture_error(
    module: &mut Child,
    stderr: &Path,
    error: impl std::fmt::Display,
) -> io::Error {
    io::Error::other(format!(
        "{error}; module exit: {:?}; module stderr: {}",
        module.try_wait(),
        fs::read_to_string(stderr).unwrap_or_default()
    ))
}

fn stage_production_binary(exe: PathBuf) -> io::Result<PathBuf> {
    if !exe.is_absolute() || exe.file_name() != Some(OsStr::new("ck-cerebellum.exe")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected the CI-built ck-cerebellum.exe",
        ));
    }
    Ok(cortexkit_test_support::ckdev_binary(exe))
}

struct ReapChild(Child);

impl Drop for ReapChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
