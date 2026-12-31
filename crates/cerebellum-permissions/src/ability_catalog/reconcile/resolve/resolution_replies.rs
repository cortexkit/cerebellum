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
        assert_eq!(
            resolution_reply(ResolutionError::Applied(error)).to_string(),
            expected
        );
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
    assert_eq!(
        resolution_reply(ResolutionError::Local(error)).to_string(),
        r#"{"detail":{"field":"/manifest","reason":"entry_missing"},"outcome":"package_invalid"}"#,
    );
}
