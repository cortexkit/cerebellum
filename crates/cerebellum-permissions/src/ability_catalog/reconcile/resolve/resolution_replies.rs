use super::{resolution_reply, ResolutionError, SelectionError};

#[test]
fn installed_lookup_refusal_bytes_are_stable() {
    for (error, expected) in [
        (
            SelectionError::Checking,
            r#"{"outcome":"unavailable","remedy":"The list of installed abilities is being checked. Try again in a minute."}"#,
        ),
        (SelectionError::Changed, r#"{"outcome":"ability_changed"}"#),
        (
            SelectionError::Ineligible("ability_off"),
            r#"{"message":"This ability is off for this Fonso.","outcome":"ability_off","remedy":"Turn on this ability in this Fonso's settings."}"#,
        ),
    ] {
        let error = ResolutionError::Applied(error);
        assert!(error.selection_error().is_some());
        assert_eq!(resolution_reply(error).to_string(), expected);
    }
}

#[cfg(feature = "module-test-support")]
#[test]
fn local_package_refusal_bytes_are_stable() {
    use cerebellum_ability::package::{PackageError, PackageReason};

    let error = PackageError {
        field: "/manifest".into(),
        reason: PackageReason::EntryMissing,
    };
    let error = ResolutionError::Local(error);
    assert!(error.selection_error().is_none());
    assert_eq!(
        resolution_reply(error).to_string(),
        r#"{"detail":{"field":"/manifest","reason":"entry_missing"},"outcome":"package_invalid"}"#,
    );
}
