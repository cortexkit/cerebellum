//! Which computer actions a Windows build serves: each needs the review keys of
//! the code it runs through, and a process with ordinary rights.

use crate::{computer::platform::WindowsElevation, ComputerCapabilityAdvertisementContext};

#[cfg(test)]
mod tests;

pub(crate) const STATE_ROWS: [&str; 2] = ["computer.read_state", "computer.list_apps"];
pub(crate) const ELEMENT_ROWS: [&str; 3] = [
    "computer.press_element",
    "computer.press_point",
    "computer.write_text",
];
pub(crate) const LAUNCH_ROW: &str = "computer.open_app";
/// Reads the same contents of an app as `computer.read_state`. The Windows driver
/// has a condition of its own for it, on top of the ones here, so it isn't one of
/// the rows below, which only this file decides.
const WAIT_ROW: &str = "computer.wait";
pub(crate) const KEYBOARD_ROWS: [&str; 2] = ["computer.type", "computer.keys"];
pub(crate) const POINTER_ROWS: [&str; 2] = ["computer.takeover_move", "computer.takeover_scroll"];
/// Pointer actions that hold a mouse button down.
pub(crate) const BUTTON_ROWS: [&str; 2] = ["computer.takeover_click", "computer.takeover_drag"];

pub(crate) const BUTTON_RECOVERY_UNMEASURED: &str =
    "windows recovery of a held mouse button unmeasured";

pub(crate) fn is_row(name: &str) -> bool {
    STATE_ROWS.contains(&name)
        || ELEMENT_ROWS.contains(&name)
        || name == LAUNCH_ROW
        || is_input_row(name)
}

/// The rows that send real keyboard or mouse input.
pub(crate) fn is_input_row(name: &str) -> bool {
    KEYBOARD_ROWS.contains(&name) || is_takeover_row(name)
}

fn is_takeover_row(name: &str) -> bool {
    POINTER_ROWS.contains(&name) || BUTTON_ROWS.contains(&name)
}

/// The rows that can bring an app forward for its input. While one of them is
/// served, the module watches for the person's own input, and the same watch
/// lets go of a key that a locked screen kept us from releasing.
pub(crate) fn needs_person_watch(name: &str) -> bool {
    name == "computer.press_element" || is_input_row(name)
}

/// Whether this build can authorize Windows app grants: it needs the reviewed
/// app identity reader.
pub(crate) fn has_app_reader(context: &ComputerCapabilityAdvertisementContext) -> bool {
    context
        .inputs
        .windows_app_identity_review_revision
        .is_some()
}

/// The dispatch answer for a computer action or the flat tool: its name unless a
/// review key or runtime floor withholds it. The flat tool needs one action that
/// is of use by itself, and every other one needs an app that was read or opened.
pub(crate) fn dispatchable_name(name: &str) -> Option<&str> {
    let context = crate::default_computer_context();
    let served = |name| blocked(&context, name).is_none();
    let found = if name == crate::flat_tools::COMPUTER_USE {
        STATE_ROWS.into_iter().chain([LAUNCH_ROW]).any(served)
    } else {
        (is_row(name) || name == WAIT_ROW) && served(name)
    };
    found.then_some(name)
}

#[cfg(windows)]
pub(crate) fn with_current_integrity(
    mut context: ComputerCapabilityAdvertisementContext,
) -> ComputerCapabilityAdvertisementContext {
    context.startup.windows_elevation = WindowsElevation::read_current_process();
    context
}

/// The facts of this build that a row depends on beside the review keys.
#[derive(Clone, Copy)]
struct Build {
    /// Whether `desk-check-only/` values count as review keys. A developer
    /// binds them to try the rows on a real desktop; only a debug build accepts
    /// them, so no shipped build can be opened with them.
    counts_desk_check_keys: bool,
    button_recovery_measured: bool,
}

impl Build {
    fn this() -> Self {
        Self {
            counts_desk_check_keys: cfg!(any(test, debug_assertions)),
            #[cfg(windows)]
            button_recovery_measured:
                cerebellum_computer::platform::windows::fronting::WINDOWS_DOWN_GESTURE_RECOVERY_MEASURED,
            #[cfg(not(windows))]
            button_recovery_measured: false,
        }
    }
}

