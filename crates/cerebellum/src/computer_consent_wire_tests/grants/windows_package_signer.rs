use crate::computer_grants::tests::cards::{
    approve_settings_fixture_card, grants, publisher_and_app,
};
use crate::computer_grants::tests::windows_package_signer::{
    calculator, package_need, MICROSOFT, STORE_DEVELOPER,
};
use crate::computer_grants::tests::{context, CardService, TestCarrier};
#[cfg(windows)]
use crate::computer_grants::GrantNeed;
use cerebellum_computer::platform::windows_principal::Principal;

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
    approve_settings_fixture_card(&service, &grants, &real, &consent, "allow_always").await;
    assert!(grants.holds(&consent.caller, &real));
    assert!(!grants.holds(&consent.caller, &forged));

    // The call that reached the other package asks about that package.
    let card =
        approve_settings_fixture_card(&service, &grants, &forged, &consent, "allow_30m").await;
    assert_eq!(card["prompt"], "Allow access to Windows Calculator?");
    assert_eq!(
        publisher_and_app(&card),
        [
            "unknown, from the Microsoft Store",
            "5319275A.WhatsAppDesktop"
        ]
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
        app_identity, card_name, provenance, resolve_in_inventory,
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
    assert_eq!(provenance(&live), code.provenance());
}
