//! Which Windows app identities may be offered "Always allow".

use super::cards::{approve_settings_fixture_card, grants, publisher_and_app, SignerFixture};
use super::*;
use crate::computer_capability::windows_identity_card::{
    package_card_name, package_provenance, program_card_name, program_provenance,
};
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
        display_name: package_card_name(display_name, family),
        code: Arc::new(PackageFixture {
            signer: SignerFixture(identity(
                package_requirement(principal, publisher).unwrap(),
                false,
            )),
            provenance: package_provenance(family, publisher, false),
        }),
    }
}

struct PackageFixture {
    signer: SignerFixture,
    provenance: AppProvenance,
}

impl AppCode for PackageFixture {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        self.signer.identity()
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        self.signer.satisfies(requirement)
    }

    fn provenance(&self) -> AppProvenance {
        self.provenance.clone()
    }
}

/// Programs that write everything a card says about another app into their own
/// name. Each card still shows who really signed the program and which it is.
#[test]
fn a_program_that_copies_another_apps_card_still_shows_its_own_facts() {
    let card = |need: &GrantNeed| question_body(need, &[ALLOW_30M, DENY], false, None);
    let facts = |need: &GrantNeed| publisher_and_app(&card(need)["params"]);
    let program =
        |words: &str, principal: &Principal, path: &str, files_can_change: bool| GrantNeed::App {
            bundle_identity: principal.to_string(),
            display_name: program_card_name(words, principal),
            code: Arc::new(PackageFixture {
                signer: SignerFixture(identity(principal.to_string(), true)),
                provenance: program_provenance(principal, Some(path), files_can_change),
            }),
        };
    let signed = |cn: &str, file: &str| Principal::Signed {
        root: [7; 32],
        cn: cn.into(),
        organization: String::new(),
        program: file.into(),
    };
    let unsigned = |file: &str| Principal::Unsigned {
        sha256: [1; 32],
        image_name: file.into(),
    };
    let real = package_need(&calculator(), MICROSOFT, "Windows Calculator");
    let notepad = signed("Microsoft Corporation", "notepad.exe");
    let real_notepad = program("Notepad", &notepad, r"C:\Windows\notepad.exe", false);
    let real_facts = [facts(&real), facts(&real_notepad)];
    assert_eq!(
        real_facts,
        [
            ["Microsoft Corporation", "Microsoft.WindowsCalculator"],
            [
                "Microsoft Corporation",
                "any program this publisher signs as notepad.exe"
            ],
        ]
    );
    for words in [
        "Windows Calculator".to_owned(),
        "Windows Calculator (Microsoft.WindowsCalculator, signed by Microsoft Corporation)".into(),
        "Notepad (any program this publisher, Microsoft Corporation, signs as notepad.exe)".into(),
        format!("Notepad\nPublisher: {}", real_facts[1].join(". App: ")),
    ] {
        for (principal, path, files_can_change, expected) in [
            (
                unsigned("x.exe"),
                r"C:\Program Files\x.exe",
                false,
                ["unknown", r"C:\Program Files\x.exe"],
            ),
            (
                unsigned("Microsoft.WindowsCalculator"),
                r"C:\Tools\Microsoft.WindowsCalculator",
                true,
                ["unknown", r"C:\Tools\Microsoft.WindowsCalculator"],
            ),
            (
                signed("Someone Else", "notepad.exe"),
                r"C:\Tools\notepad.exe",
                false,
                [
                    "Someone Else",
                    "any program this publisher signs as notepad.exe",
                ],
            ),
            (
                notepad.clone(),
                r"C:\Tools\notepad.exe",
                true,
                ["Microsoft Corporation", r"C:\Tools\notepad.exe"],
            ),
        ] {
            let need = program(&words, &principal, path, files_can_change);
            assert_eq!(facts(&need), expected);
            assert!(!real_facts.contains(&facts(&need)));
            let card = card(&need);
            let prompt = card["params"]["prompt"].as_str().unwrap();
            assert!(!prompt.contains(['(', ')', '\n']), "{prompt}");
        }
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
    assert!(matches!(
        resolve_in_inventory("calculator", &inventory),
        Ok(TargetResolution::NotRunning)
    ));
    for target in ["Windows Calculator", "windows calculator", "WhatsApp"] {
        assert!(matches!(
            resolve_in_inventory(target, &inventory),
            Ok(TargetResolution::Resolved(grant)) if grant.bundle_identity == *bundle_identity
        ));
    }
    assert_eq!(app_identity(&live), code.identity());
    assert_eq!(card_name(&live), *display_name);
    assert_eq!(provenance(&live), code.provenance());
}
