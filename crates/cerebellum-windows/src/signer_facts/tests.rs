use super::*;
use crate::lock_image_file;

const ALGORITHMS: [CatalogAlgorithm; 2] = [CatalogAlgorithm::Sha256, CatalogAlgorithm::Sha1];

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
                catalog.catalog_namespace_writability()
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
                let normal = namespace.catalog_facts(&member, &catalog).unwrap();
                let crossed = catalog_facts(
                    &member,
                    &plain_namespace.provider_path,
                    &catalog.provider_path,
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
    use std::fs;
    use std::os::windows::fs::symlink_file;

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let root = fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("ck-catalog-locator-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let scratch = Scratch(root);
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
