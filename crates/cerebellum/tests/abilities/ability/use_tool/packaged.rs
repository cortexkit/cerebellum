use super::*;
#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
use cerebellum::for_tests::abilities::use_tool::ABILITY_USE;
#[cfg(feature = "test-support")]
use cerebellum::{HealthState, Planes};
#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
use cerebellum_ability::items::Event;
#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
use cerebellum_ability_service::{
    ability::Refusal,
    for_tests::ability::status::{Block, Release},
};
#[cfg(feature = "test-support")]
use cerebellum_permissions::ability_grants::{GrantRow, Picks};
use cortexkit_test_support::ScratchDir;
#[cfg(feature = "test-support")]
use serde_json::Value;
use std::{fs, path::Path};
#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
use subc_protocol::Frame;
#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
use tokio::sync::mpsc;

const NAME: &str = "@acme/ability-window";
pub(super) const MANIFEST: &str = include_str!("../../../fixtures/test-ability-package.json");
pub(super) const VALID_WASM: &[u8] = include_bytes!(
    "../../../../../cerebellum-ability/tests/vectors/package-v1/valid-reach/@acme/ability-sample/module.wasm"
);

#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
use cerebellum_ability_service::for_tests::runtime::test_guest::{scripted_returning, STORE_GUEST};

pub(super) fn write_package(folder: &Path, name: &str, manifest: &[u8], module: &[u8]) {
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
    fixture_with_source(folder, FakeStore::default())
}

#[cfg(feature = "test-support")]
fn fixture_with_source(folder: &Path, source: FakeStore) -> Fixture {
    let mut planes =
        Planes::with_test_ability_packages(Arc::new(HealthState::new()), folder.into());
    let source = Arc::new(source);
    abilities_mut(&mut planes).abilities = stores::plane(Platform::Linux, source.clone()).into();
    let fixture = Fixture::with_planes(planes, source);
    fixture.head();
    fixture
}

