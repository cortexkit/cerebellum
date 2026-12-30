use super::BuildReleaseBindings;

pub fn windows_review_bindings() -> BuildReleaseBindings<'static> {
    BuildReleaseBindings {
        windows_app_identity_review_revision: Some("fixture-identity"),
        windows_app_state_review_revision: Some("fixture-state"),
        windows_app_launch_review_revision: Some("fixture-launch"),
        windows_capture_review_revision: Some("fixture-capture"),
        windows_fronting_review_revision: Some("fixture-fronting"),
        windows_element_addressed_review_revision: Some("fixture-element"),
        windows_input_bracket_review_revision: Some("fixture-bracket"),
        windows_takeover_review_revision: Some("fixture-takeover"),
        ..Default::default()
    }
}
