use std::fs;

use cortexkit_test_support::ScratchDir;
use tokio::time::{Duration, Instant};

use super::{
    super::{
        check_tests::{Catalog, Fixture},
        reader::CatalogReader,
        route::CatalogOpener,
        verify::{read_archived_package, Pin},
    },
    *,
};

async fn verified_sample() -> VerifiedPackage {
    let remote = Fixture::new().publish();
    let pin: Pin = serde_json::from_value(remote.pin.clone()).unwrap();
    let catalog = Catalog::new(vec![remote]);
    let mut route = catalog.open().await.unwrap();
    let mut reader = CatalogReader::new(route.as_mut(), Instant::now() + Duration::from_secs(5));
    read_archived_package(&mut reader, &pin).await.unwrap()
}

#[tokio::test]
async fn load_refuses_a_copy_whose_manifest_lacks_member_roles() {
    let scratch = ScratchDir::new("ability-copy-missing-roles");
    let home = scratch.path().canonicalize().unwrap();
    let store = Arc::new(CopyStore::startup(&home));
    let verified = verified_sample().await;
    let mut spec = verified.spec.clone();
    let mut ck: serde_json::Value = serde_json::from_slice(&verified.manifest).unwrap();
    let roles = ck["body"]["ability"].as_object_mut().unwrap();
    roles.remove("manifest");
    roles.remove("module");
    let without_roles = serde_json::to_vec(&ck).unwrap();
    drop(store.clone().stage(verified).unwrap().publish().unwrap());

    let dir = store.root.join(copy_name(&spec).unwrap());
    fs::write(dir.join(MANIFEST), &without_roles).unwrap();
    spec.manifest.bytes = without_roles.len() as u64;
    spec.manifest.sha256 = format!("{:x}", Sha256::digest(&without_roles));
    spec.pin.manifest_sha256 = spec.manifest.sha256.clone();

    // There are no published abilities from before role declarations were required.
    // Refuse the copy instead of inferring roles from root filenames, even with a matching pin.
    assert!(matches!(store.load(&spec), Err(CopyInvalid)));
    assert!(matches!(
        store.load_prefetched(&spec.pin),
        Err(error) if error.kind() == io::ErrorKind::InvalidData
    ));
}

#[tokio::test]
async fn startup_sweeps_a_crash_after_write_without_using_a_partial_copy() {
    let scratch = ScratchDir::new("ability-copy-crash");
    let home = scratch.path().canonicalize().unwrap();
    let store = Arc::new(CopyStore::startup(&home));
    let verified = verified_sample().await;
    let spec = verified.spec.clone();
    let mut staged = store.clone().stage(verified).unwrap();
    // Disarm scope cleanup to leave the on-disk state a process crash would leave.
    let orphan = store.root.join(staged.temp.take().unwrap());
    drop(staged);
    assert_eq!(fs::read_dir(&orphan).unwrap().count(), 3);
    assert!(!store.root.join(copy_name(&spec).unwrap()).exists());
    assert!(matches!(store.load(&spec), Err(CopyInvalid)));
    drop(store);

    let restarted = Arc::new(CopyStore::startup(&home));
    assert!(
        !orphan.exists(),
        "startup did not clean up the staging directory"
    );
    assert!(matches!(restarted.load(&spec), Err(CopyInvalid)));
}

