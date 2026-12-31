use cerebellum_desktop::for_tests::release::{
    release_inputs_from_build_bindings, windows_review_bindings, BuildReleaseBindings,
};

#[test]
fn windows_app_identity_binding_only_removes_the_reader_gate() {
    use cerebellum_computer::platform::{StartupCapabilityProbe, WindowsElevation};

    // Only the app identity key comes from the build. Bind every other
    // Windows desktop key independently so an unrelated gate cannot hide
    // a missing production reader.
    let revision = option_env!("CEREBELLUM_WINDOWS_APP_IDENTITY_REVIEW_REVISION")
        .filter(|value| !value.is_empty());
    let mut context = cerebellum::ComputerCapabilityAdvertisementContext {
        inputs: release_inputs_from_build_bindings(BuildReleaseBindings {
            windows_app_identity_review_revision: revision,
            windows_actuation_review_revision: Some("fixture-actuation"),
            app_state_review_revision: Some("fixture-shared-state"),
            release_signing_topology_revision: Some("fixture-signing"),
            ..windows_review_bindings()
        }),
        startup: StartupCapabilityProbe {
            windows_elevation: WindowsElevation::Medium,
            ..Default::default()
        },
        permissions: Default::default(),
    };
    let advertised = |context: &cerebellum::ComputerCapabilityAdvertisementContext| {
        cerebellum::computer_release_evidence(context).advertised_capabilities
    };
    if revision.is_some() {
        // Typing, shortcuts and the mouse need reviews that aren't bound here.
        let mut rows = vec![
            "computer.read_state",
            "computer.press_element",
            "computer.press_point",
            "computer.write_text",
            "computer.wait",
            "computer.list_apps",
            "computer.open_app",
        ];
        assert_eq!(advertised(&context), rows);
        context.inputs.windows_actuation_review_revision = None;
        rows.retain(|row| *row != "computer.wait");
        assert_eq!(advertised(&context), rows);
    } else {
        let (rows, _) = cerebellum::for_tests::canonical_computer_declarations(&context);
        assert!(rows.iter().all(|row| row.suppression_reason.as_deref()
            == Some("no production app identity reader for computer grants")));
        assert!(advertised(&context).is_empty());
    }
}