#[cfg(feature = "test-support")]
fn seed(fixture: &Fixture) {
    let version = cerebellum::for_tests::abilities::package_version(&fixture.planes, NAME);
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
async fn a_fixture_miss_still_checks_the_package_folder_before_removing_access() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let folder = ScratchDir::new("packaged-callback-miss");
    write_package(folder.path(), NAME, MANIFEST.as_bytes(), VALID_WASM);
    let mut fixture = fixture(folder.path());
    let misses = Arc::new(AtomicUsize::new(0));
    let calls = misses.clone();
    cerebellum_ability_service::for_tests::ability::set_resolve(
        abilities_mut(&mut fixture.planes),
        Some(Box::new(move |name| {
            assert_eq!(name, NAME);
            calls.fetch_add(1, Ordering::Relaxed);
            None
        })),
    );

    // The read-only lookup must still find the valid package on disk.
    seed(&fixture);
    assert!(misses.swap(0, Ordering::Relaxed) > 0);
    let saved = fixture.store().snapshot(AGENT, NAME).unwrap().row.unwrap();
    write_package(folder.path(), NAME, b"broken", VALID_WASM);
    let reply = echo(&fixture, NAME).await;
    assert!(misses.swap(0, Ordering::Relaxed) > 0);
    assert_eq!(reply["outcome"], "package_invalid", "{reply}");
    assert_eq!(reply["detail"]["reason"], "manifest_not_json");
    assert_eq!(
        fixture.store().snapshot(AGENT, NAME).unwrap().row,
        Some(saved)
    );

    fs::remove_dir_all(folder.path().join(NAME)).unwrap();
    let reply = echo(&fixture, NAME).await;
    assert!(misses.load(Ordering::Relaxed) > 0);
    assert_eq!(reply["outcome"], "ability_not_installed", "{reply}");
    assert!(fixture.store().snapshot(AGENT, NAME).unwrap().row.is_none());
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

/// The package is there, so nobody uninstalled it.
#[cfg(feature = "test-support")]
#[tokio::test]
async fn a_package_for_another_system_keeps_every_saved_permission() {
    let folder = ScratchDir::new("packaged-off-platform");
    let fixture = fixture(folder.path());
    write_package(folder.path(), NAME, MANIFEST.as_bytes(), VALID_WASM);
    seed(&fixture);
    let mut other = fixture.store().snapshot(AGENT, NAME).unwrap().row.unwrap();
    other.agent_id = "other-agent".into();
    let stamp = fixture.store().snapshot("other-agent", NAME).unwrap().stamp;
    fixture
        .store()
        .compare_and_write(other, stamp)
        .unwrap()
        .unwrap();

    let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    manifest["platforms"] = json!(["macos", "windows"]);
    let manifest = serde_json::to_vec(&manifest).unwrap();
    write_package(folder.path(), NAME, &manifest, VALID_WASM);
    assert_eq!(echo(&fixture, NAME).await["outcome"], "ability_unknown");
    for agent in [AGENT, "other-agent"] {
        let kept = fixture.store().snapshot(agent, NAME).unwrap().row;
        assert!(kept.is_some(), "{agent}");
    }
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn folder_fixture_obeys_the_package_host_key() {
    let folder = ScratchDir::new("packaged-keyless");
    write_package(folder.path(), NAME, MANIFEST.as_bytes(), VALID_WASM);
    let fixture = fixture(folder.path());
    seed(&fixture);
    let expected = if cerebellum::ABILITY_PACKAGE_HOST_REVIEW_REVISION.is_some() {
        // The guest runs and returns {}, which fails the fixture's output schema.
        "ability_output_invalid"
    } else {
        "ability_host_unavailable"
    };
    assert_eq!(echo(&fixture, NAME).await["outcome"], expected);
    assert_eq!(fixture.service.opens(), 0);
    assert!(fixture.source.steps.lock().unwrap().is_empty());
}

#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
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
    // The valid module runs, but returns {} rather than the declared window.
    assert_eq!(
        echo(&fixture, NAME).await["outcome"],
        "ability_output_invalid"
    );
    assert_eq!(fixture.service.opens(), 0);
    assert!(fixture.source.steps.lock().unwrap().is_empty());
}

#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
fn prepare_store_guest(folder: &Path) -> Value {
    prepare_guest(folder, STORE_GUEST)
}

#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
fn prepare_guest(folder: &Path, module: &[u8]) -> Value {
    let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let operation = &mut manifest["operations"][0];
    operation["input"] = json!({
        "type":"object", "additionalProperties":false, "required":["args"],
        "properties":{
            "token": {"type":"string","default":Token::Calendar.as_str()},
            "op": {"type":"string","default":"events.list"},
            "args": {"type":"object","additionalProperties":false,"required":["from_ms","to_ms"],
                "properties":{"from_ms":{"type":"integer"},"to_ms":{"type":"integer"}}},
        },
    });
    operation["output"] = json!({
        "type":"object", "additionalProperties":false, "required":["items"],
        "properties":{"items":{"type":"array","items":{"type":"object","properties":{},"required":[],"additionalProperties":false}}},
    });
    write_package(
        folder,
        NAME,
        &serde_json::to_vec(&manifest).unwrap(),
        module,
    );
    json!({"args":{"from_ms":0,"to_ms":10}})
}

#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
#[tokio::test]
async fn packaged_queued_store_call_aborts_on_regrant_without_reading_either_calendar() {
    let folder = ScratchDir::new("packaged-queued-store-regrant");
    let input = prepare_store_guest(folder.path());
    let fixture = fixture(folder.path());
    seed(&fixture);
    let unit = calendar_unit(&fixture);
    let lease = hold_calendar(unit).await;
    let call = fixture.call(CHANNEL, NAME, "echo", input, None);
    tokio::pin!(call);
    tokio::select! {
        () = wait_for_queued_calendar(unit) => {},
        reply = &mut call => panic!("the guest must wait on its store block: {reply:?}"),
    }
    regrant_first_calendar(&fixture, NAME);

    // The bridge may wait its in-flight grace, but must not wait for the lease
    // or the admitted deadline before replying to the caller.
    let (kind, reply) = tokio::time::timeout(std::time::Duration::from_secs(3), &mut call)
        .await
        .expect("a grant change must abort the held guest slot");
    assert_eq!(kind, FrameType::Response);
    assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
    assert_eq!(
        reply["ability_progress"],
        json!({"host_calls":1,"acted":false})
    );
    drop(lease);
    // Take the next FIFO lease so the old block has had its opportunity to run.
    let _next = hold_calendar(unit).await;
    assert!(fixture.source.steps.lock().unwrap().is_empty());
}

#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
#[tokio::test]
async fn packaged_guest_reads_under_the_grant_and_checks_output_before_replying() {
    let folder = ScratchDir::new("packaged-guarded-source");
    let fixture = fixture(folder.path());
    let input = prepare_store_guest(folder.path());
    fixture.bind(
        CHANNEL,
        "packaged-store-flow",
        true,
        Some(AGENT),
        true,
        ABILITY_USE_CAPABILITY,
    );
    let (_, ungranted) = fixture
        .call(CHANNEL, NAME, "echo", input.clone(), None)
        .await;
    assert_eq!(ungranted["outcome"], "ability_grant_required");
    assert!(fixture.source.steps.lock().unwrap().is_empty());

    seed(&fixture);
    let (_, granted) = fixture.call(CHANNEL, NAME, "echo", input, None).await;
    assert_eq!(
        granted,
        json!({"ability":NAME,"version":"1.0.0","action":"echo","result":{"items":[]}})
    );
    assert_eq!(*fixture.source.steps.lock().unwrap(), ["status", "read"]);
    {
        let scopes = fixture.source.scopes.lock().unwrap();
        let [(scope, _, op)] = scopes.as_slice() else {
            panic!("expected one read")
        };
        assert_eq!(
            scope.as_json(),
            json!({(Token::Calendar.info().scope_key):["second"]})
        );
        assert_eq!(op, "events.list");
    }
    let export = fixture.planes.activity_lines_for_test();
    assert!(
        export.lines().any(|line| {
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                return false;
            };
            value["where"] == NAME
                && value["do"] == "note"
                && value["how"] == "ok"
                && value["what"] == "echo"
                && value["with"]["items"] == 0
        }),
        "{export}"
    );
}