#[tokio::test]
async fn sweep_preserves_both_records_and_a_call_hold_across_reinstall() {
    let scratch = ScratchDir::new("ability-copy-hold");
    let home = scratch.path().canonicalize().unwrap();
    let store = Arc::new(CopyStore::startup(&home));
    let verified = verified_sample().await;
    let spec = verified.spec.clone();
    let digest = copy_name(&spec).unwrap();
    let directory = store.root.join(digest);
    let installed = store.clone().stage(verified).unwrap().publish().unwrap();

    let no_refs = HashSet::new();
    store.sweep_unreferenced(&no_refs).unwrap();
    assert!(directory.is_dir(), "a retiring call still holds the copy");
    let reinstall = store.clone().stage(verified_sample().await).unwrap();
    assert!(
        reinstall.temp.is_none(),
        "a reinstall of identical bytes must reuse the copy"
    );
    drop(installed);
    store.sweep_unreferenced(&no_refs).unwrap();
    assert!(
        directory.is_dir(),
        "the prefetch reuse still holds the copy"
    );
    drop(reinstall.publish().unwrap());

    let refs = HashSet::from([digest.to_owned()]);
    CopyStore::startup(&home).sweep_unreferenced(&refs).unwrap();
    assert!(directory.is_dir(), "startup must retain a referenced copy");
    store.sweep_unreferenced(&no_refs).unwrap();
    assert!(
        !directory.exists(),
        "unreferenced and unheld copy was not swept"
    );
}

async fn leave_half_deleted_retired_copy(store: &Arc<CopyStore>) -> CopySpec {
    let verified = verified_sample().await;
    let spec = verified.spec.clone();
    let digest = copy_name(&spec).unwrap();
    drop(store.clone().stage(verified).unwrap().publish().unwrap());

    store.lock().remove_retired_once = Some(|root, digest| {
        root.child(digest)?.remove_file(MANIFEST).unwrap();
        Err(io::ErrorKind::PermissionDenied.into())
    });
    store.retire(&[digest.to_owned()]);

    let directory = store.root.join(digest);
    assert!(!directory.join(MANIFEST).exists());
    assert!(directory.join(MODULE_SLOT).is_file());
    assert!(matches!(store.load(&spec), Err(CopyInvalid)));
    spec
}

#[tokio::test]
async fn stage_recovers_from_a_half_deleted_retired_copy() {
    let scratch = ScratchDir::new("ability-copy-retired-stage");
    let home = scratch.path().canonicalize().unwrap();
    let store = Arc::new(CopyStore::startup(&home));
    let spec = leave_half_deleted_retired_copy(&store).await;
    let directory = store.root.join(copy_name(&spec).unwrap());

    let staged = store
        .clone()
        .stage(verified_sample().await)
        .expect("retired leftovers must not block staging a fresh copy");
    assert!(!directory.exists(), "staging must not publish the copy");
    let _hold = staged.publish().unwrap();
    assert!(store.load(&spec).is_ok());
}

#[tokio::test]
async fn load_prefetched_recovers_from_a_half_deleted_retired_copy() {
    let scratch = ScratchDir::new("ability-copy-retired-load");
    let home = scratch.path().canonicalize().unwrap();
    let store = Arc::new(CopyStore::startup(&home));
    let spec = leave_half_deleted_retired_copy(&store).await;

    let prefetched = store
        .load_prefetched(&spec.pin)
        .expect("retired leftovers must not block falling back to the catalog");
    assert!(prefetched.is_none());
    assert!(!store.root.join(copy_name(&spec).unwrap()).exists());
}

#[tokio::test]
async fn invalid_copy_is_not_replaced_while_held_or_referenced() {
    let scratch = ScratchDir::new("ability-copy-invalid-held");
    let home = scratch.path().canonicalize().unwrap();
    let store = Arc::new(CopyStore::startup(&home));
    let verified = verified_sample().await;
    let spec = verified.spec.clone();
    let digest = copy_name(&spec).unwrap();
    let directory = store.root.join(digest);
    let hold = store.clone().stage(verified).unwrap().publish().unwrap();
    store.retire(&[digest.to_owned()]);
    fs::remove_file(directory.join(MANIFEST)).unwrap();

    assert!(store.load_prefetched(&spec.pin).is_err());
    assert!(store.clone().stage(verified_sample().await).is_err());
    assert!(directory.join(MODULE_SLOT).is_file());

    store.keep_referenced(&HashSet::from([digest.to_owned()]));
    drop(hold);
    assert!(store.load_prefetched(&spec.pin).is_err());
    assert!(store.stage(verified_sample().await).is_err());
    assert!(directory.join(MODULE_SLOT).is_file());
}

