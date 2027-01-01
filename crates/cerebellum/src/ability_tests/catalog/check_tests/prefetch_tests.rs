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
        for_tests::set_copies(
            Arc::get_mut(check.planes.catalog.as_mut().unwrap()).unwrap(),
            Arc::new(CopyStore::startup(&path)),
        );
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

    async fn health(&self) -> Value {
        let frame = request(0, json!({"op":"health.check"}));
        let (writer, mut outgoing) = mpsc::channel(1);
        crate::handle_frame_for_test(frame, &writer, &self.check.planes)
            .await
            .unwrap();
        let (kind, body) = decode(outgoing.try_recv().unwrap());
        assert_eq!(kind, FrameType::Response, "{body}");
        body["metrics"]["ability_install_last_package_refusal"].clone()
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
    let full_name = format!("{}.wasm", "n".repeat(95));
    let full_path = format!("{}/{}.wasm", "p".repeat(155), "n".repeat(94));
    for (manifest_path, module_path) in [
        ("ability.json", "ability.wasm"),
        ("data/ability.json", "lib/AUX/ability.wasm"),
        ("ability.json", "module.wasm"),
        ("ability.json", full_name.as_str()),
        ("data/ability.json", full_path.as_str()),
    ] {
        let mut fixture = Fixture::new().with_member_paths(manifest_path, module_path);
        fixture.ability["platforms"] = json!(["macos", "linux", "windows"]);
        fixture.ck["body"]["ability"]["platforms"] = fixture.ability["platforms"].clone();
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
            ["open", "ck.json", ARCHIVE, "open", "ck.json", ARCHIVE,]
        );
    }
}

#[tokio::test]
async fn catalog_refuses_ustar_member_that_disagrees_with_ck_json_digest() {
    let path = "lib/ability.wasm";
    for wrong_length in [false, true] {
        let package = Fixture::new()
            .with_member_paths("data/ability.json", path)
            .publish_with(|_, files| {
                let bytes = &mut files.iter_mut().find(|(name, _)| name == path).unwrap().1;
                if wrong_length {
                    bytes.pop();
                } else {
                    bytes[0] ^= 1;
                }
            });
        let prefetch = Prefetch::new(vec![package], None).await;
        prefetch.check.assert_row("package_mismatch", path).await;
        prefetch.assert_refused(0, "package_mismatch").await;
    }
}

#[tokio::test]
async fn prefetch_rejects_archive_manifest_different_from_the_pinned_blob() {
    let mut package = Fixture::new().publish();
    package.manifest.push(b'\n');
    package.pin["manifest_sha256"] = json!(digest(&package.manifest));
    let prefetch = Prefetch::new(vec![package], None).await;
    prefetch
        .check
        .assert_row("package_mismatch", "archive/ck.json")
        .await;
    prefetch.assert_refused(0, "package_mismatch").await;
}

#[tokio::test]
async fn prefetch_rejects_archive_with_a_second_header_for_the_same_path() {
    let mut package = Fixture::new().publish();
    package.archive.truncate(package.archive.len() - 1024);
    let duplicate_offset = package.archive.len();
    append_ustar(&mut package.archive, "module.wasm", MODULE);
    package.archive.extend_from_slice(&[0; 1024]);
    package.pin["archive_sha256"] = json!(digest(&package.archive));
    let prefetch = Prefetch::new(vec![package], None).await;
    prefetch
        .check
        .assert_row(
            "archive_invalid",
            &format!("path_duplicate at byte {duplicate_offset}"),
        )
        .await;
    prefetch.assert_refused(0, "archive_invalid").await;
}

#[tokio::test]
async fn prefetch_health_records_overwrites_and_clears_the_last_refusal() {
    let mut broken = Fixture::new().publish();
    broken.archive.truncate(broken.archive.len() - 1024);
    let duplicate_offset = broken.archive.len();
    append_ustar(&mut broken.archive, "module.wasm", MODULE);
    broken.archive.extend_from_slice(&[0; 1024]);
    broken.pin["archive_sha256"] = json!(digest(&broken.archive));

    let mut updated = Fixture::new();
    updated.ability["version"] = json!("1.1.0");
    updated.ck["version"] = updated.ability["version"].clone();
    let mismatch = updated.publish_with(|_, files| files.retain(|(path, _)| path != "GUIDE.md"));
    let mut other = Fixture::new();
    other.ability["name"] = json!("@acme/ability-other");
    other.ck["name"] = other.ability["name"].clone();
    let prefetch = Prefetch::new(
        vec![broken, mismatch, other.publish(), Fixture::new().publish()],
        None,
    )
    .await;
    let planes = &prefetch.check.planes;
    let run = |index| {
        call(
            planes,
            "catalog_consumer.prefetch",
            std::slice::from_ref(&prefetch.packages[index]),
        )
    };
    assert!(prefetch.health().await.is_null());
    let before = crate::event_publish::unix_now_ms();
    assert_eq!(
        run(0).await,
        (
            FrameType::Response,
            json!({"result":{"ready":false,"refusals":[{"package":"@acme/ability-sample","reason":"archive_invalid"}]}})
        )
    );
    let mut last = prefetch.health().await;
    let when = last
        .as_object_mut()
        .unwrap()
        .remove("unix_ms")
        .unwrap()
        .as_u64()
        .unwrap();
    assert!((before..=crate::event_publish::unix_now_ms()).contains(&when));
    assert_eq!(
        last,
        json!({"package":"@acme/ability-sample","version":"1.0.0","reason":"archive_invalid","rule":"path_duplicate","offset":duplicate_offset,"member":"module.wasm"})
    );

    assert_eq!(
        run(1).await.1["result"]["refusals"][0]["reason"],
        "package_mismatch"
    );
    let last = prefetch.health().await;
    assert_eq!(last["version"], "1.1.0");
    assert_eq!(last["reason"], "package_mismatch");
    assert_eq!(last["rule"], "member_missing");
    assert_eq!(last["member"], "GUIDE.md");
    assert!(last["offset"].is_null());
    let ready = (FrameType::Response, json!({"result":{"ready":true}}));
    assert_eq!(run(2).await, ready);
    assert_eq!(prefetch.health().await, last);
    assert_eq!(run(3).await, ready);
    assert!(prefetch.health().await.is_null());
}

