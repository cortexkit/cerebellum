//! Which Windows app identities may be offered "Always allow".

use super::*;
use cerebellum_computer::platform::windows_principal::{package_requirement, Principal};

pub(crate) fn identity(designated_requirement: String, ad_hoc: bool) -> AppIdentity {
    AppIdentity {
        team_id: None,
        designated_requirement,
        ad_hoc,
        apple_anchored: false,
    }
}

pub(crate) fn calculator() -> Principal {
    Principal::Packaged {
        family: "Microsoft.WindowsCalculator_8wekyb3d8bbwe".into(),
        application: "App".into(),
    }
}

#[test]
fn a_verified_windows_package_names_a_lasting_signer() {
    let requirement = package_requirement(&calculator(), "CN=Microsoft Corporation").unwrap();
    assert!(identity(requirement.clone(), false).names_a_lasting_signer());
    // Not when the identity is single-build, whatever its requirement says.
    assert!(!identity(requirement, true).names_a_lasting_signer());
}

#[test]
fn a_classic_windows_program_or_a_bare_package_id_names_no_lasting_signer() {
    let signed = Principal::Signed {
        root: [7; 32],
        cn: "Publisher".into(),
        organization: "Publisher Ltd".into(),
        program: "app.exe".into(),
    };
    for requirement in [
        signed.to_string(),
        // A parsed package id with no publisher never came from the check.
        calculator().to_string(),
        format!("{}\npublisher=", calculator()),
    ] {
        assert!(
            !identity(requirement.clone(), false).names_a_lasting_signer(),
            "{requirement}"
        );
    }
}

#[test]
fn a_package_requirement_from_another_publisher_is_a_different_requirement() {
    let microsoft = package_requirement(&calculator(), "CN=Microsoft Corporation").unwrap();
    let other = package_requirement(&calculator(), "CN=Someone Else").unwrap();
    assert_ne!(
        identity(microsoft, false),
        identity(other, false),
        "a grant stored for one publisher must not match the same family and app from another"
    );
}
