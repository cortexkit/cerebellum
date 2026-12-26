//! Windows foreground observations and HWND-bound activation.

use super::app_state::windows;
use super::identity::packaged::PackageCheckError;
use super::identity::{
    frame_proof, frame_target_pid_for_route, reprove_package, FrameProof, IDENTITY_BOUND,
};
use super::person_input::{post_own, process_input_tag};
use super::picture::common_keys;
use super::*;
use cerebellum_windows::{
    foreground_window_number, last_input_tick, retain_process_handle_for_image,
    set_foreground_window, window_owner, window_routing_facts, ProcessStartTime,
    RetainedProcessHandle, TokenFacts,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

mod background;
mod bracket;
mod observer;
mod pieces;
mod takeover;
pub use background::{BackgroundForeground, BackgroundRestore};
/// How long the person has been idle, across the sequences of one plane.
pub type UserIdleHistory = Arc<std::sync::Mutex<crate::dispatch::UserIdleEstimator>>;
use bracket::Observer;
pub(super) use bracket::{query_focus, run_native, FrontedHookSlot, NativeWork};
pub(super) use observer::trial_install;
pub use observer::untagged_mouse_echo_count;
use observer::NativeObserver;
pub use pieces::{
    chord_leaves_app, chord_supported, text_typable, FocusCheckedInFront, SHORTCUT_LEAVES_APP,
};
pub(super) use pieces::{release_booked, release_held};
pub use takeover::WINDOWS_DOWN_GESTURE_RECOVERY_MEASURED;
pub(super) use takeover::{dispatch_takeover, physical_pointer_pixel};

#[cfg(all(feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub use bracket::desk_lose_coverage_on_next_read;
#[cfg(all(feature = "desk-probe", debug_assertions))]
pub(super) use bracket::{native_preflight, PreflightRefusal};
#[cfg(all(feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub use pieces::desk_leave_down;

pub fn background_restore_admitted(
    inputs: &ImmutableReleaseInputs,
    elevation: WindowsElevation,
) -> bool {
    common_keys(inputs, elevation) && inputs.windows_fronting_review_revision.is_some()
}

/// Ask Windows to bring a window of this module's own browser forward for the
/// person, who has just agreed to it. The caller reads whether it came.
///
/// Windows allows that only to the program with the last input, and the person's
/// click went to Alfonso. So the release of a key that no keyboard has goes
/// first, as it does before an action in another app. While such an action is
/// running, only the plain request is made, so that the action stays undisturbed.
pub fn request_foreground_for_person(window: u32) {
    let lane = take_foreground_lane();
    if lane.is_some() {
        post_own(|| {
            cerebellum_windows::post_tagged_input([(
                process_input_tag() as usize,
                observer::MARKER,
            )])
        });
    }
    set_foreground_window(window);
}

// Background cleanup cannot race another Windows foreground write in this process.
fn take_foreground_lane() -> Option<ForegroundLane> {
    static LANE: AtomicBool = AtomicBool::new(false);
    LANE.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .ok()
        .map(|_| ForegroundLane(&LANE))
}

struct ForegroundLane(&'static AtomicBool);

impl Drop for ForegroundLane {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    // Every test shares this start, so none may set it from a clock that it
    // has moved ahead.
    let start = *START.get_or_init(Instant::now);
    crate::fronting_clock::now()
        .saturating_duration_since(start)
        .as_millis() as u64
}

fn generation(process: &RetainedProcessHandle) -> Option<u64> {
    match process.creation_time() {
        ProcessStartTime::Started(start) if process.process_wait_pending() => Some(start),
        _ => None,
    }
}

fn readable_integrity(process: &RetainedProcessHandle) -> bool {
    token_integrity(process.token_facts()) == TokenIntegrity::Safe
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenIntegrity {
    Safe,
    Elevated,
    Unreadable,
}

fn token_integrity(token: Option<TokenFacts>) -> TokenIntegrity {
    match token {
        None => TokenIntegrity::Unreadable,
        Some(token) if token.elevated || token.integrity_rid > 0x2000 => TokenIntegrity::Elevated,
        Some(_) => TokenIntegrity::Safe,
    }
}

/// A handle to the process behind a window, with only the rights for its start
/// time and its token. CortexKit's desktop app, Alfonso, grants other programs no
/// more than that (`subc_os::windows_acl::restrict_current_process`). It is the
/// window in front whenever a person writes to an agent there and the agent then
/// types into another app.
fn window_process(pid: u32) -> Option<RetainedProcessHandle> {
    retain_process_handle_for_image(pid).ok()
}

/// An exact HWND and the retained generation the frame represents. Keep the
/// raw owner too: a hosted frame has a different owner from its content.
#[derive(Clone)]
pub(super) struct Binding {
    pub(super) number: u32,
    class: String,
    owner: Arc<RetainedProcessHandle>,
    owner_start: u64,
    target: Arc<RetainedProcessHandle>,
    target_start: u64,
    pub(super) proof: FrameProof,
}

impl Binding {
    fn read(
        number: u32,
        target: Option<Arc<RetainedProcessHandle>>,
        deadline: Instant,
    ) -> Option<Self> {
        let root = window_routing_facts(number).ok()?;
        let target = match target {
            Some(target) => target,
            None => Arc::new(window_process(
                frame_target_pid_for_route(&root, deadline).ok()?,
            )?),
        };
        let owner = if root.pid == target.pid() {
            Arc::clone(&target)
        } else {
            Arc::new(window_process(root.pid)?)
        };
        let owner_start = generation(&owner)?;
        let target_start = generation(&target)?;
        let proof = frame_proof(&target, target.pid(), number, deadline).ok()??;
        let bound = Self {
            number,
            class: root.class,
            owner,
            owner_start,
            target,
            target_start,
            proof,
        };
        bound.current(deadline).then_some(bound)
    }

    /// Whether the window still has the owners and the proof it was bound with.
    /// A hosted frame that can't be proven again by `deadline` is not current.
    fn current(&self, deadline: Instant) -> bool {
        generation(&self.owner) == Some(self.owner_start)
            && generation(&self.target) == Some(self.target_start)
            && window_routing_facts(self.number)
                .is_ok_and(|root| root.pid == self.owner.pid() && root.class == self.class)
            && frame_proof(&self.target, self.pid(), self.number, deadline)
                .ok()
                .flatten()
                .as_ref()
                == Some(&self.proof)
    }

    fn pid(&self) -> u32 {
        self.target.pid()
    }

    fn safe_integrity(&self) -> bool {
        readable_integrity(&self.owner) && readable_integrity(&self.target)
    }

    fn preflight_integrity(&self) -> TokenIntegrity {
        let owner = token_integrity(self.owner.token_facts());
        // A binding whose frame owner is its target retains the same handle.
        if owner == TokenIntegrity::Safe && !Arc::ptr_eq(&self.owner, &self.target) {
            token_integrity(self.target.token_facts())
        } else {
            owner
        }
    }

    fn is_shell_desktop(&self) -> bool {
        matches!(self.class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd")
    }

    pub(super) fn is_foreground(&self, deadline: Instant) -> bool {
        foreground_window_number() == Some(self.number)
            && self.current(deadline)
            && foreground_window_number() == Some(self.number)
    }
}

fn desktop_safe() -> bool {
    WindowsElevation::read_current_process() == WindowsElevation::Medium
        && windows::is_default_desktop()
}

/// Whether the window in front belongs to a program with no more rights than
/// ours. Windows hides the keyboard from us while a stronger one is in front.
fn foreground_safe() -> bool {
    foreground_window_number()
        .and_then(|number| window_owner(number).ok())
        .and_then(|(pid, _)| window_process(pid))
        .is_some_and(|owner| readable_integrity(&owner))
}

fn target_process(target: &ProcessGrant) -> Result<Arc<RetainedProcessHandle>, DriverError> {
    target.validate()?;
    let generation = target.process_generation_evidence.parse().map_err(|_| {
        DriverError::InvalidRequest("process generation evidence is not a kernel start time")
    })?;
    windows::retain(target.pid, generation)
        .map(Arc::new)
        .map_err(|_| {
            DriverError::Unsupported("Windows target process or input desktop unavailable")
        })
}

/// The target process for an input dispatch. The approval was matched against an
/// earlier reading of this process, so `prove` proves the program again here, on
/// the handle that the dispatch keeps until its last event. Without that proof
/// there is no process to bring to the front or to send anything to.
fn dispatch_process<P>(
    process: Result<P, DriverError>,
    prove: impl FnOnce(&P) -> Result<(), PackageCheckError>,
) -> Result<P, DriverError> {
    let process = process?;
    prove(&process)
        .map_err(|_| DriverError::Unsupported("Windows target program could not be proven"))?;
    Ok(process)
}

fn prove_program(process: &Arc<RetainedProcessHandle>) -> Result<(), PackageCheckError> {
    reprove_package(process, Instant::now() + IDENTITY_BOUND)
}

pub(super) fn snapshot(target: &ProcessGrant) -> Result<FrontingSnapshot, DriverError> {
    let end = Instant::now() + Duration::from_secs(2);
    let retained = target_process(target)?;
    let foreground = foreground_window_number();
    let binding = foreground.and_then(|number| Binding::read(number, None, end));
    let candidates = windows::windows(&retained, target.pid, end)
        .map_err(|_| DriverError::Unsupported("Windows window inventory unreadable"))?;
    let stack = cerebellum_windows::desktop_z_order()
        .map_err(|_| DriverError::Unsupported("Windows window order unreadable"))?;
    let target_windows: Vec<_> = stack
        .iter()
        .filter_map(|number| {
            candidates
                .eligible
                .iter()
                .find(|window| window.root.number == *number)
        })
        .enumerate()
        .map(|(rank, window)| FrontingWindow {
            observation_window_id: window.root.number.to_string(),
            owning_process_generation: target.process_generation_evidence.clone(),
            activation_state: if foreground == Some(window.root.number) {
                "foreground"
            } else {
                "background"
            }
            .into(),
            z_order: rank as i32,
        })
        .collect();
    let completeness = candidates.unreadable == 0
        && target_windows.len() == candidates.eligible.len()
        && foreground_window_number() == foreground
        && (foreground.is_none()
            || binding
                .as_ref()
                .is_some_and(|bound| bound.is_foreground(end)));
    Ok(FrontingSnapshot {
        captured_at_ms: now_ms(),
        // A process or principal alone cannot distinguish two foreground HWNDs.
        frontmost_application_identity: binding.map(|bound| {
            format!(
                "{}:{}:{}",
                bound.number,
                bound.owner.pid(),
                bound.owner_start
            )
        }),
        target_windows,
        completeness,
    })
}

#[cfg(test)]
mod closed_process_tests;
