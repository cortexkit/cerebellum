use super::*;
use cerebellum_bridge_protocol::test_identities::{
    built_in_key, data_dir, key, sign_key_list, KeyState, DATA_DIR_ENV, TEST_SIGNER,
};
use ed25519_dalek::pkcs8::EncodePrivateKey;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const TARGET: &str = "x86_64-unknown-linux-gnu";
const IMAGE: &[u8] = b"image";

/// The tool as a release runs it, but with a root made for the test. That root
/// plays the production root: the code doesn't treat the two differently.
struct Release {
    root: Root<'static>,
    folder: PathBuf,
}

impl Release {
    fn new(root_id: &str) -> Self {
        static FOLDER: OnceLock<PathBuf> = OnceLock::new();
        let base = FOLDER.get_or_init(|| {
            let base = env::temp_dir().join(format!("peer-trailer-tool-{}", std::process::id()));
            // Every test sets this one value before it reads it.
            env::set_var(DATA_DIR_ENV, base.join("data"));
            base
        });
        assert_eq!(data_dir().unwrap(), base.join("data"));
        let folder = base.join(root_id);
        fs::create_dir_all(&folder).unwrap();
        Self {
            root: Root {
                name: "production",
                built_in: None,
                key: Ok(TrustRoot {
                    key_id: root_id.into(),
                    public_key: key(root_id).verifying_key(),
                }),
                bundled: &[],
                minimum_list: 0,
            },
            folder,
        }
    }

    fn file(&self, name: &str, bytes: &[u8]) -> OsString {
        let path = self.folder.join(name);
        fs::write(&path, bytes).unwrap();
        path.into()
    }

    /// Write a list signed by the root with this ID.
    fn list(&self, root_id: &str, seq: u64, keys: &[(&str, KeyState)]) -> OsString {
        let keys: Vec<_> = keys
            .iter()
            .map(|&(id, state)| (id, key(id).verifying_key(), state))
            .collect();
        let list = sign_key_list(root_id, &key(root_id), seq, &keys);
        self.file(&format!("{root_id}-{seq}.json"), &list)
    }

    fn newest(&self, lists: &[&OsStr], bundled: &[&[u8]]) -> (Result<(), String>, String) {
        self.newest_from(0, lists, bundled)
    }

    fn newest_from(
        &self,
        minimum_list: u64,
        lists: &[&OsStr],
        bundled: &[&[u8]],
    ) -> (Result<(), String>, String) {
        let out: OsString = self.folder.join("selected.json").into();
        let root = Root {
            name: self.root.name,
            built_in: None,
            key: Ok(self.root.key.as_ref().unwrap().clone()),
            bundled,
            minimum_list,
        };
        let args = [OsStr::new("newest-key-list"), &out]
            .into_iter()
            .chain(lists.iter().copied())
            .map(OsString::from)
            .collect::<Vec<_>>();
        let mut diagnostics = Vec::new();
        let result = run(&args, &root, io::empty(), io::sink(), &mut diagnostics)
            .map_err(|error| error.to_string());
        (result, String::from_utf8(diagnostics).unwrap())
    }

    fn run(&self, stdin: &[u8], args: &[&OsStr]) -> Result<(), String> {
        let args: Vec<_> = args.iter().map(OsString::from).collect();
        run(&args, &self.root, stdin, io::sink(), io::sink()).map_err(|error| error.to_string())
    }

    fn sign(&self, list: &OsStr, key_id: &str, pem: &[u8]) -> (OsString, Result<(), String>) {
        static ONE_AT_A_TIME: Mutex<u32> = Mutex::new(0);
        let mut serial = ONE_AT_A_TIME.lock().unwrap();
        *serial += 1;
        let image = self.file(&format!("image-{serial}"), IMAGE);
        let result = self.run(
            pem,
            &[
                "sign".as_ref(),
                "--key-list".as_ref(),
                list,
                key_id.as_ref(),
                &image,
                "host".as_ref(),
                TARGET.as_ref(),
                "1.0".as_ref(),
            ],
        );
        (image, result)
    }

    fn verify(&self, list: &OsStr, image: &OsStr, target: &str) -> Result<(), String> {
        self.run(
            b"",
            &[
                "verify".as_ref(),
                "--key-list".as_ref(),
                list,
                image,
                "host".as_ref(),
                target.as_ref(),
            ],
        )
    }
}

fn pem(key_id: &str) -> Vec<u8> {
    let pem = key(key_id).to_pkcs8_pem(Default::default()).unwrap();
    pem.as_bytes().to_vec()
}