#[tokio::test]
async fn publish_refuses_a_copy_changed_after_staging() {
    let scratch = ScratchDir::new("ability-copy-final-verify");
    let home = scratch.path().canonicalize().unwrap();
    let store = Arc::new(CopyStore::startup(&home));
    let staged = store.clone().stage(verified_sample().await).unwrap();
    let module = store
        .root
        .join(staged.temp.as_ref().unwrap())
        .join(MODULE_SLOT);
    let mut bytes = fs::read(&module).unwrap();
    bytes[0] ^= 1;
    fs::write(module, bytes).unwrap();
    assert_eq!(
        staged.publish().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[tokio::test]
async fn missing_or_altered_copy_counts_invalid_and_keeps_the_verified_snapshot() {
    let scratch = ScratchDir::new("ability-copy-replaced");
    let home = scratch.path().canonicalize().unwrap();
    let store = Arc::new(CopyStore::startup(&home));
    let verified = verified_sample().await;
    let spec = verified.spec.clone();
    let dir = store.root.join(copy_name(&spec).unwrap());
    let before = health_counts().0;
    assert!(matches!(store.load(&spec), Err(CopyInvalid)));
    drop(store.clone().stage(verified).unwrap().publish().unwrap());
    let loaded = store.load(&spec).unwrap();
    let restarted = Arc::new(CopyStore::startup(&home));

    for member in MEMBER_NAMES {
        let path = dir.join(member);
        let bytes = fs::read(&path).unwrap();
        let mut corrupt = bytes.clone();
        if member == MODULE_SLOT {
            corrupt[0] ^= 1;
        } else {
            // Change the digest without changing any parsed value or the file size.
            assert_eq!(corrupt.pop(), Some(b' '));
            corrupt.push(b'\n');
        }
        fs::write(&path, corrupt).unwrap();
        assert!(
            matches!(restarted.load(&spec), Err(CopyInvalid)),
            "{member}"
        );
        fs::write(&path, bytes).unwrap();
    }

    let mut replaced = loaded.package.manifest().clone();
    replaced["title"] = serde_json::json!("Not the verified metadata");
    fs::write(
        dir.join("replacement"),
        serde_json::to_vec(&replaced).unwrap(),
    )
    .unwrap();
    fs::rename(dir.join("replacement"), dir.join(ABILITY_SLOT)).unwrap();
    // Replace the module with different bytes of the same size, not merely a short read.
    let mut module = loaded.package.module_bytes().unwrap().to_vec();
    module[0] ^= 1;
    fs::write(dir.join("replacement"), module).unwrap();
    fs::rename(dir.join("replacement"), dir.join(MODULE_SLOT)).unwrap();

    assert!(matches!(restarted.load(&spec), Err(CopyInvalid)));
    assert!(health_counts().0 >= before + 5);
    assert_eq!(loaded.package.manifest()["title"], "Package sample");
    assert_eq!(
        loaded.package.module_bytes().unwrap(),
        super::super::tests::MODULE
    );

    #[cfg(feature = "test-support")]
    {
        use cerebellum_ability_host::{CallHandler, CallKind, Cancel, Module, ReplySlot};
        struct NoCalls;
        impl CallHandler for NoCalls {
            fn call(&self, _: CallKind, _: Vec<u8>, _: ReplySlot) {
                panic!("sample needs no host calls");
            }
        }
        let module = Module::load(loaded.package.module_bytes().unwrap()).unwrap();
        let out = module.invoke(
            "sample.read",
            b"{}",
            std::time::Instant::now() + Duration::from_secs(5),
            &Cancel::new(),
            &NoCalls,
        );
        assert_eq!(out.result.unwrap(), br#"{"ok":{}}"#);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn load_refuses_a_member_or_directory_link_even_with_matching_bytes() {
    use std::os::unix::fs::symlink;

    let scratch = ScratchDir::new("ability-copy-link");
    let home = scratch.path().canonicalize().unwrap();
    let store = Arc::new(CopyStore::startup(&home));
    let verified = verified_sample().await;
    let spec = verified.spec.clone();
    let dir = store.root.join(copy_name(&spec).unwrap());
    drop(store.clone().stage(verified).unwrap().publish().unwrap());

    let outside = home.join(MODULE_SLOT);
    fs::rename(dir.join(MODULE_SLOT), &outside).unwrap();
    symlink(&outside, dir.join(MODULE_SLOT)).unwrap();
    assert!(matches!(store.load(&spec), Err(CopyInvalid)));
    fs::remove_file(dir.join(MODULE_SLOT)).unwrap();
    fs::rename(outside, dir.join(MODULE_SLOT)).unwrap();

    let outside = home.join("lookalike");
    fs::rename(&dir, &outside).unwrap();
    symlink(&outside, &dir).unwrap();
    assert!(matches!(store.load(&spec), Err(CopyInvalid)));
    store.sweep_unreferenced(&HashSet::new()).unwrap();
    assert!(outside.join(MODULE_SLOT).is_file());
}

#[test]
fn store_root_is_joined_one_folder_name_at_a_time() {
    // On a Unix host `join("a/b")` and `join("a").join("b")` build identical
    // bytes, so the built path alone can't show a `/` kept inside one name;
    // also check the names the root is joined from.
    for name in ROOT_BELOW_MODULE {
        assert!(!name.is_empty() && !name.contains(['/', '\\']), "{name:?}");
    }
    let home = Path::new("data-home");
    let store = CopyStore::at_data_home(home);
    let names: Vec<_> = store
        .root
        .strip_prefix(home)
        .unwrap()
        .components()
        .map(|component| component.as_os_str().to_str().unwrap())
        .collect();
    assert_eq!(names, ["cortexkit", "cerebellum", "abilities", "packages"]);
}

/// Drop the `\\?\` prefix that `canonicalize` adds on Windows. Production data
/// homes come from `%LOCALAPPDATA%` as plain `C:\...` paths, and joining onto a
/// `\\?\` path rewrites every `/` as `\`, which would hide a `/` kept inside
/// one name.
#[cfg(windows)]
fn plain_windows_path(path: &Path) -> PathBuf {
    let text = path.to_str().unwrap();
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text))
}

#[cfg(windows)]
#[tokio::test]
async fn windows_store_at_a_plain_data_home_sweeps_a_missing_folder_and_installs_a_copy() {
    let scratch = ScratchDir::new("ability-copy-plain-home");
    let home = plain_windows_path(&scratch.path().canonicalize().unwrap());
    assert!(!home.to_str().unwrap().starts_with(r"\\?\"));
    // As on a fresh install: every folder above the store exists, the store's own does not.
    fs::create_dir_all(module_directory(&home).join("abilities")).unwrap();
    let store = Arc::new(CopyStore::at_data_home(&home));
    assert!(!store.root.exists());

    // `sweep_temps` and `sweep_unreferenced` raise the sweep-failure count
    // exactly when the sweep returns an error. The count itself is shared with
    // tests that fail sweeps on purpose, so check the results instead.
    store.sweep(None).unwrap();
    store.sweep_unreferenced(&HashSet::new()).unwrap();

    let verified = verified_sample().await;
    let spec = verified.spec.clone();
    let installed = store.clone().stage(verified).unwrap().publish().unwrap();
    assert!(store.root.join(copy_name(&spec).unwrap()).is_dir());
    assert!(store.load(&spec).is_ok());
    let (prefetched, _copy) = store.load_prefetched(&spec.pin).unwrap().unwrap();
    assert!(prefetched == spec);
    drop(installed);
}