/// Why `name` isn't served, or `None` when it is.
///
/// Whether the keyboard and mouse hooks can be installed right now is not asked
/// here: the tool list must not depend on the state of the machine. A call
/// that finds them missing is refused then.
pub(crate) fn blocked(
    context: &ComputerCapabilityAdvertisementContext,
    name: &str,
) -> Option<&'static str> {
    blocked_in(Build::this(), context, name)
}

fn blocked_in(
    build: Build,
    context: &ComputerCapabilityAdvertisementContext,
    name: &str,
) -> Option<&'static str> {
    let inputs = &context.inputs;
    if BUTTON_ROWS.contains(&name) && !build.button_recovery_measured {
        return Some(BUTTON_RECOVERY_UNMEASURED);
    }
    let reviews: [(bool, &'static str, Option<&str>, &'static str); 7] = [
        (
            true,
            "windows_app_identity_review_revision",
            inputs.windows_app_identity_review_revision.as_deref(),
            "windows app identity review unbound",
        ),
        (
            name == LAUNCH_ROW,
            "windows_app_launch_review_revision",
            inputs.windows_app_launch_review_revision.as_deref(),
            "windows app launch review unbound",
        ),
        (
            name != LAUNCH_ROW,
            "windows_app_state_review_revision",
            inputs.windows_app_state_review_revision.as_deref(),
            "windows app state review unbound",
        ),
        (
            ELEMENT_ROWS.contains(&name),
            "windows_element_addressed_review_revision",
            inputs.windows_element_addressed_review_revision.as_deref(),
            "windows element-addressed review unbound",
        ),
        (
            is_input_row(name),
            "windows_fronting_review_revision",
            inputs.windows_fronting_review_revision.as_deref(),
            "windows fronting review unbound",
        ),
        (
            is_input_row(name),
            "windows_input_bracket_review_revision",
            inputs.windows_input_bracket_review_revision.as_deref(),
            "windows input bracket review unbound",
        ),
        (
            is_takeover_row(name),
            "windows_takeover_review_revision",
            inputs.windows_takeover_review_revision.as_deref(),
            "windows takeover review unbound",
        ),
    ];
    let bound = |gate, revision: Option<&str>| {
        (build.counts_desk_check_keys
            || !revision.is_some_and(|value| value.starts_with("desk-check-only/")))
            && crate::release_attestation_bound(gate, revision)
    };
    if let Some((_, _, _, reason)) = reviews
        .into_iter()
        .find(|(needed, gate, revision, _)| *needed && !bound(gate, *revision))
    {
        Some(reason)
    } else if cerebellum_computer::platform::validate_vocabulary_digests(&inputs.vocabulary_digests)
        .is_err()
    {
        Some("computer action vocabulary input unresolved")
    } else if !bound(
        "release_signing_topology_revision",
        inputs.release_signing_topology_revision.as_deref(),
    ) {
        Some("release signing topology unbound")
    } else {
        match context.startup.windows_elevation {
            WindowsElevation::Medium => None,
            WindowsElevation::ElevatedOrAboveMedium => Some("cerebellum is running elevated"),
            WindowsElevation::UnreadableOrBelowMedium => Some("integrity unreadable"),
        }
    }
}

pub(crate) fn declare(
    context: &ComputerCapabilityAdvertisementContext,
    declarations: &mut [crate::ComputerCapabilityDeclaration],
) {
    for row in declarations {
        let reason = blocked(context, &row.capability_id).map(str::to_owned);
        if is_row(&row.capability_id) {
            row.advertised = reason.is_none();
            row.suppression_reason = reason;
        } else if row.capability_id == WAIT_ROW && reason.is_some() {
            row.advertised = false;
            row.suppression_reason = reason;
        }
    }
}

/// Legacy names and the flat tool both consult the assembler's admitted set.
pub(crate) fn dispatchable(name: &str, admitted: &std::collections::BTreeSet<String>) -> bool {
    (name == crate::flat_tools::COMPUTER_USE && !admitted.is_empty()) || admitted.contains(name)
}
