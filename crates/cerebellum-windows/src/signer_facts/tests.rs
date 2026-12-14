use super::*;
use crate::lock_image_file;
use std::fs;

mod held_catalog_probe;
mod hybrid_catalog;
mod legacy_catalog;

use legacy_catalog::{catalog_with, CatalogContext};

const ALGORITHMS: [CatalogAlgorithm; 2] = [CatalogAlgorithm::Sha256, CatalogAlgorithm::Sha1];

struct Scratch(PathBuf);

impl Scratch {
    fn new(purpose: &str) -> Self {
        let path = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("ck-catalog-{purpose}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn windows_held_catalog_blocks_rename_and_replacement() {
    let root = Scratch::new("share");
    let folder = root.0.join("catalogs");
    std::fs::create_dir(&folder).unwrap();
    let original = folder.join("fixture.cat");
    let moved = folder.join("moved.cat");
    let replacement = root.0.join("other.cat");
    std::fs::write(&original, b"fixture catalog").unwrap();
    std::fs::write(&replacement, b"replacement").unwrap();

    let catalog = open_catalog(&original).unwrap();
    let namespace = catalog.device_namespace().unwrap();
    assert!(
        std::fs::rename(&original, &moved).is_err(),
        "held catalog could be renamed"
    );
    assert!(
        std::fs::rename(&replacement, &original).is_err(),
        "held catalog could be replaced"
    );
    let moved_folder = root.0.join("moved-catalogs");
    assert!(
        std::fs::rename(&folder, &moved_folder).is_err(),
        "held catalog parent could be renamed"
    );
    namespace.recheck_provider_file().unwrap();
    drop(namespace);
    drop(catalog);

    // The same operations succeed without the handles, so a refusal is not an ACL artifact.
    std::fs::rename(&original, &moved).unwrap();
    std::fs::rename(&moved, &original).unwrap();
    std::fs::rename(&replacement, &original).unwrap();
    std::fs::rename(&folder, &moved_folder).unwrap();
}

#[test]
fn windows_catalog_provider_path_must_name_the_walked_file() {
    let root = Scratch::new("provider");
    let first = root.0.join("first.cat");
    let second = root.0.join("second.cat");
    for path in [&first, &second] {
        std::fs::write(path, b"same bytes, different objects").unwrap();
    }
    let catalog = open_catalog(&first).unwrap();
    let mut namespace = catalog.device_namespace().unwrap();
    namespace.recheck_provider_file().unwrap();
    namespace.provider_path = second;
    assert!(
        namespace.recheck_provider_file().is_err(),
        "different provider file ID admitted"
    );
}

#[test]
fn windows_catalog_trace_only_names_system_catroot_files() {
    let system = Path::new(r"D:\Windows\System32");
    let allowed = r"D:\WINDOWS\system32\CatRoot\{F750E6C3-38EE-11D1-85E5-00C04FC295EE}\fixture.CAT";
    assert_eq!(
        system_catroot_path(&format!(r"\\?\{allowed}"), system),
        Some(Path::new(allowed))
    );
    for denied in [
        r"\\?\D:\Users\fixture\CatRoot\group\private.cat",
        r"\\?\D:\Windows\System32\CatRoot2\group\fixture.cat",
        r"\\?\D:\Windows\System32\CatRoot\group\fixture.txt",
        r"\\?\C:\Windows\System32\CatRoot\group\fixture.cat",
    ] {
        assert!(system_catroot_path(denied, system).is_none());
    }
}

#[test]
fn windows_wintrust_verifies_a_catalog_with_namespace_handles_held() {
    use crate::image_namespace::diagnostics::filtered_writability;
    use crate::writability::namespace_diagnostics::browser_impersonation_token;
    use crate::writability::InstallWritability::NotWritable;

    let image =
        lock_image_file(&crate::windows_system_directory().unwrap().join("cmd.exe")).unwrap();
    let namespace = image.device_namespace().unwrap();
    let filtered = browser_impersonation_token().unwrap();
    assert_eq!(
        filtered_writability(&namespace, &filtered, true),
        NotWritable
    );
    let candidates = namespace.catalog_matches().unwrap();
    assert!(
        !candidates.is_empty(),
        "cmd.exe must have an indexed catalog"
    );
    for member in candidates {
        let catalog = member.catalog_namespace().unwrap();
        assert_eq!(
            filtered_writability(&catalog, &filtered, false),
            NotWritable
        );
        let facts = namespace.catalog_facts(&member, &catalog).unwrap();
        assert!(
            matches!(facts, AuthenticodeFacts::Signer(_)),
            "WinTrust did not verify the held catalog: {facts:?}"
        );
    }
}

#[test]
fn windows_wintrust_ignores_pc_catalog_context_for_membership() {
    assert!(
        !include_str!("../signer_facts.rs").contains("pcCatalogContext"),
        "only the test provider may supply a catalog context"
    );
    let system = crate::windows_system_directory().unwrap();
    for member_name in ["cmd.exe", "notepad.exe"] {
        let image = lock_image_file(&system.join(member_name)).unwrap();
        let namespace = image.device_namespace().unwrap();
        let matches = namespace.catalog_matches().unwrap();
        assert!(!matches.is_empty(), "{member_name}: no indexed catalog");
        let ids: HashSet<_> = matches
            .iter()
            .map(|m| file_identity(m.catalog.file()).unwrap())
            .collect();
        let (other_name, wrong_context) = unrelated_catalog(member_name, &ids);
        for member in matches {
            let catalog = member.catalog_namespace().unwrap();
            let context = CatalogContext::from_file(&member.catalog).unwrap();
            let correct = catalog_with(
                &member,
                &namespace.provider_path,
                &catalog.provider_path,
                Some(&context),
                ProviderState::reading,
            )
            .unwrap();
            // Compare only the catalog input selection; both verification
            // calls use the same provider flags and signer projection.
            let named = catalog_with(
                &member,
                &namespace.provider_path,
                &catalog.provider_path,
                None,
                ProviderState::reading,
            )
            .unwrap();
            // Keep the correct filename while supplying an unrelated certificate trust list.
            // A matching signer demonstrates that the context does not bind membership.
            let crossed = catalog_with(
                &member,
                &namespace.provider_path,
                &catalog.provider_path,
                Some(&wrong_context),
                ProviderState::reading,
            )
            .unwrap();
            println!(
                "held catalog {member_name}: correct={}, by name={}, crossed with {other_name}={}",
                status(&correct),
                status(&named),
                status(&crossed)
            );
            assert!(
                matches!(correct, AuthenticodeFacts::Signer(_)),
                "WinTrust did not verify the held catalog's membership and chain: {correct:?}"
            );
            assert!(
                correct == named,
                "the held and named catalog signer readings differ"
            );
            assert!(
                crossed == named,
                "WinTrust no longer returns the named catalog's signer with an unrelated CTL: {}",
                status(&crossed)
            );
        }
    }
}

fn unrelated_catalog(
    member_name: &str,
    ids: &HashSet<crate::FileIdentity>,
) -> (&'static str, CatalogContext) {
    for (other_name, path) in built_in_paths() {
        if other_name == member_name || !path.try_exists().unwrap() {
            continue;
        }
        let other = lock_image_file(&path).unwrap();
        let other_namespace = other.device_namespace().unwrap();
        let members = other_namespace.catalog_matches().unwrap();
        if let Some(wrong) = members
            .iter()
            .find(|m| !ids.contains(&file_identity(m.catalog.file()).unwrap()))
        {
            let context = CatalogContext::from_file(&wrong.catalog).unwrap_or_else(|err| {
                panic!("{other_name} CTL decode: {err} ({:?})", err.raw_os_error())
            });
            return (other_name, context);
        }
    }
    panic!("{member_name}: the built-in fixtures must include an unrelated catalog");
}

fn built_in_paths() -> Vec<(&'static str, PathBuf)> {
    let system = crate::windows_system_directory().unwrap();
    let windows = system.parent().unwrap();
    vec![
        ("notepad.exe", system.join("notepad.exe")),
        ("explorer.exe", windows.join("explorer.exe")),
        ("mspaint.exe", system.join("mspaint.exe")),
        ("cmd.exe", system.join("cmd.exe")),
        (
            "SystemSettings.exe",
            windows.join(r"ImmersiveControlPanel\SystemSettings.exe"),
        ),
        ("kernel32.dll", system.join("kernel32.dll")),
        ("ntdll.dll", system.join("ntdll.dll")),
    ]
}

#[test]
fn windows_signer_reports_native_protected_path_diagnostics() {
    use crate::image_namespace::diagnostics::{filtered_writability, trace_image};
    use crate::writability::namespace_diagnostics::{browser_impersonation_token, trace_token};
    use crate::writability::InstallWritability::NotWritable;

    trace_token();
    let filtered = browser_impersonation_token().expect("the browser's medium-integrity token");
    let mut cmd_admitted = false;
    for (name, path) in built_in_paths() {
        if !path.try_exists().unwrap() {
            println!("protected-path {name}: missing");
            continue;
        }
        let file = lock_image_file(&path).unwrap();
        let image_access = trace_image(name, &file, &filtered);
        let namespace = file.device_namespace().unwrap();
        let matches = namespace.catalog_matches().unwrap();
        let mut protected_catalogs = true;
        for (index, member) in matches.iter().enumerate() {
            let catalog = member.catalog_namespace().unwrap();
            let result = filtered_writability(&catalog, &filtered, false);
            println!(
                "protected-path {name} catalog {index}: current={:?} chrome-filtered={result:?}",
                catalog
                    .catalog_namespace_access(
                        &crate::writability::DesktopAclToken::current().unwrap()
                    )
                    .measured_writability()
            );
            protected_catalogs &= result == NotWritable;
        }
        let admitted = image_access == Some(NotWritable) && protected_catalogs;
        println!("protected-path {name}: chrome-filtered namespaces admitted={admitted}");
        if name == "cmd.exe" {
            cmd_admitted = admitted;
        }
    }
    assert!(
        cmd_admitted,
        "filtered token could not admit System32 cmd.exe and its catalog paths"
    );
}

#[test]
fn windows_catalog_no_match_and_sha1_digest_are_reported_natively() {
    let image = lock_image_file(&std::env::current_exe().unwrap()).unwrap();
    for (algorithm, expected_bytes) in ALGORITHMS.into_iter().zip([32, 20]) {
        let admin = CatalogAdmin::open(algorithm).unwrap();
        let hash = admin.hash(&image, algorithm).unwrap();
        assert_eq!(hash.len(), expected_bytes, "{algorithm:?}");
        assert!(
            catalog_matches(&image, &[algorithm]).is_ok_and(|matches| matches.is_empty()),
            "{algorithm:?}: unsigned test image did not report ERROR_NOT_FOUND"
        );
    }
}

#[test]
fn windows_catalog_enumerates_all_matches_and_deduplicates_by_held_file_id() {
    let mut saw_shared_catalog = false;
    for (name, path) in built_in_paths() {
        if !path.try_exists().unwrap() {
            println!("catalog-count {name}: missing");
            continue;
        }
        let file = lock_image_file(&path).unwrap();
        let mut expected_unique = Vec::new();
        let mut raw_matches = 0;
        for algorithm in ALGORITHMS {
            let admin = CatalogAdmin::open(algorithm).unwrap();
            let hash = admin.hash(&file, algorithm).unwrap();
            // Independent first-entry reading: pass a null previous-catalog
            // pointer, as documented for the first match, and copy its path.
            let raw = unsafe {
                CryptCATAdminEnumCatalogFromHash(
                    admin.0,
                    hash.as_ptr(),
                    hash.len() as u32,
                    0,
                    null_mut(),
                )
            };
            let expected = (raw != 0).then(|| Catalog(&admin, raw).path().unwrap());
            let mut current = admin.next(&hash, None).unwrap();
            assert_eq!(
                current.as_ref().map(|entry| entry.path().unwrap()),
                expected
            );
            let mut count = 0;
            while let Some(entry) = current {
                count += 1;
                assert!(
                    count <= 128,
                    "catalog enumeration did not end for {name}, {algorithm:?}"
                );
                let catalog = open_catalog(&entry.path().unwrap()).unwrap();
                let id = file_identity(catalog.file()).unwrap();
                if !expected_unique.contains(&id) {
                    expected_unique.push(id);
                }
                current = admin.next(&hash, Some(entry)).unwrap();
            }
            println!("catalog-count {name} {algorithm:?}: {count}");
            assert_eq!(count > 0, expected.is_some());
            raw_matches += count;
        }
        let deduplicated: Vec<_> = file
            .device_namespace()
            .unwrap()
            .catalog_matches()
            .unwrap()
            .iter()
            .map(|member| file_identity(member.catalog.file()).unwrap())
            .collect();
        assert_eq!(deduplicated, expected_unique, "catalog file IDs for {name}");
        saw_shared_catalog |= raw_matches > expected_unique.len();
    }
    assert!(
        saw_shared_catalog,
        "no installed catalog matched both algorithms"
    );
}

#[test]
fn windows_embedded_wintrust_status_follows_handle_not_path() {
    let Some(signed_path) = std::env::var_os("CK_WINDOWS_BROWSER_CHROME").map(PathBuf::from) else {
        println!("skipped embedded binding: CK_WINDOWS_BROWSER_CHROME is not set");
        return;
    };
    let plain_path = std::env::current_exe().unwrap();
    let signed = lock_image_file(&signed_path).unwrap();
    let plain = lock_image_file(&plain_path).unwrap();
    let signed_namespace = signed.device_namespace().unwrap();
    let plain_namespace = plain.device_namespace().unwrap();
    let volume = signed_namespace.volume().unwrap();
    assert!(volume.fixed_local && matches!(volume.filesystem.as_str(), "NTFS" | "ReFS"));
    let signed_status = embedded(&signed, &signed_path).unwrap();
    let plain_status = embedded(&plain, &plain_path).unwrap();
    assert_eq!(plain_status, AuthenticodeFacts::EmbeddedAbsent);
    assert_ne!(
        signed_status, plain_status,
        "the fixture lacks a detectable embedded signature"
    );
    assert_eq!(
        signed_namespace.embedded_facts().unwrap(),
        signed_status,
        "provider did not accept the signed fixture's device path"
    );
    assert_eq!(
        plain_namespace.embedded_facts().unwrap(),
        plain_status,
        "provider did not accept the unsigned fixture's device path"
    );
    let reported_signed = embedded(&signed, &plain_namespace.provider_path).unwrap();
    let reported_plain = embedded(&plain, &signed_namespace.provider_path).unwrap();
    println!(
        "embedded binding: signed={}, unsigned={}; crossed={}, {}",
        status(&signed_status),
        status(&plain_status),
        status(&reported_signed),
        status(&reported_plain)
    );
    assert_eq!(
        reported_signed, signed_status,
        "WinTrust changed its signed-handle decision with another file's path"
    );
    assert_eq!(
        reported_plain, plain_status,
        "WinTrust changed its unsigned-handle decision with another file's path"
    );
}

#[test]
fn windows_catalog_wintrust_status_follows_member_handle_not_path() {
    let plain = lock_image_file(&std::env::current_exe().unwrap()).unwrap();
    let plain_namespace = plain.device_namespace().unwrap();
    let mut tried = 0;
    for (_, path) in built_in_paths() {
        if !path.try_exists().unwrap() {
            continue;
        }
        let image = lock_image_file(&path).unwrap();
        let namespace = image.device_namespace().unwrap();
        for algorithm in ALGORITHMS {
            for member in catalog_matches(&image, &[algorithm]).unwrap() {
                let catalog = member.catalog_namespace().unwrap();
                let context = CatalogContext::from_file(&member.catalog).unwrap();
                let normal = catalog_with(
                    &member,
                    &namespace.provider_path,
                    &catalog.provider_path,
                    Some(&context),
                    ProviderState::reading,
                )
                .unwrap();
                let crossed = catalog_with(
                    &member,
                    &plain_namespace.provider_path,
                    &catalog.provider_path,
                    Some(&context),
                    ProviderState::reading,
                )
                .unwrap();
                assert_eq!(normal, crossed, "catalog provider changed its decision with another file's path: {path:?}, {algorithm:?}");
                println!(
                    "catalog binding {path:?} {algorithm:?}: {}",
                    status(&normal)
                );
                tried += 1;
            }
        }
    }
    assert!(
        tried > 0,
        "no installed catalog fixture for either algorithm"
    );
}

#[test]
fn windows_catalog_locator_refuses_a_link_to_a_different_file_path() {
    use std::os::windows::fs::symlink_file;
    let scratch = Scratch::new("locator");
    let real = scratch.0.join("fixture.cat");
    let link = scratch.0.join("alias.cat");
    fs::write(&real, b"catalog locator fixture").unwrap();
    symlink_file(&real, &link).unwrap();
    assert!(open_catalog(&real).is_ok());
    assert_eq!(
        open_catalog(&link).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

fn status(facts: &AuthenticodeFacts) -> String {
    match facts {
        AuthenticodeFacts::Signer(_) => "signer observed".into(),
        AuthenticodeFacts::EmbeddedAbsent => "no embedded signature".into(),
        AuthenticodeFacts::Status(raw) => format!("status {raw:#010x}"),
        AuthenticodeFacts::SignerUnavailable => "signer unavailable".into(),
    }
}
