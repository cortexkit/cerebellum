use std::{fs, path::PathBuf};

use cortexkit_test_support::ScratchDir;

use super::*;

struct Prefetch {
    home: ScratchDir,
    root: PathBuf,
    check: Check,
    packages: Vec<Value>,
}

impl Prefetch {
    async fn new(packages: Vec<Published>, change: Option<Change>) -> Self {
        let home = ScratchDir::new("ability-prefetch");
        let path = home.path().canonicalize().unwrap();
        let root = path.join("cortexkit/cerebellum/abilities/packages");
        let mut check = Check::new(packages, change, 0).await;
        Arc::get_mut(check.planes.catalog.as_mut().unwrap())
            .unwrap()
            .copies = Some(Arc::new(CopyStore::startup(&path)));
        let packages = check.pins.clone();
        Self {
            home,
            root,
            check,
            packages,
        }
    }

    async fn run(&self) -> (FrameType, Value) {
        call(
            &self.check.planes,
            "catalog_consumer.prefetch",
            &self.packages,
        )
        .await
    }

    fn assert_no_copies(&self) {
        assert!(self.home.path().exists());
        match fs::read_dir(&self.root) {
            Ok(entries) => assert_eq!(entries.count(), 0, "staging or published copy left behind"),
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
        }
    }

    async fn assert_refused(&self, index: usize, code: &str) {
        assert_eq!(
            self.run().await,
            (
                FrameType::Response,
                json!({
                    "result": {"ready": false, "refusals": [{
                        "package": self.packages[index]["name"], "reason": code,
                    }]}
                })
            )
        );
        self.assert_no_copies();
    }
}

#[tokio::test]
async fn catalog_member_paths_survive_check_prefetch_and_offline_load() {
    for (manifest_path, module_path) in [
        ("ability.json", "ability.wasm"),
        ("data/ability.json", "lib/AUX/ability.wasm"),
        ("ability.json", "module.wasm"),
    ] {
        let mut fixture = Fixture::new().with_member_paths(manifest_path, module_path);
        fixture.ability["platforms"] = json!(["macos", "linux", "windows"]);
        fixture.ck["body"]["ability"]["platforms"] = fixture.ability["platforms"].clone();
        fixture.extra.push(("GUIDE.md".into(), b"guide".to_vec()));
        let expected_module = fixture.module.clone();
        let expected_ability = fixture.ability.clone();
        let prefetch = Prefetch::new(vec![fixture.publish()], None).await;

        prefetch.check.accepted().await;
        assert_eq!(
            prefetch.run().await,
            (FrameType::Response, json!({"result": {"ready": true}}))
        );

        let store = Arc::new(CopyStore::startup(
            &prefetch.home.path().canonicalize().unwrap(),
        ));
        let pin = serde_json::from_value(prefetch.packages[0].clone()).unwrap();
        let (spec, cached) = store.load_prefetched(&pin).unwrap().unwrap();
        let applied = store.load(&spec).unwrap();
        for loaded in [&cached, &applied] {
            assert_eq!(loaded.package.manifest(), &expected_ability);
            assert_eq!(
                loaded.package.module_bytes(),
                Some(expected_module.as_slice())
            );
        }
        assert_eq!(
            *prefetch.check.catalog.requests.lock().unwrap(),
            [
                "open",
                "ck.json",
                manifest_path,
                module_path,
                "open",
                ARCHIVE,
                "ck.json",
                manifest_path,
                module_path,
            ]
        );
    }
}

#[tokio::test]
async fn prefetch_verifies_multichunk_archive_and_members_and_stores_only_loader_files() {
    let mut fixture = Fixture::new();
    fixture.module.resize(1_048_576 + 2, 0);
    fixture
        .extra
        .push(("README.md".into(), b"not needed by the loader".to_vec()));
    let package = fixture.publish();
    let expected = package
        .files
        .iter()
        .filter(|(path, _)| path != "README.md")
        .cloned()
        .collect::<Vec<_>>();
    let prefetch = Prefetch::new(vec![package], None).await;

    assert_eq!(
        prefetch.run().await,
        (FrameType::Response, json!({"result": {"ready": true}}))
    );
    assert_eq!(
        *prefetch.check.catalog.requests.lock().unwrap(),
        [
            "open",
            ARCHIVE,
            ARCHIVE,
            "ck.json",
            "ability.json",
            "module.wasm",
            "module.wasm"
        ]
    );
    let path = prefetch
        .root
        .join(prefetch.packages[0]["archive_sha256"].as_str().unwrap());
    assert_eq!(fs::read_dir(&prefetch.root).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&path).unwrap().count(), 3);
    for (name, bytes) in expected {
        assert_eq!(fs::read(path.join(name)).unwrap(), bytes);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let identity = fs::metadata(&path).unwrap().ino();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o700);
        assert_eq!(
            fs::metadata(path.join("module.wasm")).unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(prefetch.run().await.1["result"]["ready"], true);
        assert_eq!(
            fs::metadata(&path).unwrap().ino(),
            identity,
            "replaced a complete copy"
        );
    }
}

