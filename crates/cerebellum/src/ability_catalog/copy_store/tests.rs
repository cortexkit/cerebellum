use std::fs;

use cortexkit_test_support::ScratchDir;
use tokio::time::{Duration, Instant};

use super::{
    super::{
        check_tests::{Catalog, Fixture},
        reader::CatalogReader,
        route::CatalogOpener,
        verify::{read_archive, read_package as read_remote, Pin},
    },
    *,
};

async fn verified_sample() -> VerifiedPackage {
    let remote = Fixture::new().publish();
    let pin: Pin = serde_json::from_value(remote.pin.clone()).unwrap();
    let catalog = Catalog::new(vec![remote]);
    let mut route = catalog.open().await.unwrap();
    let mut reader = CatalogReader::new(route.as_mut(), Instant::now() + Duration::from_secs(5));
    read_archive(&mut reader, &pin).await.unwrap();
    read_remote(&mut reader, &pin).await.unwrap()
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

#[tokio::test]
async fn publish_refuses_a_copy_changed_after_staging() {
    let scratch = ScratchDir::new("ability-copy-final-verify");
    let home = scratch.path().canonicalize().unwrap();
    let store = Arc::new(CopyStore::startup(&home));
    let staged = store.clone().stage(verified_sample().await).unwrap();
    let module = store.root.join(staged.temp.as_ref().unwrap()).join(MODULE);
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

    for member in [MANIFEST, ABILITY, MODULE] {
        let path = dir.join(member);
        let bytes = fs::read(&path).unwrap();
        let mut corrupt = bytes.clone();
        if member == MODULE {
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
    fs::rename(dir.join("replacement"), dir.join(ABILITY)).unwrap();
    // Replace the module with different bytes of the same size, not merely a short read.
    let mut module = loaded.package.module_bytes().unwrap().to_vec();
    module[0] ^= 1;
    fs::write(dir.join("replacement"), module).unwrap();
    fs::rename(dir.join("replacement"), dir.join(MODULE)).unwrap();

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

    let outside = home.join(MODULE);
    fs::rename(dir.join(MODULE), &outside).unwrap();
    symlink(&outside, dir.join(MODULE)).unwrap();
    assert!(matches!(store.load(&spec), Err(CopyInvalid)));
    fs::remove_file(dir.join(MODULE)).unwrap();
    fs::rename(outside, dir.join(MODULE)).unwrap();

    let outside = home.join("lookalike");
    fs::rename(&dir, &outside).unwrap();
    symlink(&outside, &dir).unwrap();
    assert!(matches!(store.load(&spec), Err(CopyInvalid)));
    store.sweep_unreferenced(&HashSet::new()).unwrap();
    assert!(outside.join(MODULE).is_file());
}
