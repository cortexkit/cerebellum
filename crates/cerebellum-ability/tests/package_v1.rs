use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use cerebellum_ability::package::{load_dir, PackageReason};
use serde::Deserialize;

const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/package-v1");
const VALID: &str = "valid-reach";
const MAX_PACKAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Expected {
    Valid {
        package_digest: String,
        reach_digest: String,
    },
    Refusal {
        field: String,
        reason: String,
    },
}

fn subdirs(path: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(path)
        .unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .map(|entry| entry.path())
}

fn only_subdir(path: &Path) -> PathBuf {
    let mut dirs = subdirs(path);
    let dir = dirs
        .next()
        .unwrap_or_else(|| panic!("no directory in {}", path.display()));
    assert!(
        dirs.next().is_none(),
        "multiple directories in {}",
        path.display()
    );
    dir
}

fn package_path(sample: &Path) -> PathBuf {
    only_subdir(&only_subdir(sample))
}

fn sample(name: &str) -> PathBuf {
    package_path(&Path::new(VECTORS).join(name))
}

fn refusal(dir: &Path, field: &str, reason: &str) -> PackageReason {
    let error = load_dir(dir).expect_err(&format!("{} should be refused", dir.display()));
    assert_eq!(error.code(), "package_invalid", "{}", dir.display());
    assert_eq!(
        (error.field.as_str(), error.reason.as_str()),
        (field, reason),
        "{}",
        dir.display(),
    );
    error.reason
}

fn closed_reasons() -> BTreeSet<&'static str> {
    macro_rules! reasons {
        ($($variant:ident),+ $(,)?) => {{
            // A new parser reason must be listed here and exercised by a refusal sample.
            const fn reason_word(reason: PackageReason) -> &'static str {
                match reason {
                    $(PackageReason::$variant)|+ => reason.as_str(),
                }
            }
            [$(reason_word(PackageReason::$variant)),+].into_iter().collect()
        }};
    }
    reasons![
        EntryMissing,
        EntryExtra,
        EntryLink,
        TooLarge,
        ManifestNotJson,
        DuplicateMember,
        NumberNotInteger,
        NumberOutOfRange,
        MemberUnknown,
        MemberMissing,
        WrongType,
        TextControl,
        LengthOutOfRange,
        CountOutOfRange,
        PatternMismatch,
        NotUnique,
        ValueUnknown,
        VersionInvalid,
        NameMismatch,
        BuiltinName,
        OriginInvalid,
        OriginNotCanonical,
        ReachEmpty,
        SchemaKeyword,
        SchemaType,
        SchemaItemsMissing,
        SchemaNotClosed,
        SchemaRequiredUndeclared,
        SchemaEnumType,
        SchemaDefaultInvalid,
        SchemaDefaultPlacement,
        SchemaDepth,
        SchemaAnyOf,
        SchemaUniqueItems,
    ]
}

#[test]
fn package_samples_match_their_records_and_cover_the_closed_reason_set() {
    let mut seen = BTreeSet::new();
    for sample in subdirs(Path::new(VECTORS)) {
        let record = sample.join("expected.json");
        let expected = serde_json::from_slice::<Expected>(&fs::read(&record).unwrap())
            .unwrap_or_else(|err| panic!("read {}: {err}", record.display()));
        let dir = package_path(&sample);
        let valid_label = sample
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("valid-");
        match expected {
            Expected::Valid {
                package_digest,
                reach_digest,
            } => {
                assert!(valid_label, "{} needs a valid- prefix", sample.display());
                let package =
                    load_dir(&dir).unwrap_or_else(|err| panic!("load {}: {err}", dir.display()));
                assert_eq!(
                    package.package_digest(),
                    package_digest,
                    "{}",
                    dir.display()
                );
                assert_eq!(package.reach_digest(), reach_digest, "{}", dir.display());
                let module = fs::read(dir.join("module.wasm")).unwrap();
                assert_eq!(
                    package.module_bytes(),
                    Some(module.as_slice()),
                    "{}",
                    dir.display()
                );
            }
            Expected::Refusal { field, reason } => {
                assert!(!valid_label, "{} is a refusal", sample.display());
                seen.insert(refusal(&dir, &field, &reason).as_str());
            }
        }
    }
    seen.extend(check_size_vectors().map(PackageReason::as_str));
    let closed = closed_reasons();
    assert_eq!(
        seen,
        closed,
        "uncovered reasons: {:?}",
        closed.difference(&seen)
    );
}

