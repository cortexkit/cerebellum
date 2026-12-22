use cerebellum_bridge_protocol::peer_trailer_v2::{
    append, has_trailer_marker, verify, KeyId, LookupRefusal, PeerRole, Refusal, SignError,
    Truncate, VerifyError,
};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::BTreeSet,
    fs,
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::LazyLock,
};

const LINUX: &str = "x86_64-unknown-linux-gnu";
const WINDOWS: &str = "x86_64-pc-windows-msvc";
const WINDOWS_ARM: &str = "aarch64-pc-windows-msvc";
const DOMAIN: &[u8] = b"cortexkit-peer-check/v2\0";
const KEY_ID: &str = "signer-1";

/// A `CKPEER01` trailer as an earlier release wrote it. That format was signed by
/// OpenSSL here, and no code in this repository can write it any more.
const OLD_TRAILER: &str = "0a6365726562656c6c756d17616172636836342d70632d77696e646f77732d6d7376630b34322e302e302d72632e311bc86310ea6a6cc3ed10d90f492268d062d1565d126a7e565ae0d1a8c4d253301ab0fe457b50b3af8af78e8df68db282f8d74441626666df8cd1efff1130aa57a75619256dc37a2db4ac31bba775076b98f9e11212c0a7dd3c24a945c4c3c8004f000000434b504545523031";

fn with_old_trailer(mut image: Vec<u8>) -> Vec<u8> {
    image.extend(unhex(OLD_TRAILER));
    image
}

/// Public test keys, copied from the signed key list named `roles` in the other
/// implementation's `fleet-keys-v1-vectors.json`. That file isn't in this
/// repository. Its SHA-256 is
/// `0d7fa5388606c8ae6a6c141bf6ac00292039d687305f25afb03a872074e7e998`, and the
/// trailer fixture records the same value. `peer-1` is retired, `peer-3` active.
const PEER_1: &str = "ca22a31a1d762bd96ca1647edecda94d3d9858032ce431ac4b77f29d5b1b4d8a";
const PEER_3: &str = "1194e94b7bfe638b761b7a8581dda4439c512460288cda3471031c32da05713d";

#[derive(Deserialize)]
struct Examples {
    vectors_sha256: String,
    list: String,
    cases: Vec<Example>,
}

#[derive(Deserialize)]
struct Example {
    name: String,
    role: String,
    target: String,
    file_hex: String,
    expected: String,
}

