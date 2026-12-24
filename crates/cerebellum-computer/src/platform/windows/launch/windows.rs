#[cfg(all(feature = "desk-probe", debug_assertions))]
use super::super::identity::trace_image_stamp;
use super::super::{
    app_state::windows::{eligible_state, is_default_desktop},
    identity::{
        frame_proof, frame_target_pid, retained_identity, retained_launch_identity, LiveIdentity,
        Principal, IDENTITY_BOUND,
    },
};
use super::inventory::{Fresh, LaunchInventory};
use super::reap::ReapQueue;
use super::script_host;
use crate::app_state::source::{
    DaemonCreate, DaemonCreated, InstalledApp, OpenAppBounds, OpenAppError, OpenedApp,
    WindowsLaunchGate, WindowsResumeFailure,
};
use crate::app_state::suspended_launch::{
    verify_child, ExitCleanup, SuspendedChild, SuspendedLaunch,
};
use crate::platform::ProcessGrant;
use cerebellum_windows::{
    current_process_in_job, desk_note, desk_step, desktop_window_numbers, file_identity,
    process_parents, retain_image_process, suspended_process, window_identity_facts,
    ImageMappingReading, RetainedProcessHandle, SuspendedProcess,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ELEVATION_REQUIRED: i32 = 740;
const HRESULT_ELEVATION_REQUIRED: i32 = 0x8007_02e4_u32 as i32;
const POLL: Duration = Duration::from_millis(40);

fn launch_error(error: std::io::Error) -> OpenAppError {
    match error.raw_os_error() {
        Some(ELEVATION_REQUIRED | HRESULT_ELEVATION_REQUIRED) => OpenAppError::ElevationRequired,
        _ => OpenAppError::Failed,
    }
}

pub(super) fn may_start() -> bool {
    if !is_default_desktop() {
        desk_note!("launch.pre_create", "default desktop guard refused");
        return false;
    }
    match cerebellum_windows::current_process_token_facts() {
        Some(token) if !token.elevated && token.integrity_rid == 0x2000 => true,
        Some(_token) => {
            desk_note!(
                "launch.pre_create",
                "caller token guard refused: elevated={} integrity_rid={:#x}",
                _token.elevated,
                _token.integrity_rid
            );
            false
        }
        None => {
            desk_note!("launch.pre_create", "caller token facts unavailable");
            false
        }
    }
}

pub(super) fn may_target(process: &RetainedProcessHandle) -> bool {
    process
        .token_facts()
        .is_some_and(|token| !token.elevated && token.integrity_rid <= 0x2000)
}

fn dispatch<T>(
    principal: &Principal,
    start_classic: impl FnOnce() -> Result<T, OpenAppError>,
) -> Result<T, OpenAppError> {
    if !matches!(principal, Principal::Signed { .. }) {
        desk_note!(
            "launch.pre_create",
            "classic target principal is not signed"
        );
        return Err(OpenAppError::Failed);
    }
    start_classic()
}

fn start_shortcut(
    fresh: &Fresh,
    end: Instant,
    gate: &dyn WindowsLaunchGate,
    reap: &ReapQueue,
) -> Result<RetainedProcessHandle, OpenAppError> {
    if !may_start() {
        desk_note!("launch.pre_create", "start_shortcut caller guard refused");
        return Err(OpenAppError::Failed);
    }
    if Instant::now() >= end {
        desk_note!("launch.pre_create", "process deadline before creation");
        return Err(OpenAppError::TimedOut);
    }
    let expected = desk_step!(
        "launch.pre_create.file_identity",
        file_identity(fresh.file.read_only_handle())
    )
    .map_err(launch_error)?;
    if !matches!(current_process_in_job(), Ok(true)) {
        desk_note!(
            "launch.pre_create",
            "launcher has no confirmed job membership"
        );
        return Err(OpenAppError::Failed);
    }
    let reap = reap.reserve().ok_or(OpenAppError::PendingReap)?;
    let mut launch = SuspendedLaunch::begin(gate, |child| reap.retain(child))?;
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    trace_image_stamp("launch.image_before_create", &fresh.file);
    suspended_process(&fresh.final_path, &mut launch.child).map_err(launch_error)?;
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    trace_image_stamp("launch.image_after_create", &fresh.file);
    // Trace individual checks instead of nesting a trace around the owner:
    // a failing trace must be able to unwind to the child's cleanup.
    launch.finish(
        |child| {
            let matches_image = matches!(child.process().image_mapping(&fresh.file), Ok(ImageMappingReading::SameFile(actual)) if actual == expected);
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            let matches_image = matches_image & !super::desk_probe::observe(child.process());
            matches_image
        },
        |child| verify_suspended(child, end),
    )
}

fn verify_suspended(child: &SuspendedProcess, end: Instant) -> Result<(), OpenAppError> {
    // Windows puts a directly created child in the module's job by default.
    // Check membership before resuming so an uncontained child cannot run.
    verify_child(
        desk_step!("launch.post_create.in_job", child.process().in_job()),
        || {
            let allowed = may_target(child.process());
            if !allowed {
                desk_note!("launch.post_create", "child token guard refused");
            }
            allowed
        },
        || Instant::now() >= end,
    )
}

impl SuspendedChild for SuspendedProcess {
    type Process = RetainedProcessHandle;

    fn resume(&mut self) -> Result<Self::Process, WindowsResumeFailure> {
        // Call the native resume immediately after launch admission.
        self.resume().map_err(|previous| match previous {
            0 => WindowsResumeFailure::AlreadyRunnable,
            _ => WindowsResumeFailure::NotResumed,
        })
    }
}

impl ExitCleanup for SuspendedProcess {
    fn terminate(&self) -> std::io::Result<()> {
        // Cleanup can run during unwind, so it must not enter the trace or probe.
        #[cfg(all(test, feature = "desk-probe", debug_assertions))]
        tests::CLEANUP_PID.set(Some(self.process().pid()));
        self.process().terminate()
    }

    fn wait_for_exit(&mut self, timeout_ms: u32) -> std::io::Result<bool> {
        #[cfg(all(test, feature = "desk-probe", debug_assertions))]
        let pid = self.process().pid();
        let result = self.wait_for_exit(timeout_ms);
        #[cfg(all(test, feature = "desk-probe", debug_assertions))]
        tests::CLEANUP_WAIT.set(Some((pid, timeout_ms, matches!(result, Ok(true)))));
        result
    }
}

pub(in crate::platform::windows) enum Launch<'a> {
    InJob(&'a dyn WindowsLaunchGate),
    Daemon(DaemonCreate<'a>),
}

pub(in crate::platform::windows) fn open(
    inventory: &LaunchInventory,
    app: &InstalledApp,
    bounds: OpenAppBounds,
    app_blocked: fn(&LiveIdentity) -> bool,
    launch: Launch<'_>,
) -> Result<OpenedApp, OpenAppError> {
    let began = Instant::now();
    let ready = began + bounds.ready_timeout;
    let process_end = ready.min(began + bounds.process_timeout);
    if !may_start() {
        desk_note!("launch.pre_create", "open caller guard refused");
        return Err(OpenAppError::Failed);
    }
    if bounds.activates {
        desk_note!("launch.pre_create", "requested activation is not admitted");
        return Err(OpenAppError::Failed);
    }
    let fresh = desk_step!(
        "launch.pre_create.fresh_inventory",
        inventory
            .fresh(app.clone(), process_end.min(began + IDENTITY_BOUND))
            .ok_or(OpenAppError::Failed)
    )?;
    let previous: HashSet<_> = desk_step!(
        "launch.pre_create.desktop_window_numbers",
        desktop_window_numbers()
    )
    .map_err(launch_error)?
    .into_iter()
    .collect();
    let launched = dispatch(&fresh.principal, || match launch {
        Launch::InJob(gate) => start_shortcut(&fresh, process_end, gate, &inventory.reap),
        Launch::Daemon(create) => {
            if !may_start() {
                return Err(OpenAppError::Failed);
            }
            let reap = inventory.reap.reserve().ok_or(OpenAppError::PendingReap)?;
            let DaemonCreated {
                app,
                sent,
                cleanup,
                gate,
                deadline,
            } = create(&fresh.final_path, process_end)?;
            let bound = super::daemon::bind(app, sent, reap, cleanup)?;
            bound.check_policy_and_resume(&fresh, deadline, &*gate)
        }
    })
    .inspect_err(|_error| desk_note!("launch.refused", "{_error:?}"))?;
    let started = Instant::now();
    let launched = Arc::new(launched);
    let end = ready.min(started + bounds.window_timeout);
    let mut opened = OpenedApp {
        pid: launched.pid(),
        already_running: false,
        has_window: false,
        frontmost: false,
        process_started_ms: (started - began).as_millis() as u64,
        first_window_ms: None,
        windows_process_generation: None,
    };
    while Instant::now() < end && is_default_desktop() {
        if let Some((pid, number, generation)) =
            launched_window(&fresh, &launched, &previous, app_blocked, end)
        {
            opened.pid = pid;
            opened.has_window = true;
            opened.frontmost = super::foreground_window() == Some(number);
            opened.first_window_ms = Some(began.elapsed().as_millis() as u64);
            opened.windows_process_generation = Some(generation);
            return Ok(opened);
        }
        std::thread::sleep(POLL.min(end.saturating_duration_since(Instant::now())));
    }
    Ok(opened)
}

fn launched_window(
    fresh: &Fresh,
    launched: &Arc<RetainedProcessHandle>,
    previous: &HashSet<u32>,
    app_blocked: fn(&LiveIdentity) -> bool,
    end: Instant,
) -> Option<(u32, u32, u64)> {
    let mut parents = None;
    for number in desktop_window_numbers().ok()? {
        if Instant::now() >= end {
            break;
        }
        let observed = (|| {
            let facts = window_identity_facts(number).ok()?;
            eligible_state(&facts).ok()??;
            let pid = frame_target_pid(&facts, end).ok()?;
            // A Win32 stub's exit alone is not proof of a handoff to an existing window.
            if previous.contains(&number) {
                return None;
            }
            let root = pid == launched.pid();
            let owner = if root {
                Arc::clone(launched)
            } else {
                let owner = retain_image_process(pid).ok()?;
                if parents.is_none() {
                    parents = Some(process_parents().ok()?.into_iter().collect());
                }
                if !descendant(&owner, launched, parents.as_ref()?) {
                    return None;
                }
                Arc::new(owner)
            };
            if !may_target(&owner) {
                return None;
            }
            let proof = frame_proof(&owner, pid, number, end).ok()??;
            let identity_end = end.min(Instant::now() + IDENTITY_BOUND);
            let (owner, identity) = if root {
                let identity = retained_launch_identity(Arc::clone(&owner), identity_end).ok()?;
                (owner, identity)
            } else {
                // This is the only Arc for a newly opened descendant.
                let (owner, identity) =
                    retained_identity(Arc::into_inner(owner)?, identity_end).ok()?;
                (Arc::new(owner), identity)
            };
            if identity.principal != fresh.principal
                || app_blocked(&identity)
                || Instant::now() >= end
            {
                return None;
            }
            let now = window_identity_facts(number).ok()?;
            eligible_state(&now).ok()??;
            (is_default_desktop()
                && may_target(&owner)
                && frame_proof(&owner, pid, number, end).ok()?? == proof)
                .then_some((pid, number, identity.generation))
        })();
        if observed.is_some() {
            return observed;
        }
    }
    None
}

fn descendant(
    owner: &RetainedProcessHandle,
    root: &RetainedProcessHandle,
    parents: &HashMap<u32, u32>,
) -> bool {
    let Ok((root_start, root_exit)) = root.lifetime_ticks() else {
        return false;
    };
    let Ok((mut start, _)) = owner.lifetime_ticks() else {
        return false;
    };
    let mut pid = owner.pid();
    if pid == root.pid() {
        return start == root_start;
    }
    let mut seen = HashSet::new();
    while seen.insert(pid) {
        let Some(&parent) = parents.get(&pid) else {
            break;
        };
        if parent == root.pid() {
            return lived_before(root_start, root_exit, start);
        }
        let Ok(retained) = retain_image_process(parent) else {
            break;
        };
        let Ok((parent_start, parent_exit)) = retained.lifetime_ticks() else {
            break;
        };
        if parent_start < root_start || !lived_before(parent_start, parent_exit, start) {
            break;
        }
        (pid, start) = (parent, parent_start);
    }
    false
}

fn lived_before(start: u64, exit: Option<u64>, child: u64) -> bool {
    start <= child && exit.is_none_or(|exit| child <= exit)
}

pub(in crate::platform::windows) fn observe_running(
    app: &InstalledApp,
    grant: &ProcessGrant,
    app_blocked: fn(&LiveIdentity) -> bool,
) -> Result<OpenedApp, OpenAppError> {
    let end = Instant::now() + IDENTITY_BOUND;
    let principal = app
        .bundle_identity
        .parse::<Principal>()
        .map_err(|_| OpenAppError::RunningChanged)?;
    if !is_default_desktop() {
        return Err(OpenAppError::RunningChanged);
    }
    let owner = retain_image_process(grant.pid).map_err(|_| OpenAppError::RunningChanged)?;
    let (owner, live) = retained_identity(owner, end).map_err(|_| OpenAppError::RunningChanged)?;
    if !live.matches_grant(grant)
        || live.principal != principal
        || app_blocked(&live)
        || script_host(&live.image_path, &live.principal)
        || !may_target(&owner)
    {
        return Err(OpenAppError::RunningChanged);
    }
    let mut opened = OpenedApp {
        pid: owner.pid(),
        already_running: true,
        has_window: false,
        frontmost: false,
        process_started_ms: 0,
        first_window_ms: None,
        windows_process_generation: None,
    };
    let foreground = super::foreground_window();
    for number in desktop_window_numbers().map_err(launch_error)? {
        if Instant::now() >= end {
            break;
        }
        if window_identity_facts(number)
            .is_ok_and(|facts| eligible_state(&facts).is_ok_and(|state| state.is_some()))
            && frame_proof(&owner, grant.pid, number, end).is_ok_and(|proof| proof.is_some())
        {
            opened.has_window = true;
            opened.windows_process_generation = Some(live.generation);
            opened.frontmost |= foreground == Some(number);
        }
    }
    if !owner.process_wait_pending() {
        return Err(OpenAppError::RunningChanged);
    }
    Ok(opened)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    thread_local! {
        pub(super) static CLEANUP_PID: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
        pub(super) static CLEANUP_WAIT: std::cell::Cell<Option<(u32, u32, bool)>> = const { std::cell::Cell::new(None) };
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    fn assert_owner_cleaned_child(queue: &ReapQueue) -> u32 {
        let pid = CLEANUP_PID.take().expect("owner attempted termination");
        let (wait_pid, budget, exited) = CLEANUP_WAIT.take().expect("owner waited for exit");
        assert_eq!(
            wait_pid, pid,
            "owner waited on the same child it terminated"
        );
        assert_eq!(budget, crate::app_state::suspended_launch::EXIT_WAIT_MS);
        assert!(exited || queue.contains_child(pid));
        pid
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    #[test]
    fn windows_launch_owns_cleanup_when_desk_callback_panics() {
        use super::super::desk_probe;

        let queue = ReapQueue::default();
        let slot = queue.reserve().unwrap();
        let image = cerebellum_windows::windows_system_directory()
            .unwrap()
            .join("where.exe");
        let image = cerebellum_windows::lock_image_file(&image).unwrap();
        desk_probe::arm(false, || panic!("desk callback after create"));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut launch =
                SuspendedLaunch::begin(&crate::dispatch::OpenGate, |child| slot.retain(child))
                    .unwrap();
            suspended_process(&image.final_path().unwrap(), &mut launch.child).unwrap();
            launch.finish(
                |child| !desk_probe::observe(child.process()),
                |_| panic!("a panicking desk callback must not reach verification or resume"),
            )
        }));
        let panic = result.expect_err("desk callback must unwind");
        assert_eq!(
            panic.downcast_ref::<&str>(),
            Some(&"desk callback after create")
        );
        let child = desk_probe::take_child().expect("desk observed the suspended child");
        assert_eq!(assert_owner_cleaned_child(&queue), child.process.pid());
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    #[test]
    fn windows_launch_trace_completion_panic_isolated() {
        const CHILD: &str = "CEREBELLUM_WINDOWS_LAUNCH_TRACE_PANIC_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert_trace_completion_panic_cleanup();
            return;
        }

        // Trace completion panics inside the process-wide spawn lock. Only
        // the child test process may poison that lock.
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let scratch = std::env::temp_dir().join(format!(
            "cerebellum-launch-trace-panic-{}",
            std::process::id()
        ));
        std::fs::create_dir(&scratch).unwrap();
        let scratch = Scratch(scratch);
        let executable = scratch.0.join("trace-panic-test.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let mut command = std::process::Command::new(&executable);
        command
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::windows_launch_trace_completion_panic_isolated"
                )
                .split_once("::")
                .unwrap()
                .1,
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let output = cerebellum_windows::spawn::spawn_command(&mut command)
            .and_then(std::process::Child::wait_with_output)
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "the child did not pass the cleanup fixture:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    fn assert_trace_completion_panic_cleanup() {
        let queue = ReapQueue::default();
        let slot = queue.reserve().unwrap();
        let image = cerebellum_windows::windows_system_directory()
            .unwrap()
            .join("where.exe");
        let trace = cerebellum_windows::desk_trace::Trace::default()
            .panic_on_successful_step_for_test("launch.CreateProcessW");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut launch =
                SuspendedLaunch::begin(&crate::dispatch::OpenGate, |child| slot.retain(child))
                    .unwrap();
            trace.observe("suspended create", || {
                suspended_process(&image, &mut launch.child)
            })
        }));
        let panic = result.expect_err("successful create trace must unwind");
        assert_eq!(
            panic.downcast_ref::<String>().map(String::as_str),
            Some("injected successful trace completion: launch.CreateProcessW")
        );
        assert_owner_cleaned_child(&queue);
    }

    #[test]
    fn windows_launch_dispatch_refuses_packaged_principal_before_start() {
        let package = Principal::Packaged {
            family: "Fixture_publisher".into(),
            application: "App".into(),
        };
        assert_eq!(
            dispatch(&package, || panic!(
                "packaged launch reached the start callback"
            )),
            Err::<(), _>(OpenAppError::Failed),
        );
        let classic = Principal::Signed {
            root: [0; 32],
            cn: "Fixture publisher".into(),
            organization: String::new(),
            program: "fixture.exe".into(),
        };
        assert_eq!(dispatch(&classic, || Ok(42)), Ok(42));
    }
}