#[test]
fn newest_list_skips_invalid_signatures_and_writes_the_highest_verified_list() {
    let id = "newest-highest";
    let release = Release::new(id);
    let old = release.list(id, 1, &[("peer-1", KeyState::Active)]);
    let newest = release.list(id, 2, &[("peer-1", KeyState::Retired)]);
    let invalid = release.file(
        "bad-signature.json",
        &sign_key_list(
            id,
            &key("other-root"),
            3,
            &[("peer-1", key("peer-1").verifying_key(), KeyState::Retired)],
        ),
    );
    let (result, log) = release.newest(&[&newest, &invalid, &old, &newest], &[]);
    result.unwrap();
    assert!(log.contains("bad-signature.json"), "{log}");
    assert!(log.contains("invalid_signature"), "{log}");
    assert_eq!(
        fs::read(release.folder.join("selected.json")).unwrap(),
        fs::read(newest).unwrap()
    );
}

#[test]
fn newest_list_refuses_when_no_download_verifies_even_with_a_bundled_list() {
    let id = "newest-none-verified";
    let release = Release::new(id);
    let bundled = fs::read(release.list(id, 1, &[("peer-1", KeyState::Active)])).unwrap();
    let invalid = release.file("invalid.json", b"not a key list");
    let (result, _) = release.newest(&[&invalid], &[&bundled]);
    assert_eq!(result, Err("no downloaded key list verified".into()));
    assert!(!release.folder.join("selected.json").exists());
}

#[test]
fn newest_list_refuses_different_envelopes_at_the_same_number_below_the_highest() {
    let id = "newest-conflicting";
    let release = Release::new(id);
    let old = release.list(id, 1, &[("peer-1", KeyState::Active)]);
    let newest = release.list(id, 2, &[("peer-1", KeyState::Retired)]);
    let mut different_bytes = fs::read(&old).unwrap();
    different_bytes.push(b'\n');
    let other = release.file("same-number.json", &different_bytes);
    let (result, _) = release.newest(&[&newest, &old, &other], &[]);
    let error = result.unwrap_err();
    assert!(error.contains("conflicting_list"), "{error}");
    assert!(!release.folder.join("selected.json").exists());
}

#[test]
fn newest_list_refuses_a_download_older_than_the_bundled_list() {
    let id = "newest-older-than-bundle";
    let release = Release::new(id);
    let bundled = fs::read(release.list(id, 2, &[("peer-1", KeyState::Retired)])).unwrap();
    let old = release.list(id, 1, &[("peer-1", KeyState::Active)]);
    let (result, _) = release.newest(&[&old], &[&bundled]);
    let error = result.unwrap_err();
    assert!(error.contains("older_list"), "{error}");
    assert!(!release.folder.join("selected.json").exists());
}

/// A build machine has no earlier list to compare with, so only the number in
/// the source shows that all download addresses serve an old list.
#[test]
fn newest_list_refuses_a_download_below_the_number_in_the_source() {
    let id = "newest-below-minimum";
    let release = Release::new(id);
    let old = release.list(id, 1, &[("peer-1", KeyState::Active)]);
    let current = release.list(id, 2, &[("peer-1", KeyState::Compromised)]);
    let (result, _) = release.newest_from(2, &[&old], &[]);
    assert_eq!(
        result,
        Err(
            "the newest downloaded key list has number 1, but this release needs number 2 or newer"
                .into()
        )
    );
    assert!(!release.folder.join("selected.json").exists());
    let (result, _) = release.newest_from(2, &[&old, &current], &[]);
    result.unwrap();
}

#[test]
fn the_built_in_list_must_reach_the_number_in_the_source() {
    let id = "bundled-minimum";
    let release = Release::new(id);
    let list = |seq, state| fs::read(release.list(id, seq, &[("peer-1", state)])).unwrap();
    let (old, current) = (list(1, KeyState::Active), list(2, KeyState::Compromised));
    let check = |minimum_list, bundled: &[&[u8]]| {
        let root = Root {
            name: "production",
            built_in: None,
            key: Ok(release.root.key.as_ref().unwrap().clone()),
            bundled,
            minimum_list,
        };
        let args = ["check-bundled-list".into()];
        run(&args, &root, io::empty(), io::sink(), io::sink()).map_err(|error| error.to_string())
    };
    check(0, &[]).unwrap();
    check(2, &[&old, &current]).unwrap();
    assert_eq!(
        check(2, &[&old]),
        Err("the built-in key list has number 1, but this release needs number 2 or newer".into())
    );
    assert_eq!(
        check(2, &[]),
        Err(
            "this program has no built-in key list, but this release needs number 2 or newer"
                .into()
        )
    );
    assert!(check(0, &[b"not a key list"]).is_err());
}