/// These files come from an independent implementation of the format, so they
/// catch a misreading that this crate's signer and verifier share.
#[test]
fn independently_signed_examples_give_the_expected_verdicts() {
    let examples: Examples =
        serde_json::from_str(include_str!("fixtures/peer-trailer-v2.json")).unwrap();
    assert_eq!(
        examples.vectors_sha256,
        "0d7fa5388606c8ae6a6c141bf6ac00292039d687305f25afb03a872074e7e998"
    );
    assert_eq!(examples.list, "roles");
    assert_eq!(examples.cases.len(), 49);

    let mut wrong = Vec::new();
    for case in &examples.cases {
        let result = verify(
            &mut Cursor::new(unhex(&case.file_hex)),
            case.role.parse().unwrap(),
            &case.target,
            |key_id| match key_id.as_str() {
                "peer-1" => Ok(public_key(PEER_1)),
                "peer-2" => Err(LookupRefusal::CompromisedKey),
                "peer-3" => Ok(public_key(PEER_3)),
                _ => Err(LookupRefusal::UnknownKey),
            },
        );
        let verdict = match result {
            Ok(key_id) => {
                let signer = if case.name.starts_with("peer-1/") {
                    "peer-1"
                } else {
                    "peer-3"
                };
                assert_eq!(key_id.as_str(), signer, "{}", case.name);
                "allow"
            }
            Err(VerifyError::Refused(refusal)) => refusal.as_str(),
            Err(VerifyError::Read(error)) => panic!("{}: {error}", case.name),
        };
        if verdict != case.expected {
            wrong.push(format!("{}: {verdict}, not {}", case.name, case.expected));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

fn public_key(hex: &str) -> VerifyingKey {
    VerifyingKey::from_bytes(&unhex(hex).try_into().unwrap()).unwrap()
}

fn unhex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

// A minimal PE32+ image: DOS header, PE signature, COFF header, optional header
// with sixteen data directories, one section header without data, and more bytes.
// The field positions are written out so that they don't depend on the parser.
const PE_AT: usize = 64;
const OPTIONAL_LEN_AT: usize = PE_AT + 20;
const OPTIONAL_AT: usize = PE_AT + 24;
const CHECKSUM_AT: usize = OPTIONAL_AT + 64;
const DIRECTORY_COUNT_AT: usize = OPTIONAL_AT + 108;
const SECURITY_AT: usize = OPTIONAL_AT + 144;
const HEADERS_END: usize = OPTIONAL_AT + 240;
const SECTION_AT: usize = HEADERS_END + 40;

fn pe_image(extra_len: usize) -> Vec<u8> {
    let mut image = vec![0; SECTION_AT];
    image[..2].copy_from_slice(b"MZ");
    put_u32(&mut image, 60, PE_AT as u32);
    image[PE_AT..PE_AT + 4].copy_from_slice(b"PE\0\0");
    image[PE_AT + 4..PE_AT + 6].copy_from_slice(&0x8664u16.to_le_bytes());
    image[PE_AT + 6] = 1;
    image[OPTIONAL_LEN_AT..OPTIONAL_LEN_AT + 2].copy_from_slice(&240u16.to_le_bytes());
    image[OPTIONAL_AT..OPTIONAL_AT + 2].copy_from_slice(&0x20bu16.to_le_bytes());
    put_u32(&mut image, CHECKSUM_AT, 0x1234_5678);
    put_u32(&mut image, DIRECTORY_COUNT_AT, 16);
    image[HEADERS_END..HEADERS_END + 5].copy_from_slice(b".text");
    image.extend((0..extra_len).map(|index| index as u8 | 1));
    image
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn set_security_entry(bytes: &mut [u8], offset: u32, size: u32) {
    put_u32(bytes, SECURITY_AT, offset);
    put_u32(bytes, SECURITY_AT + 4, size);
}

/// Do what Authenticode signing does to a file: rewrite the checksum and the
/// security entry, and add the certificate table at the end.
fn with_certificate_table(mut signed: Vec<u8>, size: usize) -> Vec<u8> {
    let offset = signed.len() as u32;
    set_security_entry(&mut signed, offset, size as u32);
    put_u32(&mut signed, CHECKSUM_AT, 0xdead_beef);
    signed.extend(vec![0xc5; size]);
    signed
}

/// The Windows digest computed another way: remove the fields, then hash.
fn windows_digest(image: &[u8]) -> [u8; 32] {
    let mut covered = image.to_vec();
    covered.drain(SECURITY_AT..SECURITY_AT + 8);
    covered.drain(CHECKSUM_AT..CHECKSUM_AT + 4);
    Sha256::digest(covered).into()
}

/// Deriving the key pair takes about as long as a check in a debug build, so the
/// tests do it once.
fn key() -> SigningKey {
    static KEY: LazyLock<SigningKey> = LazyLock::new(|| SigningKey::from_bytes(&[17; 32]));
    KEY.clone()
}

fn payload(fields: [&[u8]; 4], digest: [u8; 32]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for field in fields {
        bytes.push(field.len() as u8);
        bytes.extend_from_slice(field);
    }
    bytes.extend_from_slice(&digest);
    bytes
}

/// Add a validly signed trailer without any of the signer's checks or padding.
fn with_trailer(image: &[u8], payload: &[u8]) -> Vec<u8> {
    let signature = key().sign(&[DOMAIN, payload].concat());
    let mut bytes = image.to_vec();
    bytes.extend_from_slice(payload);
    bytes.extend_from_slice(&signature.to_bytes());
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"CKPEER02");
    bytes
}

fn signed(image: Vec<u8>, target: &str) -> Vec<u8> {
    let mut image = Cursor::new(image);
    append(&mut image, &key(), KEY_ID, PeerRole::Host, target, "1.0").unwrap();
    image.into_inner()
}

fn known_key(_: &KeyId) -> Result<VerifyingKey, LookupRefusal> {
    Ok(key().verifying_key())
}

fn verdict(result: Result<KeyId, VerifyError>) -> Result<KeyId, Refusal> {
    result.map_err(|error| match error {
        VerifyError::Refused(refusal) => refusal,
        VerifyError::Read(error) => panic!("unexpected read failure: {error}"),
    })
}

fn check(bytes: &[u8], target: &str) -> Result<KeyId, Refusal> {
    verdict(verify(
        &mut Cursor::new(bytes),
        PeerRole::Host,
        target,
        known_key,
    ))
}

#[track_caller]
fn assert_accepted(bytes: &[u8], target: &str) {
    assert_eq!(check(bytes, target).unwrap().as_str(), KEY_ID);
}

/// The file must be refused for this reason without a key lookup.
#[track_caller]
fn assert_refused_early(bytes: &[u8], target: &str, refusal: Refusal, case: &str) {
    let lookups = Cell::new(0);
    let result = verify(&mut Cursor::new(bytes), PeerRole::Host, target, |key_id| {
        lookups.set(lookups.get() + 1);
        known_key(key_id)
    });
    assert_eq!(verdict(result), Err(refusal), "{case}");
    assert_eq!(lookups.get(), 0, "{case}: the key was looked up");
}

#[test]
fn signer_writes_the_documented_bytes_for_every_target_and_padding() {
    let mut paddings = BTreeSet::new();
    for extra_len in 32..40 {
        let image = pe_image(extra_len);
        for target in [WINDOWS, WINDOWS_ARM, LINUX] {
            let fields = [KEY_ID, "host", target, "1.0"].map(str::as_bytes);
            let mut padded = image.clone();
            let digest = if target == LINUX {
                Sha256::digest(&image).into()
            } else {
                while !(padded.len() + payload(fields, [0; 32]).len() + 76).is_multiple_of(8) {
                    padded.push(0);
                }
                paddings.insert(padded.len() - image.len());
                windows_digest(&padded)
            };
            let bytes = signed(image.clone(), target);
            assert_eq!(bytes, with_trailer(&padded, &payload(fields, digest)));
            assert_accepted(&bytes, target);
        }
    }
    assert_eq!(paddings, (0..8).collect());
}

#[test]
fn other_windows_targets_use_the_plain_rule() {
    let target = "x86_64-pc-windows-gnu";
    let bytes = signed(b"not a PE image".to_vec(), target);
    assert_accepted(&bytes, target);
}

#[test]
fn authenticode_signing_after_the_trailer_keeps_it_valid() {
    for target in [WINDOWS, WINDOWS_ARM] {
        let bytes = signed(pe_image(40), target);
        let mut checksum = bytes.clone();
        put_u32(&mut checksum, CHECKSUM_AT, 0);
        assert_accepted(&checksum, target);
        for size in [8, 24, 1024 * 1024] {
            assert_accepted(&with_certificate_table(bytes.clone(), size), target);
        }
    }
}

#[test]
fn certificate_tables_outside_the_documented_shape_are_refused() {
    let bytes = signed(pe_image(40), WINDOWS);
    let end = bytes.len() as u32;
    let malformed = Refusal::TrailerMalformed;
    for size in [1, 7, 1024 * 1024 + 1, 1024 * 1024 + 8] {
        let table = with_certificate_table(bytes.clone(), size);
        assert_refused_early(&table, WINDOWS, malformed, &format!("table of {size}"));
    }

    let table = with_certificate_table(bytes.clone(), 24);
    let len = table.len() as u32;
    for (offset, size, refusal) in [
        (0, 0, Refusal::TrailerMissing),
        (0, 24, malformed),
        (0, len, malformed),
        (end, 0, malformed),
        (end, 16, malformed),
        (end, 32, malformed),
        (u32::MAX, 24, malformed),
        (u32::MAX - 7, 24, malformed),
        // This sum wraps to the file length in 32-bit arithmetic.
        (u32::MAX - 7, len + 8, malformed),
        (end, u32::MAX, malformed),
        (u32::MAX, u32::MAX, malformed),
        (end + 4, 20, malformed),
        // Well-formed tables that start elsewhere than the trailer's end.
        (end - 8, 32, Refusal::TrailerMissing),
        (end + 8, 16, Refusal::TrailerMissing),
        (8, len - 8, Refusal::TrailerMissing),
    ] {
        let mut moved = table.clone();
        set_security_entry(&mut moved, offset, size);
        let case = format!("offset {offset}, size {size}");
        assert_refused_early(&moved, WINDOWS, refusal, &case);
    }
}

#[test]
fn unusable_pe_headers_are_refused_even_under_a_valid_signature() {
    let edits: [(&str, usize, &[u8]); 14] = [
        ("MZ", 1, b"X"),
        ("PE signature", PE_AT + 3, b"X"),
        ("e_lfanew at the end", 60, &600u32.to_le_bytes()),
        ("e_lfanew past the end", 60, &0x0100_0000u32.to_le_bytes()),
        ("e_lfanew overflow", 60, &u32::MAX.to_le_bytes()),
        ("e_lfanew + 24 overflow", 60, &(u32::MAX - 23).to_le_bytes()),
        ("no optional header", OPTIONAL_LEN_AT, &0u16.to_le_bytes()),
        (
            "security entry cut off",
            OPTIONAL_LEN_AT,
            &151u16.to_le_bytes(),
        ),
        (
            "optional header past the end",
            OPTIONAL_LEN_AT,
            &u16::MAX.to_le_bytes(),
        ),
        // Longer than the image but not than the file: it reaches into the payload.
        (
            "optional header over the payload",
            OPTIONAL_LEN_AT,
            &330u16.to_le_bytes(),
        ),
        ("PE32", OPTIONAL_AT, &0x10bu16.to_le_bytes()),
        ("ROM image", OPTIONAL_AT, &0x107u16.to_le_bytes()),
        ("no directories", DIRECTORY_COUNT_AT, &0u32.to_le_bytes()),
        ("four directories", DIRECTORY_COUNT_AT, &4u32.to_le_bytes()),
    ];
    let fields = [KEY_ID, "host", WINDOWS, "1.0"].map(str::as_bytes);
    for (case, at, value) in edits {
        let mut image = pe_image(35);
        image[at..at + value.len()].copy_from_slice(value);
        let bytes = with_trailer(&image, &payload(fields, windows_digest(&image)));
        assert!(bytes.len().is_multiple_of(8) && bytes.len() < 600);
        assert!(OPTIONAL_AT + 330 > image.len() && OPTIONAL_AT + 330 < bytes.len());
        assert_refused_early(&bytes, WINDOWS, Refusal::TrailerMalformed, case);
    }

    // The smallest and largest header values that are still allowed.
    for (at, value) in [
        (OPTIONAL_LEN_AT, 152u16.to_le_bytes().as_slice()),
        (DIRECTORY_COUNT_AT, &5u32.to_le_bytes()),
        (DIRECTORY_COUNT_AT, &u32::MAX.to_le_bytes()),
    ] {
        let mut image = pe_image(37);
        image[at..at + value.len()].copy_from_slice(value);
        assert_accepted(&signed(image, WINDOWS), WINDOWS);
    }
}

/// The security entry is the start of the payload's digest here, and its eight
/// zero bytes read as an empty directory. Header values, length, alignment and
/// signature are all fine, so only the check that the payload starts after the
/// left-out fields can refuse this file.
#[test]
fn a_left_out_field_inside_the_payload_is_refused() {
    let mut digest = [7; 32];
    digest[..8].fill(0);
    let payload = payload([b"k", b"host", WINDOWS.as_bytes(), b"1"], digest);

    // Move the PE header by four bytes, which makes the file length a multiple of
    // 8, and end the image right after the directory count.
    let mut image = pe_image(0);
    image[OPTIONAL_LEN_AT] = 152;
    image.splice(PE_AT..PE_AT, [0; 4]);
    put_u32(&mut image, 60, PE_AT as u32 + 4);
    image.truncate(4 + DIRECTORY_COUNT_AT + 4);
    let digest_at = image.len() + payload.len() - 32;
    assert_eq!(digest_at, 4 + SECURITY_AT);

    let bytes = with_trailer(&image, &payload);
    assert!(bytes.len().is_multiple_of(8));
    assert_refused_early(&bytes, WINDOWS, Refusal::TrailerMalformed, "short image");
}

#[test]
fn an_unpadded_windows_file_is_missing_or_malformed_by_its_magic() {
    let mut unaligned = 0;
    for extra_len in 32..40 {
        let image = pe_image(extra_len);
        let fields = [KEY_ID, "host", WINDOWS, "1.0"].map(str::as_bytes);
        let bytes = with_trailer(&image, &payload(fields, windows_digest(&image)));
        if bytes.len().is_multiple_of(8) {
            assert_accepted(&bytes, WINDOWS);
        } else {
            unaligned += 1;
            assert_refused_early(&bytes, WINDOWS, Refusal::TrailerMalformed, "unpadded");
        }

        let old = with_old_trailer(image);
        assert_refused_early(&old, WINDOWS, Refusal::TrailerMissing, "CKPEER01");
    }
    assert_eq!(unaligned, 7);
}

#[test]
fn payload_length_and_footer_bounds_are_enforced() {
    for (target, bytes) in [
        (LINUX, signed(b"image".to_vec(), LINUX)),
        (WINDOWS, signed(pe_image(40), WINDOWS)),
    ] {
        // 292 is within bounds. On Linux it doesn't fit in the file; on Windows
        // the payload would start inside the headers.
        for len in [0, 1, 42, 43, 292, 293, 0x8000_0000, u32::MAX] {
            let mut bad = bytes.clone();
            let length_at = bad.len() - 12;
            put_u32(&mut bad, length_at, len);
            let case = format!("{target}: payload_len {len}");
            assert_refused_early(&bad, target, Refusal::TrailerMalformed, &case);
        }
    }

    for (bytes, refusal) in [
        (b"".as_slice(), Refusal::TrailerMissing),
        (b"KPEER02", Refusal::TrailerMissing),
        (b"CKPEER02", Refusal::TrailerMalformed),
        (b"\x2b\0\0CKPEER02", Refusal::TrailerMalformed),
        (b"\x2b\0\0\0CKPEER02", Refusal::TrailerMalformed),
        (b"\x2b\0\0\0CKPEER03", Refusal::TrailerMissing),
    ] {
        assert_refused_early(bytes, LINUX, refusal, "short file");
        // Without headers a Windows file never gets as far as its footer.
        assert_refused_early(bytes, WINDOWS, Refusal::TrailerMalformed, "short file");
    }
}

#[test]
fn malformed_payloads_are_refused_before_the_lookup_despite_a_valid_signature() {
    let digest = Sha256::digest(b"image").into();
    let target = LINUX.as_bytes();
    let long = [b'a'; 65];
    let cases: [[&[u8]; 4]; 19] = [
        [b"", b"host", target, b"1"],
        [b"k", b"", target, b"1"],
        [b"k", b"host", b"", b"1"],
        [b"k", b"host", target, b""],
        [&long, b"host", target, b"1"],
        [b"k", &long, target, b"1"],
        [b"k", b"host", &long, b"1"],
        [b"k", b"host", target, &long],
        [b"Peer-3", b"host", target, b"1"],
        [b"-peer", b"host", target, b"1"],
        [b"peer 3", b"host", target, b"1"],
        [b"peer/3", b"host", target, b"1"],
        [b"k", b"hosts", target, b"1"],
        [b"k", b"Host", target, b"1"],
        [b"k", b"host", b"line\n", b"1"],
        [b"k", b"host", target, b"1\0"],
        [b"k", b"host", target, b"\x7f"],
        [b"k", b"host", target, "é".as_bytes()],
        [b"k", b"host", b"\xff", b"1"],
    ];
    for fields in cases {
        let bytes = with_trailer(b"image", &payload(fields, digest));
        let case = format!("{fields:?}");
        assert_refused_early(&bytes, LINUX, Refusal::TrailerMalformed, &case);
    }

    let good = payload([b"k", b"host", target, b"1"], digest);
    let mut trailing = good.clone();
    trailing.push(0);
    let mut overlong_field = good.clone();
    overlong_field[2] = 60;
    for bad in [&good[..good.len() - 1], &trailing, &overlong_field] {
        let bytes = with_trailer(b"image", bad);
        assert_refused_early(&bytes, LINUX, Refusal::TrailerMalformed, "wrong shape");
    }
}

#[test]
fn field_bounds_and_character_sets_are_inclusive() {
    let digest = Sha256::digest(b"image").into();
    let longest = "a".repeat(64);
    for (key_id, target, version) in [
        ("0", "a", "1"),
        ("a0.b_c:d-", "a", " ~"),
        (&longest, &longest, &longest),
    ] {
        let fields = [key_id, "host", target, version].map(str::as_bytes);
        let bytes = with_trailer(b"image", &payload(fields, digest));
        assert_eq!(check(&bytes, target).unwrap().as_str(), key_id);

        let mut image = Cursor::new(b"image".to_vec());
        append(&mut image, &key(), key_id, PeerRole::Host, target, version).unwrap();
        assert_eq!(image.into_inner(), bytes);
    }
    assert_eq!(payload([b"0", b"host", b"a", b"1"], digest).len(), 43);
}

#[test]
fn another_keys_or_formats_signature_is_refused() {
    let bytes = signed(b"image".to_vec(), LINUX);
    let other = SigningKey::from_bytes(&[18; 32]).verifying_key();
    let result = verify(&mut Cursor::new(&bytes), PeerRole::Host, LINUX, |_| {
        Ok(other)
    });
    assert_eq!(verdict(result), Err(Refusal::BadSignature));

    let signature_at = bytes.len() - 76;
    let payload = &bytes[5..signature_at];
    let mut legacy_domain = bytes.clone();
    let signature = key().sign(&[b"cortexkit-peer-v1\0", payload].concat());
    legacy_domain[signature_at..signature_at + 64].copy_from_slice(&signature.to_bytes());
    assert_eq!(check(&legacy_domain, LINUX), Err(Refusal::BadSignature));
}

/// Records which bytes were read. It also returns short reads, which a real file
/// may do, and rejects a read buffer larger than one hashing block.
struct Recorder {
    image: Cursor<Vec<u8>>,
    read: Vec<bool>,
}

impl Recorder {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            read: vec![false; bytes.len()],
            image: Cursor::new(bytes),
        }
    }
}

impl Read for Recorder {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        assert!(buf.len() <= 64 * 1024, "unbounded read: {}", buf.len());
        let start = self.image.position() as usize;
        let len = buf.len().min(997);
        let len = self.image.read(&mut buf[..len])?;
        self.read[start..start + len].fill(true);
        Ok(len)
    }
}

