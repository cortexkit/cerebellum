use super::*;
use cortexkit_test_support::ScratchDir;
use std::{fs, path::Path};

const NAME: &str = "@acme/ability-window";
const MANIFEST: &str = include_str!("../../../../tests/fixtures/test-ability-package.json");
const VALID_WASM: &[u8] = include_bytes!(
    "../../../../../cerebellum-ability/tests/vectors/package-v1/valid-reach/@acme/ability-sample/module.wasm"
);

fn write_package(folder: &Path, name: &str, manifest: &[u8], module: &[u8]) {
    let path = folder.join(name);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("ability.json"), manifest).unwrap();
    fs::write(path.join("module.wasm"), module).unwrap();
}

#[cfg(not(feature = "test-support"))]
#[tokio::test]
async fn package_on_disk_does_not_resolve_without_test_support() {
    let folder = ScratchDir::new("packaged-feature-off");
    write_package(folder.path(), NAME, MANIFEST.as_bytes(), VALID_WASM);
    let fixture = Fixture::new(None);
    fixture.head();
    let (_, reply) = fixture
        .call(CHANNEL, NAME, "echo", json!({"from_ms":0,"to_ms":10}), None)
        .await;
    assert_eq!(reply["outcome"], "ability_unknown");
    assert_eq!(fixture.service.opens(), 0);
}

#[cfg(feature = "test-support")]
fn fixture(folder: &Path) -> Fixture {
    let mut planes =
        Planes::with_test_ability_packages(Arc::new(HealthState::new()), folder.into());
    let source = Arc::new(FakeStore::default());
    Arc::get_mut(&mut planes.management).unwrap().abilities =
        AbilityPlane::new(Platform::Linux, source.clone(), true);
    let fixture = Fixture::with_planes(planes, source);
    fixture.head();
    fixture
}

#[cfg(feature = "test-support")]
fn seed(fixture: &Fixture) {
    let package =
        crate::management_dispatch::ability_access::resolve_package(&fixture.planes, NAME)
            .unwrap()
            .unwrap();
    let version = AbilityVersion::from_package(&package);
    let snapshot = fixture.store().snapshot(AGENT, NAME).unwrap();
    let row = GrantRow {
        agent_id: AGENT.into(),
        ability: version.ability,
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
        reach: version.reach,
        granted_at_ms: 1,
        machine_uuid: None,
        picks: Picks {
            apps: vec![],
            sites: vec![],
            stores: [(Token::Calendar.as_str().into(), ["second".into()].into())].into(),
        },
    };
    fixture
        .store()
        .compare_and_write(row, snapshot.stamp)
        .unwrap()
        .unwrap();
}

