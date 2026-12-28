//! Windows UI Automation driver and window picture backend.
//!
//! Operating-system calls are confined to `cfg(target_os = "windows")` blocks.
//! The decisions made from their readings remain ordinary Rust so every host can
//! exercise the fail-closed policy.

use super::*;

#[cfg(windows)]
pub mod app_state;
#[cfg(any(windows, test))]
#[path = "windows/fronting/front_focus.rs"]
#[cfg_attr(not(windows), allow(dead_code))]
mod front_focus;
#[cfg(windows)]
pub mod fronting;
#[cfg(any(windows, test))]
#[path = "windows/fronting/held_keys.rs"]
mod held_keys;
pub mod identity;
#[cfg(any(windows, test))]
#[path = "windows/fronting/input_trail.rs"]
pub(crate) mod input_trail;
#[cfg(windows)]
pub mod launch;
mod launch_queue;
#[cfg(all(feature = "desk-probe", debug_assertions, any(windows, test)))]
#[path = "windows/fronting/observer/desk_events.rs"]
#[cfg_attr(not(windows), allow(dead_code))]
mod observer_desk_events;
#[cfg(any(windows, test))]
#[path = "windows/fronting/observer/heartbeat.rs"]
mod observer_heartbeat;
#[cfg(any(windows, test))]
#[path = "windows/fronting/observer/pace.rs"]
#[cfg_attr(not(windows), allow(dead_code))]
mod observer_pace;
#[cfg(any(windows, test))]
#[path = "windows/fronting/observer/pointer_echo.rs"]
#[cfg_attr(not(windows), allow(dead_code))]
mod observer_pointer_echo;
#[cfg(windows)]
mod person_input;
#[cfg(any(windows, test))]
#[path = "windows/person_input/own_marker.rs"]
mod person_input_own_marker;
#[cfg(any(windows, test))]
#[path = "windows/person_input/reading.rs"]
mod person_input_reading;
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub use person_input::attended as attended_person_input;
#[cfg(windows)]
pub mod picture;
#[cfg(windows)]
mod sign_in;
#[cfg(any(windows, test))]
#[path = "windows/fronting/typed_text.rs"]
#[cfg_attr(not(windows), allow(dead_code))]
mod typed_text;
use crate::capture::{
    BackendError, BackendTeardownProgress, BroadDisplayCaptureRequest, CaptureArtifact,
    CaptureBackend, EnumeratedWindow, WindowCaptureFrame, WindowCaptureRequest, WindowChange,
};
use std::collections::BTreeMap;

pub const WINDOWS_ACTUATION_UNREVIEWED: &str = "windows_actuation_unreviewed";
/// Why a wheel turn is refused over a control that another program owns, such as
/// an embedded web view.
pub const WHEEL_RECIPIENT_FOREIGN: &str =
    "the pointer is over a part of the window that another program draws";
const UIA_ROLE_PREFIX: &str = "uia_control_type:";

#[cfg(any(windows, test))]
fn session_lock_state_from_flag(flag: i32) -> Option<bool> {
    // Windows 10 and 11 use these flags as documented. Only Windows 7 and
    // Server 2008 R2 inverted their meanings.
    const WTS_SESSIONSTATE_LOCK: i32 = 0;
    const WTS_SESSIONSTATE_UNLOCK: i32 = 1;
    match flag {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        // Includes WTS_SESSIONSTATE_UNKNOWN (-1).
        _ => None,
    }
}

/// The lock state an action on Windows goes by. In the console session a
/// reading that fails or that Windows can't name counts as locked, so an
/// action never runs on a screen that may be locked. Outside the console
/// session the state stays unknown: those sessions are refused by the
/// console-session checks every read and action takes, with their own reason.
#[cfg(any(windows, test))]
fn console_lock_state(console: bool, flag: Option<i32>) -> Option<bool> {
    console.then(|| flag.and_then(session_lock_state_from_flag).unwrap_or(true))
}

/// Whether this process's console session is locked right now; see
/// [`console_lock_state`].
#[cfg(windows)]
pub(crate) fn session_lock_state() -> Option<bool> {
    match cerebellum_windows::current_session_provenance() {
        cerebellum_windows::SessionProvenance::Console { session_id } => {
            console_lock_state(true, cerebellum_windows::session_lock_flag(session_id))
        }
        _ => console_lock_state(false, None),
    }
}

impl WindowsElevation {
    /// Read this process's primary token without prompting for elevation.
    #[cfg(target_os = "windows")]
    pub fn read_current_process() -> Self {
        Self::from_token_reading(
            cerebellum_windows::current_process_token_facts()
                .map(|facts| (facts.elevated, facts.integrity_rid)),
        )
    }

    fn from_token_reading(reading: Option<(bool, u32)>) -> Self {
        // SECURITY_MANDATORY_MEDIUM_RID. Medium-plus is not the same level.
        const MEDIUM_RID: u32 = 0x2000;
        match reading {
            Some((true, _)) => Self::ElevatedOrAboveMedium,
            Some((false, rid)) if rid > MEDIUM_RID => Self::ElevatedOrAboveMedium,
            Some((false, MEDIUM_RID)) => Self::Medium,
            _ => Self::UnreadableOrBelowMedium,
        }
    }
}

/// Use Windows Graphics Capture for a single window picture. The legacy
/// display and streaming entry points remain unsupported.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsCaptureBackend;

impl CaptureBackend for WindowsCaptureBackend {
    #[cfg(windows)]
    const BACKGROUND_WINDOW_PICTURE: bool = true;

    #[cfg(windows)]
    fn capture_background_picture(
        &mut self,
        target: &ProcessGrant,
        deadline: std::time::Instant,
        may_acquire: &crate::capture::AcquisitionFence,
    ) -> Result<
        crate::app_state::image::WindowImageCapture,
        crate::app_state::image::ImageUnavailable,
    > {
        picture::capture(target, deadline, may_acquire)
    }

    fn platform_support(&self) -> Result<(), BackendError> {
        Err(BackendError::UnsupportedOnPlatform)
    }

    fn screen_recording_liveness(&self) -> PermissionLiveness {
        PermissionLiveness::Unresolved
    }

    fn enumerate_windows(
        &mut self,
        _target: &ProcessGrant,
    ) -> Result<Vec<EnumeratedWindow>, BackendError> {
        Err(BackendError::UnsupportedOnPlatform)
    }

    fn poll_window_change(
        &mut self,
        _target: &ProcessGrant,
    ) -> Result<Option<WindowChange>, BackendError> {
        Err(BackendError::UnsupportedOnPlatform)
    }

    fn capture_window(
        &mut self,
        _request: &WindowCaptureRequest,
    ) -> Result<WindowCaptureFrame, BackendError> {
        Err(BackendError::UnsupportedOnPlatform)
    }

    fn capture_display(
        &mut self,
        _request: &BroadDisplayCaptureRequest,
    ) -> Result<CaptureArtifact, BackendError> {
        Err(BackendError::UnsupportedOnPlatform)
    }

    fn begin_teardown(&mut self) -> Result<BackendTeardownProgress, BackendError> {
        Err(BackendError::UnsupportedOnPlatform)
    }

    fn poll_teardown(&mut self, _elapsed_ms: u64) -> Result<BackendTeardownProgress, BackendError> {
        Err(BackendError::UnsupportedOnPlatform)
    }
}