impl Seek for Recorder {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.image.seek(to)
    }
}

#[test]
fn checks_run_in_the_documented_order_and_the_image_is_hashed_last() {
    const IMAGE_LEN: usize = 150_001;
    let image = pe_image(IMAGE_LEN - SECTION_AT);
    for target in [LINUX, WINDOWS, WINDOWS_ARM] {
        // Everything after the headers is read only to hash it.
        let body = if target == LINUX { 0 } else { HEADERS_END };
        // Break every step from `first_broken` on, so that a step that runs too
        // early gives the wrong refusal.
        for (first_broken, refusal) in [
            (0, Some(Refusal::TrailerMalformed)),
            (1, Some(Refusal::UnknownKey)),
            (2, Some(Refusal::BadSignature)),
            (3, Some(Refusal::RoleOrTargetMismatch)),
            (4, Some(Refusal::ImageMismatch)),
            (5, None),
        ] {
            let mut bytes = signed(image.clone(), target);
            let end = bytes.len();
            if first_broken <= 4 {
                bytes[IMAGE_LEN - 1] ^= 1;
            }
            if first_broken <= 2 {
                bytes[end - 76] ^= 1;
            }
            if first_broken == 0 {
                put_u32(&mut bytes, end - 12, 42);
            }
            let role = if first_broken <= 3 {
                PeerRole::Cerebellum
            } else {
                PeerRole::Host
            };
            let lookups = Cell::new(0);
            let mut recorder = Recorder::new(bytes);
            let result = verify(&mut recorder, role, target, |key_id| {
                lookups.set(lookups.get() + 1);
                assert_eq!(key_id.as_str(), KEY_ID);
                if first_broken == 1 {
                    Err(LookupRefusal::UnknownKey)
                } else {
                    known_key(key_id)
                }
            });
            assert_eq!(verdict(result).err(), refusal);
            assert_eq!(lookups.get(), usize::from(first_broken != 0));
            let hashed = first_broken >= 4;
            assert!(
                recorder.read[body..IMAGE_LEN]
                    .iter()
                    .all(|read| *read == hashed),
                "{target}: {refusal:?} with the wrong part of the image read"
            );
        }
        // A wrong target alone also stops before the image is hashed.
        let expected = if target == WINDOWS {
            WINDOWS_ARM
        } else {
            WINDOWS
        };
        if target != LINUX {
            let mut recorder = Recorder::new(signed(image.clone(), target));
            let result = verify(&mut recorder, PeerRole::Host, expected, known_key);
            assert_eq!(verdict(result), Err(Refusal::RoleOrTargetMismatch));
            assert!(!recorder.read[body..IMAGE_LEN].contains(&true));
        }
    }
}