#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
#[tokio::test]
async fn packaged_guest_resumes_after_a_source_refusal() {
    let folder = ScratchDir::new("packaged-reader-error");
    let fixture = fixture_with_source(
        folder.path(),
        FakeStore {
            read_error: Some(Refusal::SourceTimeout),
            ..Default::default()
        },
    );
    let input = prepare_store_guest(folder.path());
    seed(&fixture);
    let (_, reply) = fixture.call(CHANNEL, NAME, "echo", input, None).await;
    assert_eq!(
        reply,
        json!({"outcome":"ability_failed",
        "detail":{"code":Refusal::SourceTimeout.wire().0,"message":Refusal::SourceTimeout.wire().1},
        "ability_progress":{"host_calls":1,"acted":false}})
    );
    assert_eq!(*fixture.source.steps.lock().unwrap(), ["status", "read"]);
}

/// [`reading_fixture`] for an ability whose result may name each event.
#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
fn reading_fixture_with_titles(folder: &Path, envelope: &Value) -> (Fixture, Value) {
    let (fixture, input) = reading_fixture(folder, envelope);
    let path = folder.join(NAME).join("ability.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["operations"][0]["output"]["properties"]["items"]["items"]["properties"] =
        json!({"title":{"type":"string"}});
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    (fixture, input)
}

/// The guest reads a calendar holding one event, then sends `envelope`.
#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
fn reading_fixture(folder: &Path, envelope: &Value) -> (Fixture, Value) {
    let store = json!({
        "token": Token::Calendar.as_str(), "op": "events.list",
        "args": {"from_ms":0,"to_ms":100},
    });
    let input = prepare_guest(folder, &scripted_returning(&[("store", store)], envelope));
    let fixture = fixture_with_source(
        folder,
        FakeStore {
            events: vec![Event {
                id: "event".into(),
                calendar: "second".into(),
                title: Some("private title".into()),
                start_ms: Some(10),
                end_ms: Some(20),
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    seed(&fixture);
    (fixture, input)
}

#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
#[tokio::test]
async fn a_failed_installed_call_is_not_repeated_after_its_permission_was_withdrawn() {
    let folder = ScratchDir::new("packaged-failure-withdrawn");
    let error = json!({"error":{"code":"guest_gave_up","message":"private title"}});
    let (fixture, input) = reading_fixture(folder.path(), &error);
    let key = Some("failed-ability-withdrawn");
    let (_, first) = fixture
        .call(CHANNEL, NAME, "echo", input.clone(), key)
        .await;
    assert_eq!(first["detail"]["message"], "private title", "{first}");
    fixture.store().revoke(AGENT, NAME).unwrap().unwrap();
    for _ in 0..2 {
        let (_, repeated) = fixture
            .call(CHANNEL, NAME, "echo", input.clone(), key)
            .await;
        assert_eq!(repeated["outcome"], "ability_grant_required", "{repeated}");
        assert!(!repeated.to_string().contains("private title"));
        // Turning the ability on again doesn't bring the old reply back.
        seed(&fixture);
    }
    assert_eq!(*fixture.source.steps.lock().unwrap(), ["status", "read"]);
}

#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum Withdrawn {
    ProgramEnded,
    AuditRowWritten,
    WaitingInTheQueue,
}

/// An installed ability's own text can hold what it read, as a result or as
/// the message of a failure. Neither leaves once the permission has ended.
#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
#[tokio::test]
async fn an_installed_answer_is_withheld_whenever_its_permission_ends_before_it_leaves() {
    use cerebellum_ability_service::for_tests::ability_use::AROUND_AUDIT_ROW;

    for envelope in [
        json!({"ok":{"items":[{"title":"private title"}]}}),
        json!({"error":{"code":"guest_gave_up","message":"private title"}}),
    ] {
        for withdrawn in [
            None,
            Some(Withdrawn::ProgramEnded),
            Some(Withdrawn::AuditRowWritten),
            Some(Withdrawn::WaitingInTheQueue),
        ] {
            let folder = ScratchDir::new("packaged-answer-withheld");
            let (fixture, input) = reading_fixture_with_titles(folder.path(), &envelope);
            let arguments = json!({"ability":NAME,"action":"echo","input":input});
            let frame = Frame::build(
                FrameType::Request,
                cerebellum::control_flags(),
                CHANNEL,
                1,
                7,
                serde_json::to_vec(&json!({"name":ABILITY_USE,"arguments":arguments})).unwrap(),
            )
            .unwrap();
            let facts = cerebellum::for_tests::abilities::routes(&fixture.planes)
                .get(CHANNEL, 1)
                .unwrap();
            // The queue has one place, and another reply is in it.
            let (writer, mut outgoing) = mpsc::channel(1);
            writer.try_send(frame.clone()).unwrap();

            let store =
                Arc::clone(cerebellum::for_tests::abilities::grant_store(&fixture.planes).unwrap());
            let at_audit_row = Box::new(move |written| {
                let moment = if written {
                    Withdrawn::AuditRowWritten
                } else {
                    Withdrawn::ProgramEnded
                };
                if withdrawn == Some(moment) {
                    assert!(store.revoke(AGENT, NAME).unwrap().unwrap().row_removed);
                }
            });
            let deadline = tokio::time::Instant::now() + cerebellum::test_support::HANG_GUARD;
            let call = AROUND_AUDIT_ROW.scope(
                at_audit_row,
                cerebellum_core::call_context::CALL_DEADLINE.scope(
                    deadline,
                    cerebellum::for_tests::abilities::handle_ability(
                        &frame,
                        &writer,
                        &facts,
                        &fixture.planes,
                        Some(&arguments),
                        Default::default(),
                    ),
                ),
            );
            tokio::pin!(call);
            let queued = async {
                loop {
                    let export = fixture.planes.activity_lines_for_test();
                    if export.contains(NAME) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
                // Let the call go from its audit row to the full queue.
                for _ in 0..100 {
                    tokio::task::yield_now().await;
                }
            };
            tokio::select! {
                result = &mut call => panic!("the queue is full: {result:?}"),
                () = queued => {}
            }
            if withdrawn == Some(Withdrawn::WaitingInTheQueue) {
                let revoked = fixture.store().revoke(AGENT, NAME).unwrap().unwrap();
                assert!(revoked.row_removed, "the withdrawal is confirmed");
            }
            outgoing.recv().await.unwrap();
            call.await.unwrap();
            let reply: Value =
                serde_json::from_slice(&outgoing.recv().await.unwrap().body).unwrap();
            if withdrawn.is_none() {
                assert!(reply.to_string().contains("private title"), "{reply}");
                continue;
            }
            assert_eq!(
                reply["outcome"], "ability_grant_required",
                "{withdrawn:?}: {reply}"
            );
            assert!(
                !reply.to_string().contains("private title"),
                "{withdrawn:?}: {reply}"
            );
            assert_eq!(
                reply["ability_progress"],
                json!({"host_calls":1,"acted":false}),
                "{withdrawn:?}: {reply}"
            );
        }
    }
}

#[cfg(all(feature = "test-support", ability_package_host_reviewed))]
#[tokio::test]
async fn packaged_cancel_after_a_host_call_emits_only_the_arbiter_reply() {
    let folder = ScratchDir::new("packaged-cancel");
    let block = Arc::new(Block::default());
    let _release = Release(block.clone());
    let fixture = fixture_with_source(
        folder.path(),
        FakeStore {
            block_read: Some(block.clone()),
            ..Default::default()
        },
    );
    let input = prepare_store_guest(folder.path());
    seed(&fixture);
    let (writer, mut outgoing) = mpsc::channel(8);
    let frame = Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        CHANNEL,
        1,
        7,
        serde_json::to_vec(
            &json!({"name":ABILITY_USE,"arguments":{"ability":NAME,"action":"echo","input":input}}),
        )
        .unwrap(),
    )
    .unwrap();
    cerebellum::handle_frame_for_test(frame, &writer, &fixture.planes)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), block.started.notified())
        .await
        .unwrap();
    let cancel = Frame::build(
        FrameType::Cancel,
        cerebellum::control_flags(),
        CHANNEL,
        1,
        7,
        vec![],
    )
    .unwrap();
    cerebellum::handle_frame_for_test(cancel, &writer, &fixture.planes)
        .await
        .unwrap();
    block.release();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.header.ty, FrameType::Response);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body, json!({"outcome":"cancelled"}));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let export = fixture.planes.activity_lines_for_test();
            if export.contains("\"what\":\"echo\"") && export.contains("\"how\":\"stopped\"") {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        outgoing.try_recv().is_err(),
        "the bridge must not send a second reply"
    );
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