#[cfg(any(windows, test))]
fn wgc_failure_reason(
    hresult: u32,
    reread_window: impl FnOnce() -> Result<(), crate::app_state::image::ImageUnavailable>,
) -> crate::app_state::image::ImageUnavailable {
    use crate::app_state::image::ImageUnavailable;

    // On windows-latest (GitHub Actions run 46094374143), a nonlayered HWND
    // returned WDA_NONE. A second HWND returned WDA_EXCLUDEFROMCAPTURE, and
    // Windows Graphics Capture refused it with E_INVALIDARG. The HRESULT is
    // generic: only a fresh check of the bound HWND can establish exclusion.
    if hresult == 0x8007_0057 {
        return reread_window()
            .err()
            .unwrap_or(ImageUnavailable::CaptureFailed);
    }
    ImageUnavailable::CaptureFailed
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowsSessionProvenance {
    Console {
        session_id: u32,
    },
    OtherSession {
        session_id: u32,
        console_session_id: u32,
    },
    NoConsoleSession {
        session_id: u32,
    },
    Unreadable {
        last_error: u32,
    },
    NotApplicable,
}

#[cfg(target_os = "windows")]
impl From<cerebellum_windows::SessionProvenance> for WindowsSessionProvenance {
    fn from(value: cerebellum_windows::SessionProvenance) -> Self {
        match value {
            cerebellum_windows::SessionProvenance::Console { session_id } => {
                Self::Console { session_id }
            }
            cerebellum_windows::SessionProvenance::OtherSession {
                session_id,
                console_session_id,
            } => Self::OtherSession {
                session_id,
                console_session_id,
            },
            cerebellum_windows::SessionProvenance::NoConsoleSession { session_id } => {
                Self::NoConsoleSession { session_id }
            }
            cerebellum_windows::SessionProvenance::Unreadable { last_error } => {
                Self::Unreadable { last_error }
            }
            cerebellum_windows::SessionProvenance::NotApplicable => Self::NotApplicable,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowsWindowVisibility {
    Visible,
    NotVisible,
    Unknown,
}

#[cfg(target_os = "windows")]
impl From<cerebellum_windows::WindowVisibility> for WindowsWindowVisibility {
    fn from(value: cerebellum_windows::WindowVisibility) -> Self {
        match value {
            cerebellum_windows::WindowVisibility::Visible => Self::Visible,
            cerebellum_windows::WindowVisibility::NotVisible => Self::NotVisible,
            cerebellum_windows::WindowVisibility::Unknown => Self::Unknown,
        }
    }
}

/// Resolve an executable basename against a Windows top-level window reading.
///
/// On macOS a caller names a bundle identifier (`com.apple.TextEdit`). On
/// Windows the same caller names an executable basename (`notepad.exe`).
/// Windows has no bundle identifier; the two identities are deliberately
/// asymmetric. UWP frame windows may be owned by `ApplicationFrameHost.exe`
/// while the content process is the app's own executable; which identity a
/// caller must use for those apps is unmeasured.
///
/// Session provenance is gated before [`TargetResolution::decide`] so a
/// service-session empty list is not reported as the application being absent.
fn resolve_from_reading<F: FnOnce(u32) -> Option<String>>(
    executable_basename: &str,
    session: WindowsSessionProvenance,
    windows: Option<&[(u32, String)]>,
    unreadable_owners: usize,
    read_generation: F,
) -> Result<TargetResolution, DriverError> {
    require_console_session(session)?;
    let resolution = TargetResolution::decide(executable_basename, windows, read_generation);
    // A window whose owner could not be opened is absent from `windows`, so
    // "nothing named that" was decided over a list known to be short. The
    // missing window may be the one the caller means. Resolved and Ambiguous
    // stand -- they were found in what WAS read -- but NotRunning would claim
    // absence about processes this reading could not see.
    if unreadable_owners > 0 && matches!(resolution, TargetResolution::NotRunning) {
        return Ok(TargetResolution::Unreadable(
            UnreadableReason::PartialWindowList { unreadable_owners },
        ));
    }
    Ok(resolution)
}

/// Resolve an executable basename against this machine's top-level windows.
///
/// Gathers the window-owner reading, refuses a non-console session before
/// treating an empty list as not running, and then calls
/// [`TargetResolution::decide`]. Generation evidence is the process creation
/// `FILETIME` from [`cerebellum_windows::process_start_time`].
#[cfg(target_os = "windows")]
pub fn resolve_target(executable_basename: &str) -> TargetResolution {
    let reading = match cerebellum_windows::enumerate_top_level_windows() {
        Ok(reading) => reading,
        Err(_) => return TargetResolution::Unreadable(UnreadableReason::WindowListUnavailable),
    };
    let named: Vec<(u32, String)> = reading
        .windows
        .iter()
        .filter_map(|window| match window {
            cerebellum_windows::TopLevelWindowOwner::Named {
                pid,
                executable_basename,
            } => Some((*pid, executable_basename.clone())),
            cerebellum_windows::TopLevelWindowOwner::Unreadable(_) => None,
        })
        .collect();
    let unreadable_owners = match reading.completeness {
        cerebellum_windows::WindowListCompleteness::Complete => 0,
        cerebellum_windows::WindowListCompleteness::Partial { unreadable_owners } => {
            unreadable_owners
        }
    };
    match resolve_from_reading(
        executable_basename,
        reading.session.into(),
        Some(named.as_slice()),
        unreadable_owners,
        |pid| match cerebellum_windows::process_start_time(pid) {
            cerebellum_windows::ProcessStartTime::Started(started) => Some(started.to_string()),
            cerebellum_windows::ProcessStartTime::NoSuchProcess
            | cerebellum_windows::ProcessStartTime::AccessDenied
            | cerebellum_windows::ProcessStartTime::Unclassified(_) => None,
        },
    ) {
        Ok(resolution) => resolution,
        // The only error `resolve_from_reading` produces is the session
        // refusal, and its remedy is "log in at the console", which the
        // generic word would have hidden behind a macOS permission hint.
        Err(DriverError::SessionNotInspectable(SessionProvenanceRefusal::OtherSession {
            session_id,
            console_session_id,
        })) => TargetResolution::Unreadable(UnreadableReason::SessionNotInteractive {
            session_id,
            console_session_id,
        }),
        Err(DriverError::SessionNotInspectable(SessionProvenanceRefusal::NoConsoleSession {
            session_id,
        })) => TargetResolution::Unreadable(UnreadableReason::NoConsoleSession { session_id }),
        Err(_) => TargetResolution::Unreadable(UnreadableReason::WindowListUnavailable),
    }
}

/// Everything a semantic dispatch decides before the platform is asked to do
/// anything, in the order it decides it, with the platform calls handed in.
///
/// The order is the property: PROVENANCE, then LIVENESS, then the intent, then
/// the invoke. Provenance first because a tree read from a service session
/// succeeds and describes this module's own desktop -- an element resolved
/// from it uniquely and correctly still names a control the user cannot see,
/// and invoking it would act on the wrong desktop with every other check
/// satisfied. So the refusal must land before resolution or liveness get a
/// say, and `invoke` must not have run. The platform calls arrive as closures
/// so this ordering compiles and is tested on every host; the FFI that fills
/// them compiles only on Windows.
fn dispatch_semantic_in_order<G, R, I>(
    session: WindowsSessionProvenance,
    request: &SemanticDispatchRequest,
    retain: R,
    invoke: I,
) -> Result<DispatchResult, DriverError>
where
    R: FnOnce(&ProcessGrant) -> Result<G, DriverError>,
    I: FnOnce(
        &ProcessGrant,
        &AccessibilityElementName,
        SemanticActionIntent,
    ) -> Result<DispatchResult, DriverError>,
{
    require_console_session(session)?;
    let _retained = retain(&request.element.owning_process)?;
    let intent = SemanticActionIntent::from_wire_name(&request.action).ok_or(
        DriverError::InvalidRequest("unknown semantic action intent"),
    )?;
    let _delivered_action = delivered_semantic_action(SemanticActionPlatform::Windows, intent)
        .map_err(|refusal| {
            DriverError::Semantic(SemanticDriverError::ActionUnsupported {
                intent: refusal.intent,
                platform: refusal.platform,
            })
        })?;
    invoke(
        &request.element.owning_process,
        &request.element.element_name,
        intent,
    )
}

fn require_console_session(session: WindowsSessionProvenance) -> Result<(), DriverError> {
    match session {
        WindowsSessionProvenance::Console { .. } => Ok(()),
        WindowsSessionProvenance::OtherSession {
            session_id,
            console_session_id,
        } => Err(DriverError::SessionNotInspectable(
            SessionProvenanceRefusal::OtherSession {
                session_id,
                console_session_id,
            },
        )),
        WindowsSessionProvenance::NoConsoleSession { session_id } => {
            Err(DriverError::SessionNotInspectable(
                SessionProvenanceRefusal::NoConsoleSession { session_id },
            ))
        }
        WindowsSessionProvenance::Unreadable { last_error } => Err(
            DriverError::SessionNotInspectable(SessionProvenanceRefusal::Unreadable { last_error }),
        ),
        WindowsSessionProvenance::NotApplicable => Err(DriverError::SessionNotInspectable(
            SessionProvenanceRefusal::NotApplicable,
        )),
    }
}

fn require_enumerable_visibility(
    pid: u32,
    visibility: WindowsWindowVisibility,
) -> Result<(), DriverError> {
    match visibility {
        WindowsWindowVisibility::Visible | WindowsWindowVisibility::NotVisible => Ok(()),
        // `Unknown` commonly describes a UWP process that owns no EnumWindows
        // entry. This result type has nowhere to carry that third state, so the
        // driver refuses instead of relabelling it as a hidden window.
        WindowsWindowVisibility::Unknown => Err(DriverError::WindowVisibilityUnknown { pid }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsElement {
    process_id: u32,
    automation_id: Option<String>,
    control_type: i32,
    name: String,
    enabled: bool,
    focused: bool,
    children: Vec<WindowsElement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsTreeReading {
    session: WindowsSessionProvenance,
    roots: Vec<WindowsElement>,
    unreadable_subtrees: usize,
}

#[derive(Debug, Clone)]
struct CachedWindowsTree {
    target: ProcessGrant,
    roots: Vec<WindowsElement>,
    unreadable_subtrees: usize,
}

fn root_cache_key(target: &ProcessGrant) -> String {
    format!(
        "windows-accessibility-root:{}:{}",
        target.pid, target.process_generation_evidence
    )
}

fn admit_tree_reading(
    target: &ProcessGrant,
    visibility: WindowsWindowVisibility,
    reading: WindowsTreeReading,
) -> Result<(String, CachedWindowsTree, AccessibilityTreeResult), DriverError> {
    // Provenance precedes every interpretation of the tree, including emptiness.
    // A service-session empty tree describes this module's desktop visibility,
    // not the target application's accessibility surface.
    require_console_session(reading.session)?;
    require_enumerable_visibility(target.pid, visibility)?;
    if reading.roots.is_empty() {
        return Err(AccessibilityReadFailure::TargetNotInspectable.into());
    }

    let root_identifier = root_cache_key(target);
    let child_count = u32::try_from(reading.roots.len()).unwrap_or(u32::MAX);
    let unreadable_subtrees = u64::try_from(reading.unreadable_subtrees).unwrap_or(u64::MAX);
    let result = AccessibilityTreeResult {
        root_identifier: Some(root_identifier.clone()),
        child_count,
        handshake_attempted: true,
        degenerate_reason: (reading.unreadable_subtrees > 0).then(|| {
            format!(
                "incomplete_accessibility_tree:{}_unreadable_subtrees",
                reading.unreadable_subtrees
            )
        }),
        unreadable_subtrees,
    };
    let cached = CachedWindowsTree {
        target: target.clone(),
        roots: reading.roots,
        unreadable_subtrees: reading.unreadable_subtrees,
    };
    Ok((root_identifier, cached, result))
}

fn control_type_role(control_type: i32) -> String {
    format!("{UIA_ROLE_PREFIX}{control_type}")
}

fn requested_control_type(role: &str) -> Option<i32> {
    role.strip_prefix(UIA_ROLE_PREFIX)?.parse().ok()
}

fn element_matches(element: &WindowsElement, name: &AccessibilityElementName) -> bool {
    match name {
        AccessibilityElementName::Identifier(identifier) => {
            element.automation_id.as_deref() == Some(identifier)
        }
        AccessibilityElementName::RoleAndTitle { role, title } => {
            requested_control_type(role) == Some(element.control_type) && element.name == *title
        }
    }
}

fn collect_matches<'a>(
    elements: &'a [WindowsElement],
    name: &AccessibilityElementName,
    matches: &mut Vec<&'a WindowsElement>,
) {
    for element in elements {
        if element_matches(element, name) {
            matches.push(element);
        }
        collect_matches(&element.children, name, matches);
    }
}

fn alternate_name(
    element: &WindowsElement,
    matched_by: &AccessibilityElementName,
) -> Option<AccessibilityElementName> {
    match matched_by {
        AccessibilityElementName::Identifier(_) => Some(AccessibilityElementName::RoleAndTitle {
            role: control_type_role(element.control_type),
            title: element.name.clone(),
        }),
        AccessibilityElementName::RoleAndTitle { .. } => element
            .automation_id
            .clone()
            .map(AccessibilityElementName::Identifier),
    }
}

fn matching_element<'a>(
    tree: &'a CachedWindowsTree,
    name: &AccessibilityElementName,
) -> Result<&'a WindowsElement, DriverError> {
    if !name.is_usable() {
        return Err(DriverError::InvalidRequest(
            "unusable accessibility element name",
        ));
    }
    let mut matches = Vec::new();
    collect_matches(&tree.roots, name, &mut matches);
    match matches.len() {
        0 => Err(DriverError::Semantic(
            SemanticDriverError::ElementNotFound {
                key_form: name.key_form(),
            },
        )),
        1 => Ok(matches[0]),
        match_count => Err(DriverError::Semantic(
            SemanticDriverError::ElementNameAmbiguous {
                key_form: name.key_form(),
                match_count: u64::try_from(match_count).unwrap_or(u64::MAX),
            },
        )),
    }
}

fn resolution_from_cached_tree(
    tree: &CachedWindowsTree,
    request: &ElementResolutionRequest,
) -> Result<ElementResolutionResult, DriverError> {
    let element = matching_element(tree, &request.element_name)?;
    Ok(ElementResolutionResult {
        element_name: request.element_name.clone(),
        alternate_name: alternate_name(element, &request.element_name),
        owning_process: tree.target.clone(),
        // UIA's Invoke pattern is checked again by the seam immediately before
        // invocation. This advertises only the neutral intent the driver knows
        // how to translate; it does not claim the handler will accept it.
        semantic_actions: vec![SemanticActionIntent::Press.wire_name().to_owned()],
        unreadable_subtrees: u64::try_from(tree.unreadable_subtrees).unwrap_or(u64::MAX),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowsGrantVerification {
    Current,
    Gone,
    Replaced,
    Unreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowsProcessStartReading {
    Started(u64),
    Gone,
    Unreadable,
}

fn verify_process_generation(
    expected_generation: &str,
    reading: WindowsProcessStartReading,
) -> WindowsGrantVerification {
    match reading {
        WindowsProcessStartReading::Started(started)
            if started.to_string() == expected_generation =>
        {
            WindowsGrantVerification::Current
        }
        WindowsProcessStartReading::Started(_) => WindowsGrantVerification::Replaced,
        WindowsProcessStartReading::Gone => WindowsGrantVerification::Gone,
        WindowsProcessStartReading::Unreadable => WindowsGrantVerification::Unreadable,
    }
}

#[cfg(target_os = "windows")]
fn retain_current_target(
    target: &ProcessGrant,
) -> Result<cerebellum_windows::RetainedProcessHandle, WindowsGrantVerification> {
    use cerebellum_windows::{ProcessHandleError, ProcessStartTime};

    let retained =
        cerebellum_windows::retain_process_handle(target.pid).map_err(|error| match error {
            ProcessHandleError::NoSuchProcess => WindowsGrantVerification::Gone,
            ProcessHandleError::AccessDenied | ProcessHandleError::Unclassified(_) => {
                WindowsGrantVerification::Unreadable
            }
        })?;
    let reading = match retained.creation_time() {
        ProcessStartTime::Started(started) => WindowsProcessStartReading::Started(started),
        ProcessStartTime::NoSuchProcess => WindowsProcessStartReading::Gone,
        ProcessStartTime::AccessDenied | ProcessStartTime::Unclassified(_) => {
            WindowsProcessStartReading::Unreadable
        }
    };
    let verification = verify_process_generation(&target.process_generation_evidence, reading);
    match verification {
        WindowsGrantVerification::Current => Ok(retained),
        failure => Err(failure),
    }
}

#[cfg(target_os = "windows")]
fn accessibility_verification_error(verification: WindowsGrantVerification) -> DriverError {
    match verification {
        WindowsGrantVerification::Current => unreachable!("current verification is not an error"),
        WindowsGrantVerification::Gone => AccessibilityReadFailure::TargetGone.into(),
        WindowsGrantVerification::Replaced => AccessibilityReadFailure::TargetReplaced.into(),
        WindowsGrantVerification::Unreadable => {
            AccessibilityReadFailure::TargetNotInspectable.into()
        }
    }
}

#[cfg(target_os = "windows")]
fn semantic_verification_error(verification: WindowsGrantVerification) -> DriverError {
    let semantic = match verification {
        WindowsGrantVerification::Current => unreachable!("current verification is not an error"),
        WindowsGrantVerification::Gone => SemanticDriverError::TargetNoLongerCurrent {
            disposition: TargetDisposition::Gone,
        },
        WindowsGrantVerification::Replaced => SemanticDriverError::TargetNoLongerCurrent {
            disposition: TargetDisposition::Replaced,
        },
        WindowsGrantVerification::Unreadable => SemanticDriverError::PathUnavailable,
    };
    DriverError::Semantic(semantic)
}

#[cfg(target_os = "windows")]
fn map_read_failure(failure: cerebellum_windows::AccessibilityReadFailure) -> DriverError {
    let failure = match failure {
        cerebellum_windows::AccessibilityReadFailure::PermissionRequired => {
            AccessibilityReadFailure::PermissionRequired
        }
        cerebellum_windows::AccessibilityReadFailure::TargetGone => {
            AccessibilityReadFailure::TargetGone
        }
        cerebellum_windows::AccessibilityReadFailure::TargetReplaced => {
            AccessibilityReadFailure::TargetReplaced
        }
        cerebellum_windows::AccessibilityReadFailure::TargetNotInspectable => {
            AccessibilityReadFailure::TargetNotInspectable
        }
        cerebellum_windows::AccessibilityReadFailure::RetryableDeadlineExceeded => {
            AccessibilityReadFailure::RetryableDeadlineExceeded
        }
        cerebellum_windows::AccessibilityReadFailure::TreeExceedsBound => {
            AccessibilityReadFailure::TreeExceedsBound
        }
        cerebellum_windows::AccessibilityReadFailure::IncompatiblePlatformValue => {
            AccessibilityReadFailure::IncompatiblePlatformValue
        }
        cerebellum_windows::AccessibilityReadFailure::PlatformReadFailed => {
            AccessibilityReadFailure::PlatformReadFailed
        }
    };
    failure.into()
}

#[cfg(target_os = "windows")]
fn convert_element(element: cerebellum_windows::UiaElement) -> WindowsElement {
    WindowsElement {
        process_id: element.process_id,
        automation_id: element.identity.automation_id,
        control_type: element.identity.control_type_and_name.control_type,
        name: element.identity.control_type_and_name.name,
        enabled: element.enabled,
        focused: element.has_keyboard_focus,
        children: element.children.into_iter().map(convert_element).collect(),
    }
}

#[cfg(target_os = "windows")]
fn convert_tree(tree: cerebellum_windows::UiaAccessibilityTree) -> WindowsTreeReading {
    let unreadable_subtrees = match tree.completeness {
        cerebellum_windows::UiaTreeCompleteness::Complete => 0,
        cerebellum_windows::UiaTreeCompleteness::Incomplete {
            unreadable_subtrees,
        } => unreadable_subtrees,
    };
    WindowsTreeReading {
        session: tree.session.into(),
        roots: tree.roots.into_iter().map(convert_element).collect(),
        unreadable_subtrees,
    }
}

#[cfg(target_os = "windows")]
fn uia_element_name(
    name: &AccessibilityElementName,
) -> Result<cerebellum_windows::UiaElementName, DriverError> {
    match name {
        AccessibilityElementName::Identifier(identifier) if !identifier.is_empty() => Ok(
            cerebellum_windows::UiaElementName::automation_id(identifier.clone()),
        ),
        AccessibilityElementName::RoleAndTitle { role, title } => requested_control_type(role)
            .map(|control_type| {
                cerebellum_windows::UiaElementName::control_type_and_name(
                    control_type,
                    title.clone(),
                )
            })
            .ok_or(DriverError::InvalidRequest(
                "Windows accessibility role is not a UIA control type",
            )),
        _ => Err(DriverError::InvalidRequest(
            "unusable accessibility element name",
        )),
    }
}

#[cfg(target_os = "windows")]
fn map_invoke_error(
    error: cerebellum_windows::AccessibilityInvokeError,
    action: &str,
    deadline_ms: u64,
) -> DriverError {
    use cerebellum_windows::AccessibilityInvokeError;

    match error {
        AccessibilityInvokeError::Resolution(failure)
        | AccessibilityInvokeError::Invocation(failure) => match map_read_failure(failure) {
            DriverError::AccessibilityUnreadable(AccessibilityReadFailure::PermissionRequired) => {
                DriverError::Semantic(SemanticDriverError::AccessibilityPermissionUnavailable)
            }
            DriverError::AccessibilityUnreadable(AccessibilityReadFailure::TargetGone) => {
                semantic_verification_error(WindowsGrantVerification::Gone)
            }
            DriverError::AccessibilityUnreadable(AccessibilityReadFailure::TargetReplaced) => {
                semantic_verification_error(WindowsGrantVerification::Replaced)
            }
            DriverError::AccessibilityUnreadable(
                AccessibilityReadFailure::RetryableDeadlineExceeded,
            ) => DriverError::Semantic(SemanticDriverError::Transient { deadline_ms }),
            _ => DriverError::Semantic(SemanticDriverError::PathUnavailable),
        },
        AccessibilityInvokeError::ElementNotFound { element_name } => {
            DriverError::Semantic(SemanticDriverError::ElementNotFound {
                key_form: match element_name {
                    cerebellum_windows::UiaElementName::AutomationId(_) => {
                        AccessibilityKeyForm::Identifier
                    }
                    cerebellum_windows::UiaElementName::ControlTypeAndName(_) => {
                        AccessibilityKeyForm::RoleAndTitle
                    }
                },
            })
        }
        AccessibilityInvokeError::ElementNameAmbiguous {
            element_name,
            match_count,
        } => DriverError::Semantic(SemanticDriverError::ElementNameAmbiguous {
            key_form: match element_name {
                cerebellum_windows::UiaElementName::AutomationId(_) => {
                    AccessibilityKeyForm::Identifier
                }
                cerebellum_windows::UiaElementName::ControlTypeAndName(_) => {
                    AccessibilityKeyForm::RoleAndTitle
                }
            },
            match_count: u64::try_from(match_count).unwrap_or(u64::MAX),
        }),
        AccessibilityInvokeError::InvokePatternUnavailable { .. } => {
            DriverError::Semantic(SemanticDriverError::ActionNotAdvertised {
                action: action.to_owned(),
                advertised: Vec::new(),
            })
        }
    }
}

fn accepted_invoke_result(unreadable_subtrees: usize) -> DispatchResult {
    DispatchResult {
        accepted_by_platform: true,
        effect_status: EffectStatus::EffectIndeterminate,
        unreadable_subtrees: u64::try_from(unreadable_subtrees).unwrap_or(u64::MAX),
        delivery_posts_returned: 0,
        delivery_generation_verifications: 0,
    }
}

#[cfg(all(windows, feature = "test-support"))]
type FixtureDispatch = dyn Fn(GlobalDispatchRequest, u32, Option<GlobalScrollGuard>) -> Result<DispatchResult, DriverError>
    + Send
    + Sync;

#[cfg(all(windows, feature = "test-support"))]
#[derive(Clone)]
struct PointerDispatchFixture(std::sync::Arc<FixtureDispatch>);

#[cfg(all(windows, feature = "test-support"))]
impl std::fmt::Debug for PointerDispatchFixture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PointerDispatchFixture")
    }
}

/// Windows UI Automation implementation of `PlatformDriver`.
///
/// Implementing a driver entry point does not advertise it to callers.
#[derive(Debug, Clone)]
pub struct WindowsPlatformDriver {
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    accessibility_trees: BTreeMap<String, CachedWindowsTree>,
    expected_post_condition_available: bool,
    #[cfg(windows)]
    fronted_hooks: fronting::FrontedHookSlot,
    #[cfg(windows)]
    scroll_guard: Option<GlobalScrollGuard>,
    #[cfg(windows)]
    pointer_window: Option<u32>,
    /// Shared by every driver the plane builds. Each action gets a new driver,
    /// and only this remembers that the last input was our own marker.
    #[cfg(windows)]
    user_idle: fronting::UserIdleHistory,
    #[cfg(all(windows, feature = "test-support"))]
    pointer_fixture: Option<PointerDispatchFixture>,
}

impl Default for WindowsPlatformDriver {
    fn default() -> Self {
        Self {
            accessibility_trees: BTreeMap::new(),
            expected_post_condition_available: true,
            #[cfg(windows)]
            fronted_hooks: Default::default(),
            #[cfg(windows)]
            scroll_guard: None,
            #[cfg(windows)]
            pointer_window: None,
            #[cfg(windows)]
            user_idle: Default::default(),
            #[cfg(all(windows, feature = "test-support"))]
            pointer_fixture: None,
        }
    }
}

impl WindowsPlatformDriver {
    #[cfg(all(windows, feature = "test-support"))]
    #[doc(hidden)]
    pub fn with_pointer_dispatch_fixture(
        mut self,
        dispatch: impl Fn(
                GlobalDispatchRequest,
                u32,
                Option<GlobalScrollGuard>,
            ) -> Result<DispatchResult, DriverError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.pointer_fixture = Some(PointerDispatchFixture(std::sync::Arc::new(dispatch)));
        self
    }

    /// Share one idle history across drivers. The plane's driver factory calls
    /// this with a single `Arc`, so that every action knows the marker that an
    /// earlier one sent.
    #[cfg(windows)]
    pub fn with_shared_user_idle(mut self, user_idle: fronting::UserIdleHistory) -> Self {
        self.user_idle = user_idle;
        self
    }

    pub fn without_expected_post_condition(mut self) -> Self {
        self.expected_post_condition_available = false;
        self
    }

    pub fn declarations(
        &self,
        context: &CapabilityAdvertisementContext,
    ) -> Vec<CapabilityDeclaration> {
        let mut declarations = super::capability_declarations(context, true);
        let windows_review_bound = context.inputs.windows_actuation_review_revision.is_some();
        let vocabulary_ready = context.inputs.vocabulary_ready();

        for declaration in &mut declarations {
            declaration.synthetic_background = SupportState::Unsupported;
            declaration.synthetic_observed =
                if declaration.dispatch_modes.contains(&DispatchMode::Observed) {
                    SupportState::ConsentGated
                } else {
                    SupportState::Unsupported
                };

            match declaration.capability_id.as_str() {
                "computer.wait" => {
                    declaration.advertised = windows_review_bound && vocabulary_ready;
                    declaration.suppression_reason = if !windows_review_bound {
                        Some(WINDOWS_ACTUATION_UNREVIEWED.to_owned())
                    } else if !vocabulary_ready {
                        Some("computer action vocabulary input unresolved".to_owned())
                    } else {
                        None
                    };
                }
                // App state and its element actions use macOS accessibility;
                // app launch uses LaunchServices. Windows implements neither
                // surface, and its actuation review covers neither.
                "computer.read_state"
                | "computer.list_apps"
                | "computer.open_app"
                | "computer.press_element"
                | "computer.press_point"
                | "computer.write_text" => {
                    declaration.advertised = false;
                    declaration.suppression_reason =
                        Some("no application-state reader on Windows".to_owned());
                }
                _ => {
                    // Consent-gated observed delivery cannot be used here, and
                    // Windows has no background synthetic path. Recompute
                    // `advertised` so only observations, supported semantic
                    // actions, or supported background synthetic actions remain.
                    // The accessibility-first rows are macOS-only, and the
                    // Windows review never covered them, so it admits none.
                    declaration.advertised = declaration.advertised
                        && (declaration.action_kind == ActionKind::Observe
                            || declaration.semantic_path == SupportState::Supported
                            || declaration.synthetic_background == SupportState::Supported);
                }
            }
        }
        declarations
    }
}

impl PlatformDriver for WindowsPlatformDriver {
    #[cfg(windows)]
    fn uses_windows_pointer_dispatch() -> bool {
        true
    }

    #[cfg(windows)]
    fn accept_global_scroll_guard(&mut self, guard: GlobalScrollGuard) -> bool {
        self.scroll_guard = Some(guard);
        true
    }

    #[cfg(windows)]
    fn accept_windows_pointer_window(&mut self, window: u32) -> bool {
        self.pointer_window = (window != 0).then_some(window);
        self.pointer_window.is_some()
    }

    #[cfg(windows)]
    fn uses_windows_input_bracket() -> bool {
        true
    }

    #[cfg(windows)]
    fn checks_focus_in_front() -> Option<fronting::FocusCheckedInFront> {
        Some(fronting::FocusCheckedInFront::BY_THE_DRIVER)
    }

    #[cfg(windows)]
    fn accept_fronted_dispatch_hooks(&mut self, hooks: Box<dyn FrontedDispatchHooks>) -> bool {
        self.fronted_hooks.0 = Some(hooks);
        true
    }

    /// The target isn't used: its keys are down for the whole session, also
    /// after the target has exited.
    #[cfg(windows)]
    fn release_held(
        &mut self,
        _target: &ProcessGrant,
        action: &SyntheticAction,
    ) -> Result<u64, DriverError> {
        fronting::release_held(action)
    }

    #[cfg(windows)]
    fn release_booked(
        &mut self,
        _target: &ProcessGrant,
        action: &SyntheticAction,
    ) -> BookedRelease {
        fronting::release_booked(action)
    }

    #[cfg(windows)]
    fn dispatch_fronted(
        &mut self,
        _leave: crate::dispatch::MayAct,
        request: FrontedDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<crate::dispatch::BracketReport, DriverError> {
        let mut hooks = self
            .fronted_hooks
            .0
            .take()
            .ok_or(DriverError::InvalidRequest(
                "fronted operation requires restore hooks",
            ))?;
        Self::bounded_duration(request.maximum_interval_ms)?;
        fronting::run_native(
            &request.synthetic.target,
            request.maximum_interval_ms,
            request.maximum_seize_detection_latency_ms,
            hooks.as_mut(),
            cancelled,
            &self.user_idle,
            fronting::NativeWork::Dispatch(&request.synthetic.action),
        )
    }

    #[cfg(windows)]
    fn read_fronted(
        &mut self,
        target: &ProcessGrant,
        maximum_interval_ms: u64,
        cancelled: &dyn Fn() -> bool,
        read: &mut dyn FnMut(),
    ) -> Result<crate::dispatch::BracketReport, DriverError> {
        let mut hooks = self
            .fronted_hooks
            .0
            .take()
            .ok_or(DriverError::InvalidRequest(
                "fronted operation requires restore hooks",
            ))?;
        Self::bounded_duration(maximum_interval_ms)?;
        fronting::run_native(
            target,
            maximum_interval_ms,
            50,
            hooks.as_mut(),
            cancelled,
            &self.user_idle,
            fronting::NativeWork::Read(read),
        )
    }

    fn capability_declarations(
        &self,
        context: &CapabilityAdvertisementContext,
    ) -> Vec<CapabilityDeclaration> {
        self.declarations(context)
    }

    fn read_accessibility_tree(
        &mut self,
        request: AccessibilityTreeRequest,
    ) -> Result<AccessibilityTreeResult, DriverError> {
        request.target.validate()?;
        let timeout = Self::bounded_duration(u64::from(request.settle_interval_ms))?;

        #[cfg(target_os = "windows")]
        {
            require_console_session(cerebellum_windows::current_session_provenance().into())?;
            // Liveness before visibility. A process that has exited has no
            // enumerable window either, so checking visibility first reports a
            // dead target as "visibility unknown" -- which a caller reads as a
            // UWP application with no window rather than as a process that is
            // gone. Measured on the VM: pressing Close through this driver and
            // reading again said visibility-unknown where the seam's own probe
            // said TargetGone for the same process.
            //
            // The retained handle also pins the process object during the read.
            // It cannot travel in `ProcessGrant`, so the driver still rechecks the
            // grant's start time at each operation boundary.
            let _retained =
                retain_current_target(&request.target).map_err(accessibility_verification_error)?;
            let visibility: WindowsWindowVisibility =
                cerebellum_windows::enumerated_window_visibility(request.target.pid).into();
            require_enumerable_visibility(request.target.pid, visibility)?;
            let tree = cerebellum_windows::read_accessibility_tree(
                request.target.pid,
                cerebellum_windows::AccessibilityReadBounds {
                    timeout,
                    ..Default::default()
                },
            )
            .map_err(map_read_failure)?;
            let (root, cached, result) =
                admit_tree_reading(&request.target, visibility, convert_tree(tree))?;
            self.accessibility_trees.insert(root, cached);
            Ok(result)
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = timeout;
            Err(DriverError::Unsupported("Windows accessibility tree read"))
        }
    }

    fn read_accessibility_element(
        &mut self,
        request: AccessibilityElementReadRequest,
    ) -> Result<AccessibilityElementReadResult, DriverError> {
        request.target.validate()?;
        let _ = Self::bounded_duration(u64::from(request.deadline_ms))?;
        #[cfg(target_os = "windows")]
        {
            let tree = self.read_accessibility_tree(AccessibilityTreeRequest {
                target: request.target,
                settle_interval_ms: request.deadline_ms,
            })?;
            let root = tree.root_identifier.ok_or(DriverError::ElementNotFound)?;
            let cached = self
                .accessibility_trees
                .get(&root)
                .ok_or(DriverError::ElementNotFound)?;
            let mut matches = Vec::new();
            collect_matches(&cached.roots, &request.element_name, &mut matches);
            let unreadable_subtrees = u64::try_from(cached.unreadable_subtrees).unwrap_or(u64::MAX);
            if request.attribute == AccessibilityReadbackAttribute::Presence {
                return Ok(AccessibilityElementReadResult {
                    element_name: request.element_name,
                    present: !matches.is_empty(),
                    focused: None,
                    enabled: None,
                    value: None,
                    unreadable_subtrees,
                });
            }
            if unreadable_subtrees > 0 {
                return Ok(AccessibilityElementReadResult {
                    element_name: request.element_name,
                    present: !matches.is_empty(),
                    focused: None,
                    enabled: None,
                    value: None,
                    unreadable_subtrees,
                });
            }
            if matches.len() > 1 {
                return Err(DriverError::Semantic(
                    SemanticDriverError::ElementNameAmbiguous {
                        key_form: request.element_name.key_form(),
                        match_count: u64::try_from(matches.len()).unwrap_or(u64::MAX),
                    },
                ));
            }
            let Some(element) = matches.first().copied() else {
                return Ok(AccessibilityElementReadResult {
                    element_name: request.element_name,
                    present: false,
                    focused: None,
                    enabled: None,
                    value: None,
                    unreadable_subtrees,
                });
            };
            let (focused, enabled) = match request.attribute {
                AccessibilityReadbackAttribute::Presence => unreachable!("presence returned above"),
                AccessibilityReadbackAttribute::Focused => (Some(element.focused), None),
                AccessibilityReadbackAttribute::Enabled => (None, Some(element.enabled)),
                AccessibilityReadbackAttribute::Value => {
                    return Err(DriverError::Unsupported("Windows UIA value readback"))
                }
            };
            Ok(AccessibilityElementReadResult {
                element_name: request.element_name,
                present: true,
                focused,
                enabled,
                value: None,
                unreadable_subtrees,
            })
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = request;
            Err(DriverError::Unsupported(
                "Windows scoped accessibility read",
            ))
        }
    }

    fn resolve_element(
        &mut self,
        request: ElementResolutionRequest,
    ) -> Result<ElementResolutionResult, DriverError> {
        #[cfg(target_os = "windows")]
        {
            let cached = self
                .accessibility_trees
                .get(&request.root_identifier)
                .ok_or(DriverError::ElementNotFound)?;
            let _retained =
                retain_current_target(&cached.target).map_err(accessibility_verification_error)?;
            resolution_from_cached_tree(cached, &request)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = request;
            Err(DriverError::Unsupported("Windows element resolution"))
        }
    }

    fn dispatch_semantic(
        &mut self,
        _leave: crate::dispatch::MayAct,
        request: SemanticDispatchRequest,
    ) -> Result<DispatchResult, DriverError> {
        #[cfg(target_os = "windows")]
        {
            dispatch_semantic_in_order(
                cerebellum_windows::current_session_provenance().into(),
                &request,
                |target| retain_current_target(target).map_err(semantic_verification_error),
                |target, element_name, _intent| {
                    let element_name = uia_element_name(element_name)?;
                    let bounds = cerebellum_windows::AccessibilityInvokeBounds::default();
                    let deadline_ms = u64::try_from(bounds.timeout.as_millis()).unwrap_or(u64::MAX);
                    let outcome = cerebellum_windows::invoke_accessibility_element(
                        target.pid,
                        &element_name,
                        bounds,
                    )
                    .map_err(|error| map_invoke_error(error, &request.action, deadline_ms))?;
                    match outcome {
                        cerebellum_windows::AccessibilityInvokeOutcome::HandlerReturned {
                            unreadable_subtrees,
                            ..
                        } => Ok(accepted_invoke_result(unreadable_subtrees)),
                    }
                },
            )
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = request;
            Err(DriverError::Unsupported("Windows semantic dispatch"))
        }
    }

    fn dispatch_per_pid(
        &mut self,
        _leave: crate::dispatch::MayAct,
        _request: SyntheticDispatchRequest,
        // Windows synthetic delivery is unsupported; no post loop can ignore an interrupt.
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        Err(DriverError::Unsupported(
            "Windows per-process synthetic dispatch",
        ))
    }

    #[cfg(windows)]
    fn dispatch_global(
        &mut self,
        _leave: crate::dispatch::MayAct,
        request: GlobalDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        #[cfg(feature = "test-support")]
        if let Some(fixture) = &self.pointer_fixture {
            if !request.action_is_admitted() {
                return Err(DriverError::InvalidRequest(
                    "takeover token does not admit this action",
                ));
            }
            let window = self
                .pointer_window
                .take()
                .ok_or(DriverError::InvalidRequest(
                    "no addressed Windows pointer window",
                ))?;
            return (fixture.0)(request, window, self.scroll_guard.take());
        }
        fronting::dispatch_takeover(
            request,
            self.pointer_window.take(),
            self.scroll_guard.take(),
            cancelled,
            &self.user_idle,
        )
    }

    #[cfg(not(windows))]
    fn dispatch_global(
        &mut self,
        _leave: crate::dispatch::MayAct,
        _request: GlobalDispatchRequest,
        // Windows synthetic delivery is unsupported; no post loop can ignore an interrupt.
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        Err(DriverError::Unsupported(
            "Windows global synthetic dispatch",
        ))
    }

    fn query_focus(&mut self, request: FocusQueryRequest) -> Result<FocusQueryResult, DriverError> {
        #[cfg(windows)]
        {
            fronting::query_focus(&request.target)
        }
        #[cfg(not(windows))]
        {
            let _ = request;
            Err(DriverError::Unsupported("Windows focus query"))
        }
    }

    fn fronting_snapshot(
        &mut self,
        target: &ProcessGrant,
    ) -> Result<FrontingSnapshot, DriverError> {
        #[cfg(windows)]
        {
            fronting::snapshot(target)
        }
        #[cfg(not(windows))]
        {
            let _ = target;
            Err(DriverError::Unsupported("Windows fronting snapshot"))
        }
    }

    fn input_observer_liveness(&self) -> InputObserverLiveness {
        InputObserverLiveness {
            session_tap_live: false,
            raw_hid_live: false,
            self_echo_filter_live: false,
        }
    }

    fn session_locked(&self) -> Option<bool> {
        #[cfg(windows)]
        {
            session_lock_state()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    fn observe_input(
        &mut self,
        _request: InputObservationRequest,
    ) -> Result<InputObservationResult, DriverError> {
        Err(DriverError::Unsupported("Windows input observation"))
    }

    fn observe_effect(
        &mut self,
        request: EffectObservationRequest,
    ) -> Result<EffectObservationResult, DriverError> {
        if !self.expected_post_condition_available {
            return Ok(EffectObservationResult {
                status: EffectStatus::EffectIndeterminate,
                failure_reason: Some("post_condition_undeclarable".to_owned()),
            });
        }
        #[cfg(target_os = "windows")]
        {
            use crate::dispatch::post_condition::{evaluate, ConditionOutcome, ObservedElement};
            use crate::dispatch::ExpectedPostCondition;

            let Ok(envelope) = serde_json::from_str::<ExpectedPostCondition>(&request.predicate)
            else {
                return Ok(EffectObservationResult {
                    status: EffectStatus::EffectIndeterminate,
                    failure_reason: Some("post_condition_undeclarable".to_owned()),
                });
            };
            let readback = match self.read_accessibility_element(AccessibilityElementReadRequest {
                target: request.target,
                element_name: envelope.condition.element().clone(),
                attribute: envelope.condition.readback_attribute(),
                deadline_ms: request.deadline_ms,
            }) {
                Ok(readback) => readback,
                Err(_) => {
                    return Ok(EffectObservationResult {
                        status: EffectStatus::EffectIndeterminate,
                        failure_reason: Some("observation_primitive_unavailable".to_owned()),
                    })
                }
            };
            let observed = ObservedElement {
                present: readback.present,
                focused: readback.focused,
                enabled: readback.enabled,
                value: readback.value,
                unreadable_subtrees: readback.unreadable_subtrees,
            };
            let status = match evaluate(&envelope.condition, &observed) {
                ConditionOutcome::Satisfied => EffectStatus::EffectObserved,
                ConditionOutcome::Unsatisfied => EffectStatus::NoEffectObserved,
                ConditionOutcome::Indeterminate => EffectStatus::EffectIndeterminate,
            };
            Ok(EffectObservationResult {
                status,
                failure_reason: (status == EffectStatus::EffectIndeterminate)
                    .then(|| "post_condition_undeclarable".to_owned()),
            })
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = request;
            Err(DriverError::Unsupported("Windows effect observation"))
        }
    }

    fn verify_attendance(
        &mut self,
        request: AttendancePreconditionRequest,
    ) -> Result<AttendancePreconditionResult, DriverError> {
        request.target.validate()?;
        #[cfg(target_os = "windows")]
        let valid = retain_current_target(&request.target).is_ok();
        #[cfg(not(target_os = "windows"))]
        let valid = false;
        Ok(AttendancePreconditionResult {
            valid,
            lease_generation: None,
            age_ms: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::containment::{
        finalize_input_containment, ContainmentRung, DeliveryPrimitive,
    };

    #[test]
    fn windows_session_lock_flags_distinguish_locked_unlocked_and_unknown() {
        assert_eq!(session_lock_state_from_flag(0), Some(true));
        assert_eq!(session_lock_state_from_flag(1), Some(false));
        assert_eq!(session_lock_state_from_flag(-1), None);
        assert_eq!(session_lock_state_from_flag(2), None);
    }

    #[test]
    fn windows_console_lock_state_fails_closed_on_an_unknown_reading() {
        assert_eq!(console_lock_state(true, Some(0)), Some(true));
        assert_eq!(console_lock_state(true, Some(1)), Some(false));
        // A failed WTS read, WTS_SESSIONSTATE_UNKNOWN, or a flag Windows
        // doesn't document is taken as locked.
        for flag in [None, Some(-1), Some(2)] {
            assert_eq!(console_lock_state(true, flag), Some(true), "{flag:?}");
        }
        // Outside the console session the console-session checks refuse.
        for flag in [None, Some(0), Some(1)] {
            assert_eq!(console_lock_state(false, flag), None, "{flag:?}");
        }
    }

    fn permissions() -> PermissionLivenessReport {
        PermissionLivenessReport::from_results(
            [
                PermissionService::ScreenRecording,
                PermissionService::Accessibility,
                PermissionService::PostEvent,
                PermissionService::InputMonitoring,
            ]
            .into_iter()
            .map(|service| PermissionProbeResult {
                service,
                liveness: PermissionLiveness::Live,
                responsible_process: "fixture".to_owned(),
                off_main: true,
            }),
        )
    }

    fn fully_bound_inputs() -> ImmutableReleaseInputs {
        let digest = COMPUTER_ACTION_VOCABULARY_SHA256.to_owned();
        ImmutableReleaseInputs {
            attendance_contract_owner: Some("fixture-owner".to_owned()),
            attendance_contract_revision: Some("fixture-attendance".to_owned()),
            input_review_revision: Some("fixture-input".to_owned()),
            global_dispatch_review_revision: Some("fixture-global-review".to_owned()),
            capture_review_revision: Some("fixture-capture".to_owned()),
            semantic_actuation_review_revision: Some("fixture-macos-semantic".to_owned()),
            app_state_review_revision: Some("fixture-app-state-review".to_owned()),
            element_addressed_review_revision: Some("fixture-element-addressed-review".to_owned()),
            takeover_pointer_fronting_review_revision: Some("fixture-pointer-review".into()),
            takeover_dispatch_review_revision: Some("fixture-takeover-dispatch-review".to_owned()),
            app_use_fronting_review_revision: Some("fixture-app-use-fronting-review".to_owned()),
            windows_actuation_review_revision: Some("fixture-windows-actuation".to_owned()),
            release_signing_topology_revision: Some("fixture-signing".to_owned()),
            vocabulary_digests: VocabularyDigestInputs {
                manifest_digest: Some(digest.clone()),
                source_lock_digest: Some(digest.clone()),
                computed_artifact_digest: Some(digest),
            },
            ..Default::default()
        }
    }

    fn context(inputs: ImmutableReleaseInputs) -> CapabilityAdvertisementContext {
        let permissions = permissions();
        CapabilityAdvertisementContext {
            inputs,
            permissions: permissions.clone(),
            startup: StartupCapabilityProbe {
                permissions,
                windows_elevation: WindowsElevation::Medium,
                ..Default::default()
            },
        }
    }

    fn advertised(context: &CapabilityAdvertisementContext) -> Vec<String> {
        WindowsPlatformDriver::default()
            .declarations(context)
            .into_iter()
            .filter(|declaration| declaration.advertised)
            .map(|declaration| declaration.capability_id)
            .collect()
    }

    #[test]
    fn fully_reviewed_windows_advertises_only_wait() {
        assert_eq!(
            advertised(&context(fully_bound_inputs())),
            vec!["computer.wait"]
        );
    }

    #[test]
    fn legacy_wait_does_not_require_signing_topology_or_medium_integrity() {
        let inputs = ImmutableReleaseInputs {
            windows_actuation_review_revision: Some("fixture-windows-actuation".into()),
            vocabulary_digests: fully_bound_inputs().vocabulary_digests,
            ..Default::default()
        };
        let mut reviewed = context(inputs);
        let mut unbound = context(ImmutableReleaseInputs::default());
        for elevation in [
            WindowsElevation::Medium,
            WindowsElevation::ElevatedOrAboveMedium,
            WindowsElevation::UnreadableOrBelowMedium,
        ] {
            reviewed.startup.windows_elevation = elevation;
            unbound.startup.windows_elevation = elevation;
            assert_eq!(
                advertised(&reviewed),
                vec!["computer.wait"],
                "{elevation:?}"
            );
            assert!(advertised(&unbound).is_empty(), "{elevation:?}");
        }
    }

    #[test]
    fn windows_elevation_requires_a_readable_non_elevated_medium_token() {
        use WindowsElevation::{ElevatedOrAboveMedium, Medium, UnreadableOrBelowMedium};
        assert_eq!(
            StartupCapabilityProbe::default().windows_elevation,
            UnreadableOrBelowMedium
        );
        for (reading, expected) in [
            (Some((false, 0x2000)), Medium),
            (Some((true, 0x2000)), ElevatedOrAboveMedium),
            (Some((false, 0x2100)), ElevatedOrAboveMedium),
            (Some((false, 0x3000)), ElevatedOrAboveMedium),
            (Some((false, 0x1000)), UnreadableOrBelowMedium),
            (None, UnreadableOrBelowMedium),
        ] {
            assert_eq!(
                WindowsElevation::from_token_reading(reading),
                expected,
                "{reading:?}"
            );
        }
    }

    #[test]
    fn macos_review_cannot_admit_windows_when_windows_review_is_unbound() {
        let mut inputs = fully_bound_inputs();
        inputs.windows_actuation_review_revision = None;
        let declarations = WindowsPlatformDriver::default().declarations(&context(inputs));
        assert!(declarations
            .iter()
            .all(|declaration| !declaration.advertised));
        let wait = declarations
            .iter()
            .find(|declaration| declaration.capability_id == "computer.wait")
            .expect("the canonical declaration exists");
        assert_eq!(
            wait.suppression_reason.as_deref(),
            Some(WINDOWS_ACTUATION_UNREVIEWED)
        );
    }

    fn grant() -> ProcessGrant {
        ProcessGrant {
            pid: 41,
            bundle_identity: "notepad.exe".to_owned(),
            process_generation_evidence: "100".to_owned(),
        }
    }

    fn tree(session: WindowsSessionProvenance) -> WindowsTreeReading {
        WindowsTreeReading {
            session,
            roots: vec![WindowsElement {
                process_id: 41,
                automation_id: Some("save".to_owned()),
                control_type: 50_000,
                name: "Save".to_owned(),
                enabled: true,
                focused: false,
                children: Vec::new(),
            }],
            unreadable_subtrees: 0,
        }
    }

    /// Provenance refuses BEFORE liveness and before the invoke, and refuses an
    /// element that would otherwise be actuated -- unique, correct, and named
    /// both ways.
    ///
    /// This is the falsifying vector for the session gate. The reader-side
    /// test shows a service-session read is refused; it does not show that an
    /// actuation presented with such a tree refuses before doing anything. A
    /// change that moved the provenance check after resolution or after the
    /// liveness probe would pass every reader test and every live probe, and
    /// would invoke a control on a desktop the user cannot see. So: counts on
    /// the platform closures, asserted zero on the refusing arm.
    #[test]
    fn other_session_refuses_actuation_before_liveness_and_before_any_invoke() {
        use std::cell::Cell;

        let request = SemanticDispatchRequest {
            element: ElementResolutionResult {
                element_name: AccessibilityElementName::Identifier("save".to_owned()),
                alternate_name: Some(AccessibilityElementName::RoleAndTitle {
                    role: control_type_role(50_000),
                    title: "Save".to_owned(),
                }),
                owning_process: ProcessGrant {
                    pid: 41,
                    bundle_identity: "pid:41".to_owned(),
                    process_generation_evidence: "100".to_owned(),
                },
                semantic_actions: vec![SemanticActionIntent::Press.wire_name().to_owned()],
                unreadable_subtrees: 0,
            },
            action: SemanticActionIntent::Press.wire_name().to_owned(),
        };

        let retained = Cell::new(0u32);
        let invoked = Cell::new(0u32);
        let refused = dispatch_semantic_in_order(
            WindowsSessionProvenance::OtherSession {
                session_id: 0,
                console_session_id: 1,
            },
            &request,
            |_| {
                retained.set(retained.get() + 1);
                Ok(())
            },
            |_, _, _| {
                invoked.set(invoked.get() + 1);
                Ok(accepted_invoke_result(0))
            },
        );
        assert!(
            matches!(
                refused,
                Err(DriverError::SessionNotInspectable(
                    SessionProvenanceRefusal::OtherSession {
                        session_id: 0,
                        console_session_id: 1
                    }
                ))
            ),
            "a service-session actuation must refuse by provenance, got {refused:?}"
        );
        assert_eq!(
            retained.get(),
            0,
            "liveness was probed before provenance refused"
        );
        assert_eq!(
            invoked.get(),
            0,
            "the platform was asked to invoke on a refused actuation"
        );

        // The identical request from the console proceeds through both, in order.
        let order = std::cell::RefCell::new(Vec::new());
        let accepted = dispatch_semantic_in_order(
            WindowsSessionProvenance::Console { session_id: 1 },
            &request,
            |_| {
                order.borrow_mut().push("retain");
                Ok(())
            },
            |_, _, intent| {
                order.borrow_mut().push("invoke");
                assert_eq!(intent, SemanticActionIntent::Press);
                Ok(accepted_invoke_result(0))
            },
        );
        assert!(
            accepted.is_ok(),
            "the identical console actuation must proceed: {accepted:?}"
        );
        assert_eq!(*order.borrow(), ["retain", "invoke"]);
    }

    #[test]
    fn retained_target_outlives_the_semantic_mutate_call() {
        use std::cell::Cell;

        struct Lease<'a>(&'a Cell<&'static str>);
        impl Drop for Lease<'_> {
            fn drop(&mut self) {
                assert_eq!(self.0.replace("dropped"), "returning");
            }
        }

        let target = grant();
        let request = SemanticDispatchRequest {
            element: ElementResolutionResult {
                element_name: AccessibilityElementName::Identifier("owned-control".into()),
                alternate_name: None,
                owning_process: target,
                semantic_actions: vec![SemanticActionIntent::Press.wire_name().to_owned()],
                unreadable_subtrees: 0,
            },
            action: SemanticActionIntent::Press.wire_name().to_owned(),
        };
        for fails in [false, true] {
            let state = Cell::new("new");
            let result = dispatch_semantic_in_order(
                WindowsSessionProvenance::Console { session_id: 1 },
                &request,
                |_| {
                    state.set("retained");
                    Ok(Lease(&state))
                },
                |_, _, _| {
                    assert_eq!(state.replace("returning"), "retained");
                    if fails {
                        Err(DriverError::ElementNotFound)
                    } else {
                        Ok(accepted_invoke_result(0))
                    }
                },
            );
            assert_eq!(result.is_err(), fails);
            assert_eq!(state.get(), "dropped");
        }
    }

    #[test]
    fn other_session_refuses_by_name_before_the_same_console_tree_proceeds() {
        let other = admit_tree_reading(
            &grant(),
            WindowsWindowVisibility::Visible,
            tree(WindowsSessionProvenance::OtherSession {
                session_id: 0,
                console_session_id: 1,
            }),
        );
        assert!(matches!(
            other,
            Err(DriverError::SessionNotInspectable(
                SessionProvenanceRefusal::OtherSession {
                    session_id: 0,
                    console_session_id: 1
                }
            ))
        ));

        let console = admit_tree_reading(
            &grant(),
            WindowsWindowVisibility::Visible,
            tree(WindowsSessionProvenance::Console { session_id: 1 }),
        );
        assert!(console.is_ok(), "the identical console tree must proceed");
    }

    #[test]
    fn other_session_refuses_target_resolution_by_name_before_the_same_console_windows_proceed() {
        let windows = vec![(41u32, "notepad.exe".to_owned())];
        let generation = |_pid: u32| Some("100".to_owned());

        let other = resolve_from_reading(
            "notepad.exe",
            WindowsSessionProvenance::OtherSession {
                session_id: 0,
                console_session_id: 1,
            },
            Some(&windows),
            0,
            generation,
        );
        assert!(matches!(
            other,
            Err(DriverError::SessionNotInspectable(
                SessionProvenanceRefusal::OtherSession {
                    session_id: 0,
                    console_session_id: 1
                }
            ))
        ));

        let console = resolve_from_reading(
            "notepad.exe",
            WindowsSessionProvenance::Console { session_id: 1 },
            Some(&windows),
            0,
            |_pid| Some("100".to_owned()),
        );
        let Ok(TargetResolution::Resolved(grant)) = console else {
            panic!("the identical console windows must proceed, got {console:?}");
        };
        assert_eq!(grant.pid, 41);
        assert_eq!(grant.bundle_identity, "notepad.exe");
        assert_eq!(grant.process_generation_evidence, "100");
    }

    /// A reading with unreadable owners is a list known to be short, so a
    /// name absent from it has not been shown absent from the machine.
    #[test]
    fn a_partial_window_list_cannot_claim_a_target_is_not_running() {
        let console = WindowsSessionProvenance::Console { session_id: 1 };
        let windows = vec![(41u32, "explorer.exe".to_owned())];
        let generation = |_pid: u32| Some("100".to_owned());

        // Complete list, name absent: a claim about the world, and permitted.
        let complete = resolve_from_reading("notepad.exe", console, Some(&windows), 0, generation);
        assert!(matches!(complete, Ok(TargetResolution::NotRunning)));

        // Same list, one owner unreadable: the missing window may be the one.
        let partial = resolve_from_reading("notepad.exe", console, Some(&windows), 1, generation);
        assert!(
            matches!(
                partial,
                Ok(TargetResolution::Unreadable(
                    UnreadableReason::PartialWindowList {
                        unreadable_owners: 1
                    }
                ))
            ),
            "a partial list must not assert absence, got {partial:?}"
        );

        // But a name FOUND in the partial list still resolves: presence was
        // observed, and the unread remainder cannot un-observe it.
        let found = resolve_from_reading("explorer.exe", console, Some(&windows), 1, generation);
        assert!(matches!(found, Ok(TargetResolution::Resolved(_))));
    }

    #[test]
    fn unknown_visibility_is_refused_without_becoming_not_visible() {
        assert_eq!(
            require_enumerable_visibility(41, WindowsWindowVisibility::Unknown),
            Err(DriverError::WindowVisibilityUnknown { pid: 41 })
        );
        assert!(require_enumerable_visibility(41, WindowsWindowVisibility::NotVisible).is_ok());
    }

    #[test]
    fn unique_invoke_uses_the_neutral_mapping_and_earns_semantic_element() {
        let (_, cached, _) = admit_tree_reading(
            &grant(),
            WindowsWindowVisibility::Visible,
            tree(WindowsSessionProvenance::Console { session_id: 1 }),
        )
        .expect("the console fixture is readable");
        let resolved = resolution_from_cached_tree(
            &cached,
            &ElementResolutionRequest {
                root_identifier: root_cache_key(&grant()),
                element_name: AccessibilityElementName::identifier("save"),
            },
        )
        .expect("the element key is unique");
        assert_eq!(resolved.semantic_actions, vec![SEMANTIC_PRESS_ACTION]);
        assert_eq!(
            delivered_semantic_action(SemanticActionPlatform::Windows, SemanticActionIntent::Press),
            Ok("Invoke")
        );
        let result = accepted_invoke_result(0);
        assert!(result.accepted_by_platform);
        let mut identity = crate::platform::containment::IdentityCheckEvidence::matched(
            &crate::platform::containment::ProcessIdentityPrimitive::pinned_v1(),
            0,
        );
        identity.identity_to_delivery_binding =
            crate::platform::containment::IdentityAtomicBinding::Atomic;
        let containment = finalize_input_containment(
            DeliveryPrimitive::SemanticAccessibility,
            false,
            Some(identity),
            None,
            false,
        )
        .expect("semantic element delivery is structurally contained");
        assert_eq!(containment.rung(), Some(ContainmentRung::SemanticElement));
    }

    #[test]
    fn process_generation_is_rechecked_without_trusting_the_pid() {
        assert_eq!(
            verify_process_generation("100", WindowsProcessStartReading::Started(100)),
            WindowsGrantVerification::Current
        );
        assert_eq!(
            verify_process_generation("100", WindowsProcessStartReading::Started(101)),
            WindowsGrantVerification::Replaced
        );
        assert_eq!(
            verify_process_generation("100", WindowsProcessStartReading::Gone),
            WindowsGrantVerification::Gone
        );
        assert_eq!(
            verify_process_generation("100", WindowsProcessStartReading::Unreadable),
            WindowsGrantVerification::Unreadable
        );
    }

    #[test]
    fn windows_declares_no_capture_capability() {
        let backend = WindowsCaptureBackend;
        assert_eq!(
            backend.platform_support(),
            Err(BackendError::UnsupportedOnPlatform)
        );
        // The only capture surface is the image a state read returns, and no
        // row that can return one is advertised on Windows.
        assert!(WindowsPlatformDriver::default()
            .declarations(&context(fully_bound_inputs()))
            .iter()
            .all(
                |declaration| declaration.capability_id != "computer.screenshot"
                    && !(matches!(
                        declaration.capability_id.as_str(),
                        "computer.read_state"
                            | "computer.press_element"
                            | "computer.press_point"
                            | "computer.write_text"
                    ) && declaration.advertised)
            ));
    }

    #[test]
    fn wgc_invalid_argument_uses_the_bound_windows_current_affinity() {
        use crate::app_state::image::ImageUnavailable;

        assert_eq!(
            wgc_failure_reason(0x8007_0057, || Err(ImageUnavailable::CaptureExcluded)),
            ImageUnavailable::CaptureExcluded,
        );
        assert_eq!(
            wgc_failure_reason(0x8007_0057, || Ok(())),
            ImageUnavailable::CaptureFailed
        );
        assert_eq!(
            wgc_failure_reason(0x8007_0057, || Err(ImageUnavailable::CaptureUnavailable)),
            ImageUnavailable::CaptureUnavailable,
        );
        assert_eq!(
            wgc_failure_reason(0x8000_4005, || panic!(
                "unrelated HRESULT must not trigger a recheck"
            )),
            ImageUnavailable::CaptureFailed,
        );
    }
}