#[test]
fn newest_list_refuses_a_newer_download_that_reassigns_a_bundled_key() {
    let id = "newest-breaks-continuity";
    let release = Release::new(id);
    let bundled = fs::read(release.list(id, 1, &[("peer-1", KeyState::Active)])).unwrap();
    let reassigned = release.file(
        "reassigned.json",
        &sign_key_list(
            id,
            &key(id),
            2,
            &[(
                "peer-1",
                key("other-peer").verifying_key(),
                KeyState::Active,
            )],
        ),
    );
    let (result, _) = release.newest(&[&reassigned], &[&bundled]);
    let error = result.unwrap_err();
    assert!(error.contains("key_reassigned"), "{error}");
    assert!(!release.folder.join("selected.json").exists());
}

#[test]
fn newest_list_accepts_equal_and_newer_successors_to_the_bundled_list() {
    let id = "newest-valid-successor";
    let release = Release::new(id);
    let same = release.list(id, 1, &[("peer-1", KeyState::Active)]);
    let bundled = fs::read(&same).unwrap();
    let newer = release.list(id, 2, &[("peer-1", KeyState::Retired)]);
    for candidate in [same, newer] {
        let (result, _) = release.newest(&[&candidate], &[&bundled]);
        result.unwrap();
        assert_eq!(
            fs::read(release.folder.join("selected.json")).unwrap(),
            fs::read(candidate).unwrap()
        );
    }
}

#[test]
fn signs_with_the_listed_active_key_and_verifies_the_result() {
    let release = Release::new("tool-active");
    let list = release.list("tool-active", 1, &[("peer-1", KeyState::Active)]);
    for command in ["check-key", "check-private-key"] {
        let args = [
            command.as_ref(),
            "--key-list".as_ref(),
            &*list,
            "peer-1".as_ref(),
        ];
        release.run(&pem("peer-1"), &args).unwrap();
    }
    let (image, result) = release.sign(&list, "peer-1", &pem("peer-1"));
    result.unwrap();
    release.verify(&list, &image, TARGET).unwrap();
    assert_eq!(
        release.verify(&list, &image, "aarch64-unknown-linux-gnu"),
        Err("role_or_target_mismatch".into())
    );
    assert!(release
        .run(b"", &["assert-unsigned".as_ref(), &image])
        .is_err());
}

#[test]
fn only_an_active_key_signs_and_a_retired_one_still_verifies() {
    let release = Release::new("tool-states");
    let list = |seq, state| release.list("tool-states", seq, &[("peer-1", state)]);
    let active = list(1, KeyState::Active);
    let (image, result) = release.sign(&active, "peer-1", &pem("peer-1"));
    result.unwrap();

    let retired = list(2, KeyState::Retired);
    release.verify(&retired, &image, TARGET).unwrap();
    let not_active = "the signing key isn't active in the key list: ";
    for (list, key_id, reason) in [
        (retired, "peer-1", "not_active"),
        (list(3, KeyState::Compromised), "peer-1", "compromised"),
        (list(3, KeyState::Compromised), "peer-2", "unknown_key"),
    ] {
        let (unsigned, result) = release.sign(&list, key_id, &pem(key_id));
        assert_eq!(result, Err(format!("{not_active}{reason}")));
        assert_eq!(fs::read(unsigned).unwrap(), IMAGE);
        let args = [
            "check-key".as_ref(),
            "--key-list".as_ref(),
            &*list,
            key_id.as_ref(),
        ];
        assert!(release.run(b"", &args).is_err());
    }
    let compromised = list(3, KeyState::Compromised);
    assert_eq!(
        release.verify(&compromised, &image, TARGET),
        Err("compromised_key".into())
    );
    // The store remembers the newest list, so an older file is noticed.
    assert_eq!(
        release.verify(&active, &image, TARGET),
        Err("the signed key list is refused: older_list".into())
    );
}

#[test]
fn a_file_signed_under_another_root_is_refused() {
    let release = Release::new("tool-production");
    let rehearsal = Release::new("tool-throwaway");
    let throwaway = rehearsal.list("tool-throwaway", 1, &[("throwaway-1", KeyState::Active)]);
    let (image, result) = rehearsal.sign(&throwaway, "throwaway-1", &pem("throwaway-1"));
    result.unwrap();
    rehearsal.verify(&throwaway, &image, TARGET).unwrap();

    assert_eq!(
        release.verify(&throwaway, &image, TARGET),
        Err("the signed key list is refused: wrong_root".into())
    );
    let production = release.list("tool-production", 1, &[("peer-1", KeyState::Active)]);
    assert_eq!(
        release.verify(&production, &image, TARGET),
        Err("unknown_key".into())
    );
    // Using the listed ID for another key doesn't help.
    let renamed = rehearsal.file("renamed", IMAGE);
    let mut file = File::options()
        .read(true)
        .write(true)
        .open(&renamed)
        .unwrap();
    let other = key("throwaway-1");
    peer_trailer_v2::append(&mut file, &other, "peer-1", PeerRole::Host, TARGET, "1").unwrap();
    assert_eq!(
        release.verify(&production, &renamed, TARGET),
        Err("bad_signature".into())
    );
}