#[tokio::test]
async fn prefetch_health_replaces_earlier_refusal_with_size_and_rpc_failures() {
    for (change, frame_type, reason) in [
        (
            Change::Chunk(ARCHIVE, |r| r["total"] = json!(10_485_761)),
            FrameType::Response,
            "package_too_large",
        ),
        (
            Change::Refuse(ARCHIVE, "blob_io"),
            FrameType::Error,
            "unavailable",
        ),
    ] {
        let mut invalid = Fixture::new();
        invalid.ck["body"]["capability"]["guide"] = json!("missing.md");
        let prefetch = Prefetch::new(
            vec![invalid.publish(), Fixture::new().publish()],
            Some(change),
        )
        .await;
        let run = |index| {
            call(
                &prefetch.check.planes,
                "catalog_consumer.prefetch",
                std::slice::from_ref(&prefetch.packages[index]),
            )
        };
        assert_eq!(
            run(0).await.1["result"]["refusals"][0]["reason"],
            "package_invalid"
        );
        assert_eq!(prefetch.health().await["reason"], "package_invalid");

        let (ty, reply) = run(1).await;
        assert_eq!(ty, frame_type);
        if ty == FrameType::Error {
            assert_eq!(reply["code"], reason);
        } else {
            assert_eq!(reply["result"]["refusals"][0]["reason"], reason);
        }
        let health = prefetch.health().await;
        assert_eq!(health["package"], prefetch.packages[1]["name"]);
        assert_eq!(health["version"], prefetch.packages[1]["version"]);
        assert_eq!(health["reason"], reason);
        assert_eq!(health["rule"], "archive");
        prefetch.assert_no_copies();
    }
}

#[tokio::test]
async fn catalog_rejects_invalid_role_paths_and_unlisted_manifests() {
    let too_long = format!("{}/{}.wasm", "p".repeat(155), "n".repeat(95));
    let invalid_split = format!("{}/test.wasm", "p".repeat(156));
    for (role, path, field) in [
        ("module", "lib/\0test.wasm", "/body/ability/module"),
        ("module", "lib/é.wasm", "/body/ability/module"),
        ("module", "lib//test.wasm", "/body/ability/module"),
        ("module", "lib/./test.wasm", "/body/ability/module"),
        ("module", &too_long, "/body/ability/module"),
        ("module", &invalid_split, "/body/ability/module"),
        ("manifest", "missing/ability.json", "/body/ability/manifest"),
        ("manifest", "Data/ability.json", "/body/ability/manifest"),
    ] {
        let mut fixture = Fixture::new().with_member_paths("data/ability.json", "lib/test.wasm");
        fixture.ck["body"]["ability"][role] = json!(path);
        let prefetch = Prefetch::new(vec![fixture.publish()], None).await;
        prefetch.check.assert_row("package_invalid", field).await;
        assert_eq!(
            *prefetch.check.catalog.requests.lock().unwrap(),
            ["open", "ck.json"]
        );
        prefetch.assert_refused(0, "package_invalid").await;
    }
}

#[tokio::test]
async fn catalog_rejects_invalid_duplicate_and_reserved_inventory_paths() {
    let too_long = format!("{}/{}", "p".repeat(155), "n".repeat(100));
    let invalid_split = "n".repeat(101);
    for path in [
        "lib/\0extra",
        "lib/é",
        "lib//extra",
        "lib/./extra",
        "module.wasm",
        "ck.json",
        "CK.JSON",
        &too_long,
        &invalid_split,
    ] {
        let package = Fixture::new().publish_with(|ck, _| {
            let mut value: Value = serde_json::from_slice(ck).unwrap();
            value["files"].as_array_mut().unwrap().push(json!({
                "path": path, "bytes": 0, "sha256": digest(b""),
            }));
            *ck = serde_json::to_vec(&value).unwrap();
        });
        let prefetch = Prefetch::new(vec![package], None).await;
        prefetch
            .check
            .assert_row("package_invalid", "/files/path")
            .await;
        assert_eq!(
            *prefetch.check.catalog.requests.lock().unwrap(),
            ["open", "ck.json"]
        );
        prefetch.assert_refused(0, "package_invalid").await;
    }
}

