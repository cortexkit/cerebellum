use super::tests::exact_fixture;
use super::*;

fn refused(refusal: PackageRefusal) -> RefusedPackage {
    RefusedPackage {
        pid: 456,
        names: vec!["Calculator".into(), "CalculatorApp.exe".into()],
        claimed: Some(Principal::Packaged {
            family: "Microsoft.WindowsCalculator_8wekyb3d8bbwe".into(),
            application: "App".into(),
        }),
        refusal,
    }
}

#[test]
fn windows_refused_package_never_resolves_to_a_grant() {
    for refusal in [
        PackageRefusal::NotStoreSigned,
        PackageRefusal::ExternalLocation,
        PackageRefusal::FilesWritable,
        PackageRefusal::StatusBad,
        PackageRefusal::ImageOutsidePackage,
    ] {
        let inventory = IdentityInventory {
            refused: vec![refused(refusal)],
            ..Default::default()
        };
        let claimed = inventory.refused[0].claimed.clone().unwrap();
        // Its claimed principal resolves to nothing that could be granted.
        assert!(matches!(
            resolve_principal(&claimed, &inventory),
            TargetResolution::NotRunning
        ));
        // And an action re-check for its process finds no identity to act on.
        let grant = ProcessGrant {
            pid: 456,
            bundle_identity: claimed.to_string(),
            process_generation_evidence: "42".into(),
        };
        assert!(exact_identity_in_inventory(&grant, inventory).is_err());
    }
}

#[test]
fn windows_refused_package_does_not_make_a_classic_inventory_partial() {
    let (grant, mut inventory) = exact_fixture();
    inventory
        .refused
        .push(refused(PackageRefusal::NotStoreSigned));
    assert!(matches!(
        resolve_principal(&grant.bundle_identity.parse().unwrap(), &inventory),
        TargetResolution::Resolved(found) if found == grant
    ));
}

#[test]
fn windows_live_mints_package_principals_only_from_the_package_check() {
    let package = include_str!("package.rs")
        .split("#[cfg(test)]")
        .next()
        .unwrap();
    assert!(
        !package.contains("Principal::Packaged"),
        "the live package reader built a principal itself"
    );
    assert!(
        package.contains("verified.principal"),
        "the live package reader no longer takes the verified principal"
    );
    assert!(
        !package.contains(".package_fields("),
        "the live package reader used the family name instead of the full name"
    );
}