/// The tool of a release without a root key, with a test key in place of the real one.
#[test]
fn without_a_root_key_only_the_built_in_key_signs_and_counts() {
    let mut release = Release::new("built-in");
    let list = release.list("built-in", 1, &[(TEST_SIGNER, KeyState::Active)]);
    release.root.built_in = Some(built_in_key());
    release.root.key = Err(io::Error::other("no root key"));
    let built_in = OsStr::new(BUILT_IN);
    let check = |command: &str, list: &OsStr, key_id: &str, stdin: &[u8]| {
        let args = [
            command.as_ref(),
            "--key-list".as_ref(),
            list,
            key_id.as_ref(),
        ];
        release.run(stdin, &args)
    };
    let other_id = "the signing key isn't the one inside this build";
    let other_key = "the private key doesn't belong to this ID";
    let no_list =
        "this build has no CortexKit root key to check a key list with; use --key-list built-in";

    check("check-key", built_in, TEST_SIGNER, b"").unwrap();
    check(
        "check-private-key",
        built_in,
        TEST_SIGNER,
        &pem(TEST_SIGNER),
    )
    .unwrap();
    let (signed, result) = release.sign(built_in, TEST_SIGNER, &pem(TEST_SIGNER));
    result.unwrap();
    release.verify(built_in, &signed, TARGET).unwrap();

    for (list, key_id, pem, message) in [
        (built_in, "peer-2", pem("peer-2"), other_id),
        (built_in, "peer-2", pem(TEST_SIGNER), other_id),
        (built_in, TEST_SIGNER, pem("peer-2"), other_key),
        (&list, TEST_SIGNER, pem(TEST_SIGNER), no_list),
    ] {
        assert_eq!(
            check("check-private-key", list, key_id, &pem),
            Err(message.into())
        );
        let (image, result) = release.sign(list, key_id, &pem);
        assert_eq!(result, Err(message.into()));
        assert_eq!(fs::read(image).unwrap(), IMAGE);
    }
    assert_eq!(release.verify(&list, &signed, TARGET), Err(no_list.into()));

    // A program signed by another key is refused, whichever ID it names.
    for (key_id, refusal) in [("peer-2", "unknown_key"), (TEST_SIGNER, "bad_signature")] {
        let image = release.file(&format!("by-other-{key_id}"), IMAGE);
        let mut file = File::options().read(true).write(true).open(&image).unwrap();
        peer_trailer_v2::append(
            &mut file,
            &key("peer-2"),
            key_id,
            PeerRole::Host,
            TARGET,
            "1",
        )
        .unwrap();
        assert_eq!(
            release.verify(built_in, &image, TARGET),
            Err(refusal.into())
        );
    }
}

/// With a root key, `built-in` means nothing and the list decides.
#[test]
fn with_a_root_key_no_built_in_key_counts() {
    let release = Release::new("no-built-in");
    let args = ["check-key", "--key-list", BUILT_IN, TEST_SIGNER].map(OsStr::new);
    assert_eq!(
        release.run(b"", &args),
        Err("could not read the file with the signed key list".into())
    );
}

#[test]
fn unusable_private_keys_and_test_roles_leave_the_image_unsigned() {
    let release = Release::new("tool-input");
    let list = release.list("tool-input", 1, &[("peer-1", KeyState::Active)]);
    let not_a_key = "expected a PKCS#8 Ed25519 private key in PEM on stdin";
    for (stdin, message) in [
        (pem("peer-2"), "the private key doesn't belong to this ID"),
        (Vec::new(), not_a_key),
        (b"not PEM".to_vec(), not_a_key),
        (vec![b'x'; MAX_PEM_LEN + 1], not_a_key),
    ] {
        let (image, result) = release.sign(&list, "peer-1", &stdin);
        assert_eq!(result, Err(message.into()));
        assert_eq!(fs::read(image).unwrap(), IMAGE);
    }
    let image = release.file("role", IMAGE);
    let role = [
        "verify".as_ref(),
        "--key-list".as_ref(),
        &*list,
        &image,
        "test-parent".as_ref(),
        TARGET.as_ref(),
    ];
    assert_eq!(
        release.run(b"", &role),
        Err("test-parent is forbidden for releases".into())
    );
}