fn changed_total(reply: &mut Value) {
    if reply["offset"] == 0 {
        reply["bytes"] = json!("YQ==");
    } else {
        reply["total"] = json!(reply["total"].as_u64().unwrap() + 1);
    }
}

#[tokio::test]
async fn malformed_archive_or_member_chunks_leave_neither_copy_nor_temp() {
    type Fault = (&'static str, fn(&mut Value), &'static str);
    let faults: &[Fault] = &[
        ("changed total", changed_total, "package_mismatch"),
        (
            "early empty",
            |r| r["bytes"] = json!(""),
            "package_mismatch",
        ),
        (
            "catalog bound",
            |r| r["total"] = json!(10_485_761),
            "package_too_large",
        ),
        (
            "encoded overrun",
            |r| {
                r["total"] = json!(1);
                r["bytes"] = json!("AAAAAA==");
            },
            "package_mismatch",
        ),
        (
            "decoded overrun",
            |r| {
                r["total"] = json!(1);
                r["bytes"] = json!("AAAA");
            },
            "package_mismatch",
        ),
        (
            "wrong offset",
            |r| r["offset"] = json!(1),
            "package_mismatch",
        ),
        (
            "bad padding",
            |r| r["bytes"] = json!("AB=="),
            "package_mismatch",
        ),
    ];
    for path in [ARCHIVE, "ck.json", "ability.json", "module.wasm"] {
        for &(name, fault, code) in faults {
            let prefetch = Prefetch::new(
                vec![Fixture::new().publish()],
                Some(Change::Chunk(path, fault)),
            )
            .await;
            let (ty, reply) = prefetch.run().await;
            assert_eq!(ty, FrameType::Response, "{path}: {name}: {reply}");
            assert_eq!(reply["result"]["ready"], false, "{path}: {name}: {reply}");
            assert_eq!(
                reply["result"]["refusals"][0]["reason"], code,
                "{path}: {name}: {reply}"
            );
            prefetch.assert_no_copies();
        }
    }
}

#[tokio::test]
async fn corrupt_chunk_does_not_publish_previously_staged_package_either() {
    let first = Fixture::new().publish();
    let mut second = Fixture::new();
    second.ck["name"] = json!("@acme/ability-second");
    second.ability["name"] = second.ck["name"].clone();
    let mut second = second.publish();
    second.archive[0] ^= 1;

    let prefetch = Prefetch::new(vec![first, second], None).await;
    prefetch.assert_refused(1, "package_mismatch").await;
    assert_eq!(
        *prefetch.check.catalog.requests.lock().unwrap(),
        [
            "open",
            ARCHIVE,
            "ck.json",
            "ability.json",
            "module.wasm",
            ARCHIVE
        ]
    );
}

#[tokio::test]
async fn prefetch_reports_invalid_identity_and_inventory_limits_as_rows() {
    let mut invalid = Fixture::new();
    invalid.ability["version"] = json!("2.0.0");
    Prefetch::new(vec![invalid.publish()], None)
        .await
        .assert_refused(0, "package_invalid")
        .await;

    let mut oversized = Fixture::new();
    oversized
        .extra
        .extend((0..999).map(|i| (format!("extra-{i}"), vec![])));
    Prefetch::new(vec![oversized.publish()], None)
        .await
        .assert_refused(0, "package_too_large")
        .await;
}

#[tokio::test]
async fn prefetch_accepts_unlisted_platform_and_unenforceable_reach() {
    let mut fixture = Fixture::new();
    fixture.ability["platforms"] = json!(if cfg!(target_os = "windows") {
        ["linux"]
    } else {
        ["windows"]
    });
    fixture.ck["body"]["ability"]["platforms"] = fixture.ability["platforms"].clone();
    let prefetch = Prefetch::new(vec![fixture.publish()], None).await;
    assert_eq!(prefetch.run().await.1, json!({"result": {"ready": true}}));

    let prefetch = Prefetch::new(vec![Fixture::new().publish()], None).await;
    assert_eq!(prefetch.run().await.1, json!({"result": {"ready": true}}));
}

#[tokio::test]
async fn prefetch_local_write_failure_is_an_rpc_error() {
    let prefetch = Prefetch::new(vec![Fixture::new().publish()], None).await;
    let abilities = prefetch.root.parent().unwrap();
    fs::create_dir_all(abilities.parent().unwrap()).unwrap();
    fs::write(abilities, b"blocks creation of the packages directory").unwrap();
    let (ty, reply) = prefetch.run().await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "unavailable");
    assert!(!prefetch.root.exists());
}

#[tokio::test]
async fn prefetch_read_failure_is_an_rpc_error() {
    let prefetch = Prefetch::new(
        vec![Fixture::new().publish()],
        Some(Change::Refuse(ARCHIVE, "blob_io")),
    )
    .await;
    let (ty, reply) = prefetch.run().await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "unavailable");
    prefetch.assert_no_copies();
}
