//! Admission for the Windows routes backed by the native UIA and launch source.

use crate::{computer::platform::WindowsElevation, ComputerCapabilityAdvertisementContext};

pub(crate) const STATE_ROWS: [&str; 2] = ["computer.read_state", "computer.list_apps"];
pub(crate) const ELEMENT_ROWS: [&str; 3] = [
    "computer.press_element",
    "computer.press_point",
    "computer.write_text",
];
pub(crate) const LAUNCH_ROW: &str = "computer.open_app";

pub(crate) fn is_row(name: &str) -> bool {
    STATE_ROWS.contains(&name) || ELEMENT_ROWS.contains(&name) || name == LAUNCH_ROW
}

/// Whether this build can authorize Windows app grants: it needs the reviewed
/// app identity reader.
pub(crate) fn has_app_reader(context: &ComputerCapabilityAdvertisementContext) -> bool {
    context
        .inputs
        .windows_app_identity_review_revision
        .is_some()
}

/// The dispatch answer for a Windows row: the row's name unless a review key
/// or runtime floor withholds it.
pub(crate) fn dispatchable_row(name: &str) -> Option<&str> {
    blocked(&crate::default_computer_context(), name)
        .is_none()
        .then_some(name)
}

pub(crate) fn with_current_integrity(
    mut context: ComputerCapabilityAdvertisementContext,
) -> ComputerCapabilityAdvertisementContext {
    context.startup.windows_elevation = WindowsElevation::read_current_process();
    context
}

pub(crate) fn blocked(
    context: &ComputerCapabilityAdvertisementContext,
    name: &str,
) -> Option<&'static str> {
    let inputs = &context.inputs;
    let bound = |gate, revision: Option<&str>| {
        (cfg!(any(test, debug_assertions))
            || !revision.is_some_and(|value| value.starts_with("desk-check-only/")))
            && crate::release_attestation_bound(gate, revision)
    };
    if !bound(
        "windows_app_identity_review_revision",
        inputs.windows_app_identity_review_revision.as_deref(),
    ) {
        Some("windows app identity review unbound")
    } else if name == LAUNCH_ROW
        && !bound(
            "windows_app_launch_review_revision",
            inputs.windows_app_launch_review_revision.as_deref(),
        )
    {
        Some("windows app launch review unbound")
    } else if name != LAUNCH_ROW
        && !bound(
            "windows_app_state_review_revision",
            inputs.windows_app_state_review_revision.as_deref(),
        )
    {
        Some("windows app state review unbound")
    } else if ELEMENT_ROWS.contains(&name)
        && !bound(
            "windows_element_addressed_review_revision",
            inputs.windows_element_addressed_review_revision.as_deref(),
        )
    {
        Some("windows element-addressed review unbound")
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
    for row in declarations
        .iter_mut()
        .filter(|row| is_row(&row.capability_id))
    {
        let reason = blocked(context, &row.capability_id);
        row.advertised = reason.is_none();
        row.suppression_reason = reason.map(str::to_owned);
    }
}

/// Legacy names and the flat tool both consult the assembler's admitted set.
pub(crate) fn dispatchable(name: &str, admitted: &std::collections::BTreeSet<String>) -> bool {
    (name == crate::flat_tools::COMPUTER_USE && !admitted.is_empty()) || admitted.contains(name)
}