#[tokio::test]
async fn prefetch_checks_inventory_in_both_directions_even_for_unselected_members() {
    type Edit = fn(&mut Vec<(String, Vec<u8>)>);
    let edits: [(&str, Edit); 3] = [
        ("GUIDE.md", |files| {
            files.retain(|(path, _)| path != "GUIDE.md")
        }),
        ("unlisted.txt", |files| {
            files.push(("unlisted.txt".into(), vec![]))
        }),
        ("GUIDE.md", |files| {
            files
                .iter_mut()
                .find(|(path, _)| path == "GUIDE.md")
                .unwrap()
                .1[0] ^= 1
        }),
    ];
    for (path, edit) in edits {
        let package = Fixture::new().publish_with(|_, files| edit(files));
        let prefetch = Prefetch::new(vec![package], None).await;
        prefetch.check.assert_row("package_mismatch", path).await;
        prefetch.assert_refused(0, "package_mismatch").await;
    }
}

#[tokio::test]
async fn check_and_prefetch_refuse_understated_acts() {
    let mut fixture = Fixture::new();
    fixture.ability["operations"][0]["acts"] = json!(true);
    fixture.ck["body"]["ability"]["actions"] = json!({"reads": 0, "acts": 0});
    let prefetch = Prefetch::new(vec![fixture.publish()], None).await;
    prefetch
        .check
        .assert_row("package_invalid", "/body/ability/actions/acts")
        .await;
    prefetch.assert_refused(0, "package_invalid").await;
}

#[tokio::test]
async fn prefetch_refuses_wasm_without_the_host_abi() {
    let mut fixture = Fixture::new();
    fixture.module = b"\0asm\x01\0\0\0".to_vec();
    let prefetch = Prefetch::new(vec![fixture.publish()], None).await;
    prefetch
        .check
        .assert_row("package_invalid", "/body/ability/module")
        .await;
    prefetch.assert_refused(0, "package_invalid").await;
}

#[tokio::test]
async fn prefetch_checks_the_declared_guide_and_its_byte_limit() {
    for (path, bytes) in [
        ("missing.md", b"# Guide\n".to_vec()),
        ("GUIDE.md", vec![0xff]),
        ("GUIDE.md", vec![b'x'; 16_385]),
    ] {
        let mut fixture = Fixture::new();
        fixture.ck["body"]["capability"]["guide"] = json!(path);
        fixture.extra[0].1 = bytes;
        let prefetch = Prefetch::new(vec![fixture.publish()], None).await;
        prefetch
            .check
            .assert_row("package_invalid", "/body/capability/guide")
            .await;
        prefetch.assert_refused(0, "package_invalid").await;
    }
    let mut fixture = Fixture::new();
    // The largest accepted guide, which still names the fixture's operation.
    let mut guide = b"sample.read ".to_vec();
    guide.resize(16_384, b'x');
    fixture.extra[0].1 = guide;
    let prefetch = Prefetch::new(vec![fixture.publish()], None).await;
    assert_eq!(
        prefetch.run().await,
        (FrameType::Response, json!({"result":{"ready":true}}))
    );
}

#[tokio::test]
async fn prefetch_verifies_members_from_multichunk_archive_and_stores_only_loader_files() {
    let mut fixture = Fixture::new();
    fixture
        .extra
        .push(("README.md".into(), vec![b'a'; 1_048_576 + 2]));
    let mut ability = serde_json::to_vec(&fixture.ability).unwrap();
    ability.push(b' ');
    let module = fixture.module.clone();
    let package = fixture.publish();
    let expected = [
        ("ck.json", package.manifest.clone()),
        ("ability.json", ability),
        ("module.wasm", module),
    ];
    let prefetch = Prefetch::new(vec![package], None).await;

    assert_eq!(
        prefetch.run().await,
        (FrameType::Response, json!({"result": {"ready": true}}))
    );
    assert_eq!(
        *prefetch.check.catalog.requests.lock().unwrap(),
        ["open", "ck.json", ARCHIVE, ARCHIVE]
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
async fn malformed_chunks_are_refused_in_check_and_leave_no_prefetch_copy() {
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
    for (path, field) in [(ARCHIVE, "archive"), ("ck.json", "ck.json")] {
        for &(name, fault, code) in faults {
            let prefetch = Prefetch::new(
                vec![Fixture::new().publish()],
                Some(Change::Chunk(path, fault)),
            )
            .await;
            prefetch.check.assert_row(code, field).await;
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
        ["open", "ck.json", ARCHIVE, "ck.json", ARCHIVE]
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