#[cfg(feature = "test-support")]
async fn echo(fixture: &Fixture, name: &str) -> Value {
    let (ty, reply) = fixture
        .call(CHANNEL, name, "echo", json!({"from_ms":0,"to_ms":10}), None)
        .await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    reply
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn invalid_packages_report_the_parser_reason_without_removing_a_grant() {
    let folder = ScratchDir::new("packaged-invalid");
    let fixture = fixture(folder.path());
    write_package(folder.path(), NAME, MANIFEST.as_bytes(), VALID_WASM);
    seed(&fixture);
    let mut mismatched: Value = serde_json::from_str(MANIFEST).unwrap();
    mismatched["name"] = json!("@acme/ability-other");
    for (manifest, field, reason) in [
        (b"broken".to_vec(), "", "manifest_not_json"),
        (
            serde_json::to_vec(&mismatched).unwrap(),
            "/name",
            "name_mismatch",
        ),
    ] {
        write_package(folder.path(), NAME, &manifest, VALID_WASM);
        let reply = echo(&fixture, NAME).await;
        assert_eq!(reply["outcome"], "package_invalid");
        assert_eq!(reply["detail"], json!({"field": field, "reason": reason}));
        assert!(fixture.store().snapshot(AGENT, NAME).unwrap().row.is_some());
    }
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn missing_package_runs_removal_before_a_restored_package_can_resolve() {
    let folder = ScratchDir::new("packaged-removed");
    let fixture = fixture(folder.path());
    write_package(folder.path(), NAME, MANIFEST.as_bytes(), VALID_WASM);
    seed(&fixture);
    fs::remove_dir_all(folder.path().join(NAME)).unwrap();
    assert_eq!(
        echo(&fixture, NAME).await["outcome"],
        "ability_not_installed"
    );
    assert!(fixture.store().snapshot(AGENT, NAME).unwrap().row.is_none());
    assert_eq!(echo(&fixture, NAME).await["outcome"], "ability_unknown");
    write_package(folder.path(), NAME, MANIFEST.as_bytes(), VALID_WASM);
    let (_, reply) = fixture
        .call(CHANNEL, NAME, "missing", json!({}), None)
        .await;
    assert_eq!(reply["outcome"], "ability_unknown_action");
    assert_eq!(reply["detail"]["operations"], json!(["echo"]));
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn platform_input_and_coverage_checks_precede_module_loading() {
    let folder = ScratchDir::new("packaged-module-loading");
    let fixture = fixture(folder.path());
    let mut off_platform: Value = serde_json::from_str(MANIFEST).unwrap();
    off_platform["platforms"] = json!(["macos", "windows"]);
    let invalid_wasm = b"not WebAssembly";
    write_package(
        folder.path(),
        NAME,
        &serde_json::to_vec(&off_platform).unwrap(),
        invalid_wasm,
    );
    assert_eq!(echo(&fixture, NAME).await["outcome"], "ability_unknown");

    write_package(folder.path(), NAME, MANIFEST.as_bytes(), invalid_wasm);
    let (_, reply) = fixture
        .call(
            CHANNEL,
            NAME,
            "echo",
            json!({"from_ms":0,"to_ms":10,"limit":"not-an-integer"}),
            None,
        )
        .await;
    let declaration: Value = serde_json::from_str(MANIFEST).unwrap();
    assert_eq!(reply["outcome"], "ability_input_invalid");
    assert_eq!(reply["detail"]["field"], "limit");
    assert_eq!(
        reply["detail"]["input_schema"],
        declaration["operations"][0]["input"]
    );

    fixture.bind(
        CHANNEL,
        "packaged-flow",
        true,
        Some(AGENT),
        true,
        ABILITY_USE_CAPABILITY,
    );
    assert_eq!(
        echo(&fixture, NAME).await["outcome"],
        "ability_grant_required"
    );
    seed(&fixture);
    assert_eq!(
        echo(&fixture, NAME).await["outcome"],
        "ability_module_invalid"
    );
    write_package(folder.path(), NAME, MANIFEST.as_bytes(), VALID_WASM);
    assert_eq!(echo(&fixture, NAME).await["outcome"], "ability_unavailable");
    assert_eq!(fixture.service.opens(), 0);
    assert!(fixture.source.steps.lock().unwrap().is_empty());
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn reserved_and_malformed_names_do_not_read_package_directories() {
    let folder = ScratchDir::new("packaged-names");
    let fixture = fixture(folder.path());
    fixture.seed(AGENT);
    write_package(folder.path(), CALENDAR, b"would fail to parse", VALID_WASM);
    let reply = fixture.calendar(None).await;
    assert_eq!(reply["ability"], CALENDAR);
    assert!(reply["result"]["items"].is_array());

    for name in [
        "@cortexkit/ability-other",
        "@Acme/ability-window",
        "@acme/ability--window",
    ] {
        write_package(folder.path(), name, b"would fail to parse", VALID_WASM);
        assert_eq!(
            echo(&fixture, name).await["outcome"],
            "ability_unknown",
            "{name}"
        );
    }
}

#[cfg(all(unix, feature = "test-support"))]
#[tokio::test]
async fn linked_scope_and_package_are_refused_before_reading_any_package_entry() {
    use std::os::unix::fs::symlink;

    let folder = ScratchDir::new("packaged-linked-entries");
    let target = ScratchDir::new("packaged-link-target");
    write_package(
        target.path(),
        "ability-window",
        b"would fail to parse",
        VALID_WASM,
    );
    let fixture = fixture(folder.path());
    let scope = folder.path().join("@acme");
    symlink(target.path(), &scope).unwrap();
    let assert_link = |reply: Value| {
        assert_eq!(reply["outcome"], "package_invalid");
        assert_eq!(reply["detail"], json!({"field":"","reason":"entry_link"}));
    };
    assert_link(echo(&fixture, NAME).await);

    fs::remove_file(&scope).unwrap();
    fs::create_dir(&scope).unwrap();
    symlink(
        target.path().join("not-there"),
        scope.join("ability-window"),
    )
    .unwrap();
    assert_link(echo(&fixture, NAME).await);
}