#[test]
fn every_lookup_refusal_keeps_its_reason() {
    let bytes = signed(b"image".to_vec(), LINUX);
    for (lookup, refusal) in [
        (LookupRefusal::UnknownKey, Refusal::UnknownKey),
        (LookupRefusal::CompromisedKey, Refusal::CompromisedKey),
        (
            LookupRefusal::LocalStateUnusable,
            Refusal::LocalStateUnusable,
        ),
    ] {
        let result = verify(&mut Cursor::new(&bytes), PeerRole::Host, LINUX, |_| {
            Err(lookup)
        });
        assert_eq!(verdict(result), Err(refusal));
    }
}

#[test]
fn refusal_words_match_the_shared_list() {
    let words = [
        (Refusal::TrailerMissing, "trailer_missing"),
        (Refusal::TrailerMalformed, "trailer_malformed"),
        (Refusal::LocalStateUnusable, "local_state_unusable"),
        (Refusal::UnknownKey, "unknown_key"),
        (Refusal::CompromisedKey, "compromised_key"),
        (Refusal::BadSignature, "bad_signature"),
        (Refusal::RoleOrTargetMismatch, "role_or_target_mismatch"),
        (Refusal::ImageMismatch, "image_mismatch"),
    ];
    for (refusal, word) in words {
        assert_eq!(refusal.as_str(), word);
        assert_eq!(VerifyError::Refused(refusal).to_string(), word);
    }
}