#[test]
fn manifest_keys_and_reach_list_order_do_not_change_the_reach_digest() {
    let original = sample(VALID);
    let keys_reordered = sample("valid-reordered-keys");
    let lists_reordered = sample("valid-reordered-reach");
    assert_ne!(
        fs::read(original.join("ability.json")).unwrap(),
        fs::read(keys_reordered.join("ability.json")).unwrap(),
    );

    let original = load_dir(original).unwrap();
    let keys_reordered = load_dir(keys_reordered).unwrap();
    let lists_reordered = load_dir(lists_reordered).unwrap();
    assert_eq!(original.manifest(), keys_reordered.manifest());
    assert_eq!(original.package_digest(), keys_reordered.package_digest());
    assert_ne!(original.package_digest(), lists_reordered.package_digest());
    let apps = original.manifest()["reach"]["apps"].as_array().unwrap();
    let mut by_title = apps.clone();
    by_title.sort_by(|a, b| a["title"].as_str().cmp(&b["title"].as_str()));
    let mut by_bytes = apps.clone();
    by_bytes.sort_by_cached_key(cerebellum_ability::canonical::canonical_json_bytes);
    assert_ne!(
        by_title, by_bytes,
        "the fixture must distinguish both app orders"
    );
    for key in ["apps", "sites", "stores"] {
        let original = original.manifest()["reach"][key].as_array().unwrap();
        let reordered = lists_reordered.manifest()["reach"][key].as_array().unwrap();
        assert_ne!(original, reordered, "{key} fixture was not reordered");
        assert!(
            original.iter().rev().eq(reordered),
            "{key} has different items"
        );
    }
    assert_eq!(original.reach_digest(), keys_reordered.reach_digest());
    assert_eq!(original.reach_digest(), lists_reordered.reach_digest());
}

struct TempPackage(PathBuf);

impl TempPackage {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = env::temp_dir().join(format!("ck-package-v1-{}-{id}", std::process::id()));
            match fs::create_dir(&root) {
                Ok(()) => break Self(root),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("create {}: {err}", root.display()),
            }
        }
    }

    fn copy_sample(&self) -> PathBuf {
        let package = self.0.join("@acme/ability-sample");
        fs::create_dir_all(&package).unwrap();
        let source = sample(VALID);
        for entry in ["ability.json", "module.wasm"] {
            fs::copy(source.join(entry), package.join(entry)).unwrap();
        }
        package
    }
}

impl Drop for TempPackage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pad_module(module: &[u8], size: usize) -> Vec<u8> {
    // Pad with a custom section so the size vectors still contain valid Wasm.
    let payload_len = size - module.len() - 5; // Section ID and four length bytes.
    let mut bytes = module.to_vec();
    bytes.push(0); // Custom section ID.
    let mut len = payload_len;
    while len >= 128 {
        bytes.push((len as u8 & 127) | 128);
        len >>= 7;
    }
    bytes.push(len as u8);
    assert_eq!(bytes.len(), module.len() + 5);
    bytes.push(0); // Empty custom section name.
    bytes.resize(size, 0);
    bytes
}

fn check_size_vectors() -> [PackageReason; 2] {
    let temp = TempPackage::new();
    let dir = temp.copy_sample();
    let manifest_path = dir.join("ability.json");
    let module_path = dir.join("module.wasm");
    let mut manifest = fs::read(&manifest_path).unwrap();
    let module = fs::read(&module_path).unwrap();

    let module_limit = MAX_PACKAGE_BYTES - manifest.len();
    let padded = pad_module(&module, module_limit);
    fs::write(&module_path, &padded).unwrap();
    let package = load_dir(&dir).expect("exactly 10 MiB loads");
    assert_eq!(package.module_bytes(), Some(padded.as_slice()));
    fs::write(&module_path, pad_module(&module, module_limit + 1)).unwrap();
    let package_limit = refusal(&dir, "", "too_large");

    fs::write(&module_path, module).unwrap();
    manifest.resize(MAX_MANIFEST_BYTES, b' ');
    fs::write(&manifest_path, &manifest).unwrap();
    load_dir(&dir).expect("exactly 64 KiB of manifest loads");
    manifest.push(b' ');
    fs::write(&manifest_path, manifest).unwrap();
    let manifest_limit = refusal(&dir, "", "too_large");
    [package_limit, manifest_limit]
}

#[cfg(unix)]
#[test]
fn symlinked_module_is_refused_even_when_its_target_is_regular() {
    let temp = TempPackage::new();
    let dir = temp.copy_sample();
    let module = dir.join("module.wasm");
    let target = temp.0.join("regular-module.wasm");
    fs::rename(&module, &target).unwrap();
    std::os::unix::fs::symlink(&target, &module).unwrap();
    refusal(&dir, "", "entry_link");
}
