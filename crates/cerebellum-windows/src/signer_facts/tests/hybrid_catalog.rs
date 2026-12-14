use super::*;
use held_catalog_probe::{signature_byte, unrelated_bytes};

#[test]
fn windows_hybrid_catalog_binds_cmd_and_notepad_to_the_wintrust_leaf() {
    use crate::image_status::{
        CERT_TRUST_IS_OFFLINE_REVOCATION, CERT_TRUST_REVOCATION_STATUS_UNKNOWN,
    };

    let system = crate::windows_system_directory().unwrap();
    for name in ["cmd.exe", "notepad.exe"] {
        let image = lock_image_file(&system.join(name)).unwrap();
        let namespace = image.device_namespace().unwrap();
        let matches = namespace.catalog_matches().unwrap();
        assert!(!matches.is_empty(), "{name} must have an indexed catalog");
        for member in matches {
            let catalog = member.catalog_namespace().unwrap();
            let expected = catalog_with(
                &member,
                &namespace.provider_path,
                &catalog.provider_path,
                None,
                ProviderState::reading,
            )
            .unwrap();
            let actual = namespace
                .catalog_facts(&member, &catalog)
                .unwrap_or_else(|error| {
                    panic!("{name}: held catalog proof did not read: {error:?}")
                });
            println!(
                "hybrid catalog {name}: held={}, name-based={}",
                status(&actual),
                status(&expected)
            );
            assert!(
                matches!(actual, AuthenticodeFacts::Signer(_)),
                "{name}: no hybrid signer: {actual:?}"
            );
            assert!(
                actual == expected,
                "{name}: different signer than name-based verification"
            );
            let root = namespace.catalog_microsoft_root(&member, &catalog).unwrap();
            let offline = CERT_TRUST_IS_OFFLINE_REVOCATION | CERT_TRUST_REVOCATION_STATUS_UNKNOWN;
            assert!(
                matches!(root, MicrosoftRootFacts::Chain { errors, microsoft_root: 0 } if errors & !offline == 0),
                "{name}: bound Microsoft-root reading unavailable: {root:?}"
            );
        }
    }
}