#[test]
fn a_failed_read_is_not_reported_as_a_refusal() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
    impl Seek for Broken {
        fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            Ok(1000)
        }
    }
    for target in [LINUX, WINDOWS] {
        let error = verify(&mut Broken, PeerRole::Host, target, known_key).unwrap_err();
        assert!(
            matches!(&error, VerifyError::Read(error) if error.kind() == io::ErrorKind::TimedOut),
            "{error:?}"
        );
    }
}

/// The checksum may change freely, and so may the certificate table's content.
/// The security entry isn't hashed either, but any single change to it makes it
/// disagree with the file.
#[test]
fn every_flipped_byte_is_refused_outside_the_uncovered_ranges() {
    let checksum = CHECKSUM_AT..CHECKSUM_AT + 4;
    let windows = signed(pe_image(37), WINDOWS);
    let table_at = windows.len();
    let with_table = with_certificate_table(windows.clone(), 24);
    let table = table_at..with_table.len();
    for (bytes, target, uncovered) in [
        (signed(b"image".to_vec(), LINUX), LINUX, vec![]),
        (windows, WINDOWS, checksum.clone().collect()),
        (with_table, WINDOWS, checksum.chain(table).collect()),
    ] {
        assert_accepted(&bytes, target);
        // Flipping the lowest bit keeps most text, digits and lengths valid, so
        // the later checks have to catch the change.
        let accepted: Vec<usize> = (0..bytes.len())
            .filter(|at| {
                let mut flipped = bytes.clone();
                flipped[*at] ^= 1;
                check(&flipped, target).is_ok()
            })
            .collect();
        assert_eq!(accepted, uncovered, "{target}");
    }
}

