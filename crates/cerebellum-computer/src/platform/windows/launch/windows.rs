use super::super::{
    app_state::windows::{eligible_state, is_default_desktop},
    identity::{
        frame_proof, frame_target_pid, retained_identity, LiveIdentity, Principal, IDENTITY_BOUND,
    },
};
use super::inventory::{Fresh, LaunchInventory};
use crate::app_state::source::{
    InstalledApp, OpenAppBounds, OpenAppError, OpenedApp, WindowsMutation,
};
use crate::platform::ProcessGrant;
use cerebellum_windows::{
    desktop_window_numbers, file_identity, process_parents, retain_image_process,
    suspended_process, window_identity_facts, ImageMappingReading, RetainedProcessHandle,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const ELEVATION_REQUIRED: i32 = 740;
const HRESULT_ELEVATION_REQUIRED: i32 = 0x8007_02e4_u32 as i32;
const POLL: Duration = Duration::from_millis(40);
static UNCONFIRMED_SUSPENDED_EXITS: AtomicU64 = AtomicU64::new(0);

fn record_suspended_exit(exited: bool) {
    if !exited {
        UNCONFIRMED_SUSPENDED_EXITS.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn unconfirmed_suspended_exits() -> u64 {
    UNCONFIRMED_SUSPENDED_EXITS.load(Ordering::Relaxed)
}

fn launch_error(error: std::io::Error) -> OpenAppError {
    match error.raw_os_error() {
        Some(ELEVATION_REQUIRED | HRESULT_ELEVATION_REQUIRED) => OpenAppError::ElevationRequired,
        _ => OpenAppError::Failed,
    }
}

fn may_start() -> bool {
    is_default_desktop()
        && cerebellum_windows::current_process_token_facts()
            .is_some_and(|token| !token.elevated && token.integrity_rid == 0x2000)
}

fn may_target(process: &RetainedProcessHandle) -> bool {
    process
        .token_facts()
        .is_some_and(|token| !token.elevated && token.integrity_rid <= 0x2000)
}

fn dispatch<T>(
    principal: &Principal,
    start_classic: impl FnOnce() -> Result<T, OpenAppError>,
) -> Result<T, OpenAppError> {
    if !matches!(principal, Principal::Signed { .. }) {
        return Err(OpenAppError::Failed);
    }
    start_classic()
}

fn start_shortcut(
    fresh: &Fresh,
    end: Instant,
    permit: &WindowsMutation,
) -> Result<RetainedProcessHandle, OpenAppError> {
    let expected = file_identity(fresh.file.read_only_handle()).map_err(launch_error)?;
    let within_budget = || Instant::now() < end && !permit.stopped();
    let prepare = || within_budget() && permit.prepare() && may_start() && within_budget();
    let stopped = || std::io::Error::from(std::io::ErrorKind::Interrupted);
    create_and_resume(
        || {
            suspended_process(
                &fresh.final_path,
                || prepare().then_some(()).ok_or_else(stopped),
                // The lock serializes process creation, not consent storage.
                // Only sample the desktop and cheap stop/deadline state here.
                || {
                    (within_budget() && is_default_desktop() && within_budget())
                        .then_some(())
                        .ok_or_else(stopped)
                },
                record_suspended_exit,
            )
            .map_err(|error| {
                if error.raw_os_error().is_none() && error.kind() == std::io::ErrorKind::Interrupted
                {
                    OpenAppError::TimedOut
                } else {
                    launch_error(error)
                }
            })
        },
        |child| {
            if !matches!(child.process().image_mapping(&fresh.file), Ok(ImageMappingReading::SameFile(actual)) if actual == expected)
            {
                return Err(OpenAppError::IdentityMismatch);
            }
            if !matches!(child.process().in_job(), Ok(false)) || !may_target(child.process()) {
                return Err(OpenAppError::Failed);
            }
            Ok(())
        },
        || prepare() && Instant::now() < end && permit.claim(),
        |child| child.resume().map_err(launch_error),
        || permit.confirm(),
    )
}

fn create_and_resume<C, P>(
    create: impl FnOnce() -> Result<C, OpenAppError>,
    verify: impl FnOnce(&C) -> Result<(), OpenAppError>,
    claim_resume: impl FnOnce() -> bool,
    resume: impl FnOnce(C) -> Result<P, OpenAppError>,
    confirm: impl FnOnce(),
) -> Result<P, OpenAppError> {
    let child = create()?;
    verify(&child)?;
    // Drop the exact suspended child if consent, the desktop or the call's
    // budget changed while Windows verified the image mapping.
    if !claim_resume() {
        return Err(OpenAppError::TimedOut);
    }
    let resumed = resume(child)?;
    confirm();
    Ok(resumed)
}

pub(in crate::platform::windows) fn open(
    inventory: &LaunchInventory,
    app: &InstalledApp,
    bounds: OpenAppBounds,
    permit: WindowsMutation,
    app_blocked: fn(&LiveIdentity) -> bool,
) -> Result<OpenedApp, OpenAppError> {
    let began = Instant::now();
    let ready = permit.end.min(began + bounds.ready_timeout);
    let process_end = ready.min(began + bounds.process_timeout);
    if !may_start() || bounds.activates {
        return Err(OpenAppError::Failed);
    }
    if permit.stopped() || Instant::now() >= process_end {
        return Err(OpenAppError::TimedOut);
    }
    let fresh = inventory
        .fresh(app.clone(), process_end.min(began + IDENTITY_BOUND))
        .ok_or(OpenAppError::Failed)?;
    if permit.stopped() || Instant::now() >= process_end {
        return Err(OpenAppError::TimedOut);
    }
    let previous: HashSet<_> = desktop_window_numbers()
        .map_err(launch_error)?
        .into_iter()
        .collect();
    let launched = dispatch(&fresh.principal, || {
        start_shortcut(&fresh, process_end, &permit)
    })?;
    let started = Instant::now();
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
    // Once resumed, failure to observe a window cannot undo the launch.
    while Instant::now() < end && !permit.stopped() && is_default_desktop() {
        if let Some((owner, number, generation)) =
            launched_window(&fresh, &launched, &previous, app_blocked, end)
        {
            if Instant::now() >= end || permit.stopped() || !is_default_desktop() {
                break;
            }
            opened.pid = owner.pid();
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
    launched: &RetainedProcessHandle,
    previous: &HashSet<u32>,
    app_blocked: fn(&LiveIdentity) -> bool,
    end: Instant,
) -> Option<(RetainedProcessHandle, u32, u64)> {
    let parents: HashMap<_, _> = process_parents().ok()?.into_iter().collect();
    for number in desktop_window_numbers().ok()? {
        if Instant::now() >= end {
            break;
        }
        let observed = (|| {
            let facts = window_identity_facts(number).ok()?;
            eligible_state(&facts).ok()??;
            let pid = frame_target_pid(&facts).ok()?;
            // A Win32 stub's exit alone is not proof of a handoff to an existing window.
            if previous.contains(&number) {
                return None;
            }
            let owner = retain_image_process(pid).ok()?;
            if !may_target(&owner) || !descendant(&owner, launched, &parents) {
                return None;
            }
            let proof = frame_proof(&owner, pid, number).ok()??;
            let (owner, identity) =
                retained_identity(owner, end.min(Instant::now() + IDENTITY_BOUND)).ok()?;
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
                && frame_proof(&owner, pid, number).ok()?? == proof)
                .then_some((owner, number, identity.generation))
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
            && frame_proof(&owner, grant.pid, number).is_ok_and(|proof| proof.is_some())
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

    #[test]
    fn windows_mutation_boundary_refuses_launch_after_stop() {
        use std::cell::Cell;

        struct Child<'a>(&'a Cell<u32>);
        impl Drop for Child<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }

        for before_create in [true, false] {
            let stopped = Cell::new(before_create);
            let created = Cell::new(0);
            let dropped = Cell::new(0);
            let resumed = Cell::new(0);
            let result = create_and_resume(
                || {
                    if stopped.get() {
                        return Err(OpenAppError::TimedOut);
                    }
                    created.set(created.get() + 1);
                    Ok(Child(&dropped))
                },
                |_| {
                    stopped.set(true);
                    Ok(())
                },
                || !stopped.get(),
                |_| {
                    resumed.set(resumed.get() + 1);
                    Ok(())
                },
                || panic!("stopped launch was marked as confirmed"),
            );
            assert_eq!(resumed.get(), 0, "stopped launch called resume");
            assert!(result.is_err());
            assert_eq!(created.get(), u32::from(!before_create));
            assert_eq!(dropped.get(), created.get());
        }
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

    #[test]
    fn windows_launch_marks_only_a_successful_resume() {
        use std::cell::Cell;

        for succeeds in [false, true] {
            let confirmed = Cell::new(false);
            let result = create_and_resume(
                || Ok(()),
                |_| Ok(()),
                || true,
                |()| {
                    assert!(!confirmed.get(), "resume is not yet confirmed");
                    succeeds.then_some(()).ok_or(OpenAppError::Failed)
                },
                || confirmed.set(true),
            );
            assert_eq!(result.is_ok(), succeeds);
            assert_eq!(confirmed.get(), succeeds);
        }
    }

    #[test]
    fn windows_launch_health_counts_unconfirmed_child_exits() {
        let before = unconfirmed_suspended_exits();
        record_suspended_exit(true);
        assert_eq!(unconfirmed_suspended_exits(), before);
        record_suspended_exit(false);
        assert_eq!(unconfirmed_suspended_exits(), before + 1);
    }
}