fn with_cmd_catalog(test: impl FnOnce(&LockedImageFile, &ImageNamespace<'_>, &[u8])) {
    let image =
        lock_image_file(&crate::windows_system_directory().unwrap().join("cmd.exe")).unwrap();
    let namespace = image.device_namespace().unwrap();
    let candidates = namespace.catalog_matches().unwrap();
    let member = candidates.first().expect("cmd.exe has a catalog");
    let catalog = member.catalog_namespace().unwrap();
    let bytes = catalog_bytes::read_catalog(member.catalog.file()).unwrap();
    test(&image, &catalog, &bytes);
}

fn leaf_fields(signer: BoundSigner<'_>) -> Option<SignerFields> {
    signer_fields(signer.primary, signer.leaf)
}

#[test]
fn windows_hybrid_catalog_refuses_a_binary_with_no_indexed_catalog() {
    let image = lock_image_file(&std::env::current_exe().unwrap()).unwrap();
    let namespace = image.device_namespace().unwrap();
    assert!(namespace.catalog_matches().unwrap().is_empty());

    let cmd = lock_image_file(&crate::windows_system_directory().unwrap().join("cmd.exe")).unwrap();
    let cmd_namespace = cmd.device_namespace().unwrap();
    let mut candidate = cmd_namespace
        .catalog_matches()
        .unwrap()
        .into_iter()
        .next()
        .expect("cmd.exe has a catalog");
    // Simulate an index nominating the held catalog for the unlisted image.
    candidate.image = &image;
    let catalog = candidate.catalog_namespace().unwrap();
    let refused = namespace
        .catalog_facts(&candidate, &catalog)
        .expect_err("an unlisted binary was accepted for a held catalog");
    assert_eq!(
        refused.to_string(),
        "catalog CTL does not list the held member digest"
    );
}

#[test]
fn windows_hybrid_catalog_refuses_crossed_member() {
    with_cmd_catalog(|image, catalog, _| {
        let matches = image.device_namespace().unwrap();
        let ids = matches
            .catalog_matches()
            .unwrap()
            .iter()
            .map(|candidate| file_identity(candidate.catalog.file()).unwrap())
            .collect();
        let (_, other_bytes) = unrelated_bytes("cmd.exe", &ids);
        // The provider path still names a catalog that WinTrust can verify
        // for cmd.exe. It cannot supply membership missing from the held bytes.
        let refused = catalog_from_bytes(image, &catalog.provider_path, &other_bytes, leaf_fields)
            .expect_err("crossed member was accepted");
        assert_eq!(
            refused.to_string(),
            "catalog CTL does not list the held member digest"
        );
    });
}

#[test]
fn windows_hybrid_catalog_refuses_one_flipped_signature_byte() {
    with_cmd_catalog(|image, _, bytes| {
        let mut tampered = bytes.to_vec();
        tampered[signature_byte(bytes).unwrap()] ^= 1;
        let refused = catalog_bytes::prove(&tampered, image)
            .err()
            .expect("flipped signature was accepted");
        assert_eq!(
            refused.raw_os_error(),
            Some(0xC000_A000u32 as i32),
            "unexpected signature check outcome: {refused:?}"
        );
    });
}

#[test]
fn windows_hybrid_catalog_does_not_substitute_a_named_catalog_for_pe_bytes() {
    with_cmd_catalog(|image, catalog, _| {
        let pe = catalog_bytes::read_catalog(image.file()).unwrap();
        assert!(pe.starts_with(b"MZ"));
        assert!(
            catalog_from_bytes(image, &catalog.provider_path, &pe, leaf_fields).is_err(),
            "PE bytes were accepted as the held catalog"
        );
    });
}

#[test]
fn windows_hybrid_catalog_refuses_wrong_usage_oid() {
    with_cmd_catalog(|image, _, bytes| {
        // Change the last arc of the catalog-list usage without shifting any
        // encoded lengths. The list remains decodable but is no longer a catalog list.
        let usage_oid = [
            0x06, 0x0a, 0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x0c, 0x01, 0x01,
        ];
        let positions: Vec<_> = bytes
            .windows(usage_oid.len())
            .enumerate()
            .filter_map(|(offset, value)| {
                (value == usage_oid).then_some(offset + usage_oid.len() - 1)
            })
            .collect();
        assert!(!positions.is_empty(), "catalog-list usage fixture");
        let mut changed = bytes.to_vec();
        for end in positions {
            changed[end] = 0x09;
        }
        let refused = catalog_bytes::prove(&changed, image)
            .err()
            .expect("wrong usage was accepted");
        assert_eq!(
            refused.to_string(),
            "catalog CTL lacks catalog-list usage",
            "did not reject wrong usage before signature verification"
        );
    });
}

#[test]
fn windows_hybrid_catalog_requires_equal_leaves_in_full() {
    assert!(same_leaf_der(
        b"same certificate DER",
        b"same certificate DER"
    ));
    assert!(
        !same_leaf_der(b"same certificate DER", b"same certificate DER2"),
        "different full leaf DER was accepted"
    );
    assert!(
        !same_leaf_der(b"same certificate DER", b"same certificate DeR"),
        "different leaf DER was accepted"
    );
}

#[test]
fn windows_hybrid_catalog_refuses_a_different_wintrust_leaf() {
    let system = crate::windows_system_directory().unwrap();
    let image = lock_image_file(&system.join("cmd.exe")).unwrap();
    let namespace = image.device_namespace().unwrap();
    let members = namespace.catalog_matches().unwrap();
    assert!(!members.is_empty(), "cmd.exe must have an indexed catalog");
    let mut catalogs = Vec::new();
    for member in &members {
        let catalog = member.catalog_namespace().unwrap();
        let bytes = catalog_bytes::read_catalog(member.catalog.file()).unwrap();
        let proof = catalog_bytes::prove(&bytes, &image).unwrap();
        let hash = crate::identity::hash_der(&proof.leaf_der).unwrap();
        println!(
            "hybrid catalog cmd.exe: {} leaf DER SHA-256={}",
            catalog.provider_path.display(),
            hash.iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        catalogs.push((catalog, proof));
    }

    // A crossed catalog must verify the same digest, not fail for a different
    // hash algorithm before reaching the provider-leaf comparison.
    let crossed = catalogs.iter().enumerate().find_map(|(x, (_, held))| {
        (x + 1..catalogs.len())
            .find(|&y| {
                let provider = &catalogs[y].1;
                held.digest == provider.digest && held.leaf_der != provider.leaf_der
            })
            .map(|y| (x, y))
    });
    let result = if let Some((x, y)) = crossed {
        let (provider, proof) = catalogs.swap_remove(y);
        let held = &catalogs[x].0;
        println!(
            "hybrid catalog cmd.exe: held={}, provider={}",
            held.provider_path.display(),
            provider.provider_path.display()
        );
        assert_eq!(
            catalog_from_proof(&image, &provider.provider_path, proof, |_| Some(())).unwrap(),
            CatalogReading::Value(()),
            "provider catalog must pass with its own leaf"
        );
        let bytes = catalog_bytes::read_catalog(held.image.file()).unwrap();
        catalog_from_bytes(&image, &provider.provider_path, &bytes, |_| Some(())).unwrap()
    } else {
        println!("hybrid catalog cmd.exe: no same-digest catalog pair with different leaves; substituting only the expected DER");
        let (catalog, mut proof) = catalogs.swap_remove(0);
        let bytes = catalog_bytes::read_catalog(catalog.image.file()).unwrap();
        assert_eq!(
            catalog_from_bytes(&image, &catalog.provider_path, &bytes, |_| Some(())).unwrap(),
            CatalogReading::Value(()),
            "WinTrust must supply a bindable signer before testing a different expected leaf"
        );
        proof.leaf_der[0] ^= 1;
        catalog_from_proof(&image, &catalog.provider_path, proof, |_| Some(())).unwrap()
    };
    assert_eq!(
        result,
        CatalogReading::Unavailable,
        "a different WinTrust leaf escaped the provider-leaf comparison"
    );
}

#[test]
fn windows_hybrid_catalog_refuses_wintrust_failure_after_byte_proof() {
    with_cmd_catalog(|image, _, bytes| {
        let proof = catalog_bytes::prove(bytes, image).expect("the byte proof must pass first");
        assert!(!proof.leaf_der.is_empty());
        let scratch = Scratch::new("missing-hybrid-provider-input");
        let missing = scratch.0.join("absent.cat");
        let result = catalog_from_bytes(image, &missing, bytes, leaf_fields).unwrap();
        println!("hybrid catalog with missing provider catalog: {result:?}");
        assert!(
            matches!(result, CatalogReading::Status(code) if code != 0),
            "WinTrust failure after a valid held-byte proof was not surfaced"
        );
    });
}

#[test]
fn windows_hybrid_catalog_refuses_two_message_signers() {
    with_cmd_catalog(|image, _, bytes| {
        let duplicate = duplicate_primary_signer(bytes);
        let refused = catalog_bytes::prove(&duplicate, image)
            .err()
            .expect("two signers were accepted");
        assert_eq!(
            refused.to_string(),
            "catalog message does not have exactly one signer"
        );
    });
}

fn duplicate_primary_signer(bytes: &[u8]) -> Vec<u8> {
    // Copy one already signed SignerInfo into the SET OF signers. This edits
    // only the message envelope; it neither signs new content nor changes trust.
    let (tag, outer, trailing) = take_der(bytes);
    assert_eq!(tag, 0x30, "PKCS#7 ContentInfo sequence");
    let (tag, _, explicit) = take_der(outer);
    assert_eq!(tag, 0x06, "signedData OID");
    let prefix = &outer[..outer.len() - explicit.len()];
    let (tag, explicit, remainder) = take_der(explicit);
    assert_eq!(tag, 0xa0, "signedData wrapped as [0] EXPLICIT");
    assert!(remainder.is_empty());
    let (tag, body, remainder) = take_der(explicit);
    assert_eq!(tag, 0x30, "SignedData sequence");
    assert!(remainder.is_empty());

    let mut tail = body;
    let (before_signers, signers) = loop {
        let (tag, value, remainder) = take_der(tail);
        if remainder.is_empty() {
            assert_eq!(tag, 0x31, "last SignedData field is signerInfos");
            break (&body[..body.len() - tail.len()], value);
        }
        tail = remainder;
    };
    let (tag, _, remainder) = take_der(signers);
    assert_eq!(tag, 0x30, "one SignerInfo sequence");
    assert!(
        remainder.is_empty(),
        "the fixture has one signer before editing"
    );
    let duplicate = der(0x31, &[signers, signers].concat());
    let body = der(0x30, &[before_signers, &duplicate].concat());
    let explicit = der(0xa0, &body);
    [
        der(0x30, &[prefix, &explicit].concat()).as_slice(),
        trailing,
    ]
    .concat()
}

fn take_der(bytes: &[u8]) -> (u8, &[u8], &[u8]) {
    let (tag, len) = (bytes[0], bytes[1] as usize);
    let (start, len) = if len < 128 {
        (2, len)
    } else {
        let count = len - 128;
        assert!(
            (1..=4).contains(&count),
            "short definite lengths in the test catalog"
        );
        let len = bytes[2..2 + count]
            .iter()
            .fold(0, |n, byte| (n << 8) | usize::from(*byte));
        (2 + count, len)
    };
    let (value, remainder) = bytes[start..].split_at(len);
    (tag, value, remainder)
}

fn der(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut bytes = vec![tag];
    if value.len() < 128 {
        bytes.push(value.len() as u8);
    } else {
        let length = value.len().to_be_bytes();
        let first = length.iter().position(|&byte| byte != 0).unwrap();
        bytes.push(0x80 | (length.len() - first) as u8);
        bytes.extend_from_slice(&length[first..]);
    }
    bytes.extend_from_slice(value);
    bytes
}