#[test]
fn signer_refuses_unsuitable_images_and_leaves_them_unchanged() {
    let refuse = |image: &[u8], target: &str| {
        let mut signed = Cursor::new(image.to_vec());
        let error = append(&mut signed, &key(), KEY_ID, PeerRole::Host, target, "1.0").unwrap_err();
        assert_eq!(signed.into_inner(), image);
        error
    };
    let v2 = signed(pe_image(40), WINDOWS);
    let v1 = with_old_trailer(pe_image(40));
    for bytes in [&v2, &v1] {
        assert!(has_trailer_marker(&mut Cursor::new(bytes)).unwrap());
        for target in [WINDOWS, LINUX] {
            assert!(matches!(refuse(bytes, target), SignError::AlreadySigned));
        }
        let table = with_certificate_table(bytes.clone(), 24);
        assert!(matches!(refuse(&table, WINDOWS), SignError::AlreadySigned));
    }
    for damaged in [b"CKPEER01".as_slice(), b"xCKPEER02"] {
        assert!(matches!(refuse(damaged, LINUX), SignError::AlreadySigned));
    }

    let table = with_certificate_table(pe_image(40), 24);
    let mut far_table = pe_image(40);
    set_security_entry(&mut far_table, u32::MAX, u32::MAX);
    for bytes in [&table, &far_table] {
        assert!(matches!(
            refuse(bytes, WINDOWS),
            SignError::HasCertificateTable
        ));
    }

    let mut pe32 = pe_image(40);
    pe32[OPTIONAL_AT + 1] = 1;
    let mut half_entry = pe_image(40);
    set_security_entry(&mut half_entry, 0, 24);
    for bytes in [b"".as_slice(), b"\x7fELF", &pe32, &half_entry] {
        assert!(matches!(refuse(bytes, WINDOWS), SignError::NotPe32Plus));
    }
}

