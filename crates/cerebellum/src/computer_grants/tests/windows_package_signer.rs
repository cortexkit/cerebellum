//! Which Windows app identities may be offered "Always allow".

use super::cards::{approve_settings_fixture_card, grants, SignerFixture};
use super::*;
use crate::computer_capability::windows_identity_card::package_card_name;
use cerebellum_computer::platform::windows_principal::{package_requirement, Principal};

fn identity(designated_requirement: String, ad_hoc: bool) -> AppIdentity {
    AppIdentity {
        team_id: None,
        designated_requirement,
        ad_hoc,
        apple_anchored: false,
    }
}

fn calculator() -> Principal {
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

const MICROSOFT: &str = "CN=Microsoft Corporation, O=Microsoft Corporation, C=US";
const STORE_DEVELOPER: &str = "CN=24803D75-212C-471A-BC57-9EF86AB91435";

fn package_need(principal: &Principal, publisher: &str, display_name: &str) -> GrantNeed {
    let Principal::Packaged { family, .. } = principal else {
        unreachable!()
    };
    GrantNeed::App {
        bundle_identity: principal.to_string(),
        display_name: package_card_name(display_name, family, publisher, false),
        code: Arc::new(SignerFixture(identity(
            package_requirement(principal, publisher).unwrap(),
            false,
        ))),
    }
}

/// Both a card's question and its options show the app's name.
#[test]
fn a_card_for_a_changeable_program_says_so_once_and_every_label_fits() {
    use crate::computer_capability::windows_identity_card::program_card_name;
    let long = "x".repeat(300);
    let program = Principal::Signed {
        root: [7; 32],
        cn: long.clone(),
        organization: long.clone(),
        program: long.clone(),
    };
    for (files_can_change, times) in [(true, 1), (false, 0)] {
        let need = GrantNeed::App {
            bundle_identity: program.to_string(),
            display_name: program_card_name(&long, &program, files_can_change),
            code: Arc::new(SignerFixture(identity(program.to_string(), true))),
        };
        let offered: &[&str] = if files_can_change {
            &["allow_running_app", DENY]
        } else {
            &[ALLOW_30M, ALLOW_ALWAYS, DENY]
        };
        let card = question_body(&need, offered, false, None)["params"].take();
        for option in card["options"].as_array().unwrap() {
            assert!(option["label"].as_str().unwrap().len() <= 200, "{option}");
        }
        assert_eq!(
            card["prompt"]
                .as_str()
                .unwrap()
                .matches("files can be changed")
                .count()
                + card["options"]
                    .to_string()
                    .matches("change this app's files")
                    .count(),
            times,
            "{card}"
        );
    }
}

/// Only another package runs, and its display name is forged to say
/// "Windows Calculator". The person has approved the real Calculator.
#[tokio::test]
async fn a_forged_display_name_selects_another_package_but_grants_it_nothing() {
    let messenger = Principal::Packaged {
        family: "5319275A.WhatsAppDesktop_cv1g1gvanyjgm".into(),
        application: "App".into(),
    };
    let real = package_need(&calculator(), MICROSOFT, "Windows Calculator");
    let forged = package_need(&messenger, STORE_DEVELOPER, "Windows Calculator");
    #[cfg(windows)]
    assert_name_resolves_to(&messenger, &forged);

    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let grants = grants();
    approve_settings_fixture_card(&service, &grants, &real, &consent, ALLOW_ALWAYS).await;
    assert!(grants.holds(&consent.caller, &real));
    assert!(!grants.holds(&consent.caller, &forged));

    // The call that reached the other package asks about that package.
    let card = approve_settings_fixture_card(&service, &grants, &forged, &consent, ALLOW_30M).await;
    assert_eq!(
        card["prompt"],
        "Allow access to Windows Calculator (5319275A.WhatsAppDesktop, from the Microsoft Store)?"
    );
    assert_eq!(card["scope"]["app"], messenger.to_string());
    // That answer covers no other package with the same display name.
    let third = Principal::Packaged {
        family: "Contoso.Clock_abcdefghjkmnp".into(),
        application: "App".into(),
    };
    let third = package_need(&third, STORE_DEVELOPER, "Windows Calculator");
    assert!(grants.holds(&consent.caller, &forged));
    assert!(!grants.holds(&consent.caller, &third));
}

/// The production readers turn the name into the same package, approval
/// identity and card name that the test above uses.
#[cfg(windows)]
fn assert_name_resolves_to(package: &Principal, need: &GrantNeed) {
    use crate::computer_capability::windows_identity::{
        app_identity, card_name, resolve_in_inventory,
    };
    use cerebellum_computer::platform::windows::identity::{
        packaged::SIGNATURE_KIND_STORE, IdentityInventory, LiveIdentity, PackagePublisher,
        RunningIdentity,
    };
    use cerebellum_computer::platform::TargetResolution;

    let live = LiveIdentity {
        principal: package.clone(),
        image_path: r"C:\Program Files\WindowsApps\WhatsApp\WhatsApp.exe".into(),
        image_name: "WhatsApp.exe".into(),
        original_filename: None,
        display_name: "Windows Calculator".into(),
        generation: 77,
        session_writable: false,
        package: Some(PackagePublisher {
            publisher: STORE_DEVELOPER.into(),
            signature_kind: SIGNATURE_KIND_STORE,
        }),
    };
    let inventory = IdentityInventory {
        apps: vec![RunningIdentity {
            pid: 7,
            identity: live.clone(),
            window_count: 1,
        }],
        ..Default::default()
    };
    let GrantNeed::App {
        bundle_identity,
        display_name,
        code,
    } = need
    else {
        unreachable!()
    };
    for target in ["Windows Calculator", "calculator"] {
        assert!(matches!(
            resolve_in_inventory(target, &inventory),
            Ok(TargetResolution::Resolved(grant)) if grant.bundle_identity == *bundle_identity
        ));
    }
    assert_eq!(app_identity(&live), code.identity());
    assert_eq!(card_name(&live), *display_name);
}