#[test]
fn signer_refuses_a_section_that_reaches_past_the_file() {
    let sign = |image: &[u8]| {
        let mut signed = Cursor::new(image.to_vec());
        let result = append(&mut signed, &key(), KEY_ID, PeerRole::Host, WINDOWS, "1.0");
        if result.is_err() {
            assert_eq!(signed.into_inner(), image);
        } else {
            assert_accepted(signed.get_ref(), WINDOWS);
        }
        result
    };
    let mut image = pe_image(0);
    image.resize(1024, 0);
    let with_section = |len: usize, start: u32, size: u32| {
        let mut image = image[..len].to_vec();
        put_u32(&mut image, HEADERS_END + 16, size);
        put_u32(&mut image, HEADERS_END + 20, start);
        sign(&image)
    };
    for (len, start, size, fits) in [
        (1024, 512, 512, true),
        (1024, 0, 1024, true),
        (1024, 512, 1, true),
        (1024, 300, 213, true),
        // Without data, the position means nothing.
        (1024, u32::MAX, 0, true),
        (1024, 512, 513, false),
        (1024, 513, 512, false),
        // Windows maps whole sectors, so it would map one byte after this file.
        (1023, 512, 511, false),
        (1023, 0, 512, true),
        // In 32-bit arithmetic these ends would wrap to a small number.
        (1024, u32::MAX - 511, 1024, false),
        (1024, 1024, u32::MAX - 511, false),
        (1024, u32::MAX, u32::MAX, false),
    ] {
        let result = with_section(len, start, size);
        let expected = if fits {
            result.is_ok()
        } else {
            matches!(result, Err(SignError::SectionPastEnd))
        };
        assert!(expected, "{len} {start} {size}: {result:?}");
    }

    // Seventeen section headers fit behind the optional header, and no more.
    for (count, fits) in [(17u16, true), (18, false), (u16::MAX, false)] {
        let mut image = image.clone();
        image[HEADERS_END..].fill(0);
        image[PE_AT + 6..PE_AT + 8].copy_from_slice(&count.to_le_bytes());
        assert_eq!(sign(&image).is_ok(), fits, "{count} sections");
    }
}

/// This test program is a real one, written by the linker.
#[cfg(windows)]
#[test]
fn a_linked_windows_program_can_be_signed() {
    let mut image = Cursor::new(fs::read(std::env::current_exe().unwrap()).unwrap());
    append(&mut image, &key(), KEY_ID, PeerRole::Host, WINDOWS, "1.0").unwrap();
    assert_accepted(image.get_ref(), WINDOWS);
}

#[test]
fn signer_refuses_fields_the_verifier_would_call_malformed() {
    let long = "a".repeat(65);
    for (key_id, target, version) in [
        ("", LINUX, "1"),
        ("Peer-3", LINUX, "1"),
        ("-peer", LINUX, "1"),
        (&long, LINUX, "1"),
        (KEY_ID, "", "1"),
        (KEY_ID, "line\n", "1"),
        (KEY_ID, &long, "1"),
        (KEY_ID, LINUX, ""),
        (KEY_ID, LINUX, "é"),
        (KEY_ID, LINUX, &long),
    ] {
        let mut image = Cursor::new(b"image".to_vec());
        let error =
            append(&mut image, &key(), key_id, PeerRole::Host, target, version).unwrap_err();
        assert!(matches!(error, SignError::InvalidField));
        assert_eq!(image.into_inner(), b"image");
    }
}

/// An image on a failing disk.
struct FaultyDisk {
    image: Cursor<Vec<u8>>,
    writable: usize,
    corrupt: bool,
    can_truncate: bool,
}

impl Read for FaultyDisk {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.image.read(buf)
    }
}

impl Seek for FaultyDisk {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.image.seek(to)
    }
}

impl Write for FaultyDisk {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut buf = buf[..buf.len().min(self.writable)].to_vec();
        if self.corrupt {
            if let Some(last) = buf.last_mut() {
                *last ^= 1;
            }
        }
        self.writable -= buf.len();
        self.image.write(&buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Truncate for FaultyDisk {
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        if !self.can_truncate {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.image.truncate(len)
    }
}

#[test]
fn a_failure_while_signing_restores_the_image() {
    // This length needs seven bytes of padding, so writing can also fail there.
    let image = pe_image(36);
    let sign = |writable, corrupt, can_truncate| {
        let mut disk = FaultyDisk {
            image: Cursor::new(image.clone()),
            writable,
            corrupt,
            can_truncate,
        };
        let result = append(&mut disk, &key(), KEY_ID, PeerRole::Host, WINDOWS, "1.0");
        (result, disk.image.into_inner())
    };
    for writable in [0, 1, 7, 50] {
        let (result, bytes) = sign(writable, false, true);
        assert!(matches!(result, Err(SignError::Io(_))), "{result:?}");
        assert_eq!(bytes, image);
    }
    let (result, bytes) = sign(1000, true, true);
    assert!(matches!(result, Err(SignError::SelfCheck(_))), "{result:?}");
    assert_eq!(bytes, image);

    let (result, bytes) = sign(50, false, false);
    assert!(matches!(result, Err(SignError::NotRestored(_))));
    assert_ne!(bytes, image);
}

#[test]
fn signs_a_file_on_disk() {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("peer-trailer-v2-{}.image", std::process::id()));
    fs::write(&path, pe_image(40)).unwrap();
    let mut file = fs::File::options()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    append(&mut file, &key(), KEY_ID, PeerRole::Host, WINDOWS, "1.0").unwrap();
    let bytes = fs::read(&path).unwrap();
    file.truncate(3).unwrap();
    let shortened = fs::read(&path).unwrap();
    drop(file);
    fs::remove_file(&path).unwrap();
    assert_eq!(bytes, signed(pe_image(40), WINDOWS));
    assert_eq!(shortened, b"MZ\0");
}
