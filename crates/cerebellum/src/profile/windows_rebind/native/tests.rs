use super::*;
use crate::cingulate_client::desk::Apply;
use crate::computer_capability::apps::PlatformResolver;
use crate::management::ManagementPlane;
use crate::profile::managed::windows_rebind_pending::fixture as pending;
use crate::profile::{
    stamped_bind_context, BindFacts, HeldManagedRoot, ProfileLifecycle, ProfileState,
    RegistryConfig, RegistryRecord, PROFILE_ROOT_REBINDS_FILE, REGISTRY_FILE,
};
use std::fs;
use std::os::windows::fs::{symlink_dir, symlink_file};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;

struct Fixture {
    scratch: PathBuf,
    old: PathBuf,
    restored: PathBuf,
    records: Vec<RegistryRecord>,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let scratch = std::env::temp_dir().join(format!(
            "ck-profile-rebind-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir(&scratch).unwrap();
        let scratch = fs::canonicalize(scratch).unwrap();
        let old = scratch.join("old");
        let restored = scratch.join("restored");
        let held = HeldManagedRoot::open_windows(&old, true).unwrap();
        let registry = ProfileRegistry::from_held_root(
            held,
            RegistryConfig {
                uuid_protocol_compatible: true,
                ..RegistryConfig::default()
            },
        )
        .unwrap();
        let records = ["project-one", "project-two"]
            .iter()
            .map(|project| {
                let context = stamped_bind_context(BindFacts {
                    principal: "direct:agent".into(),
                    conversation_key: "conversation".into(),
                    agent_project_id: (*project).into(),
                    session_kind: Some("primary".into()),
                    session_kind_attested: true,
                    profile_disposition: Some("durable".into()),
                    effective_capability_scope: Some(vec!["browser.navigate".into()]),
                    provenance: "daemon_attested_spec_a".into(),
                })
                .unwrap();
                let (record, held) = registry.create_durable_record(&context).unwrap();
                fs::write(held.path().join("Preferences"), project.as_bytes()).unwrap();
                record
            })
            .collect();
        Self {
            scratch,
            old,
            restored,
            records,
        }
    }

    fn move_root(&self) {
        fs::rename(&self.old, &self.restored).unwrap();
    }

    fn copy_root(&self) {
        let root = HeldManagedRoot::open_windows(&self.restored, true).unwrap();
        for record in &self.records {
            let path = Path::new(&record.target);
            let profile = root.native.create_profile(path).unwrap();
            fs::copy(
                self.old.join(path).join("Preferences"),
                profile.path().join("Preferences"),
            )
            .unwrap();
        }
        fs::copy(
            self.old.join(REGISTRY_FILE),
            self.restored.join(REGISTRY_FILE),
        )
        .unwrap();
    }

    fn open(&self) -> ProfileRegistry {
        ProfileRegistry::open(&self.restored).unwrap()
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.restored.join(REGISTRY_FILE)).unwrap()
    }

    fn assert_opens(&self, registry: &ProfileRegistry) {
        let document = registry.read_document().unwrap().unwrap();
        assert_eq!(document.records.len(), self.records.len());
        for original in &self.records {
            let record = &document.records[&original.project_id];
            let held = registry.open_pinned_profile(record, false).unwrap();
            let mut unchanged = original.clone();
            unchanged.windows_pin = record.windows_pin.clone();
            unchanged.integrity = record_integrity(&unchanged);
            assert_eq!(record, &unchanged);
            assert_eq!(
                fs::read(held.path().join("Preferences")).unwrap(),
                original.project_id.as_bytes()
            );
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.scratch);
    }
}

fn provenance() -> RebindProvenance {
    RebindProvenance {
        ask_id: "actual-ask".into(),
        conversation_key: "conversation".into(),
        at_unix_ms: 42,
    }
}

#[test]
fn windows_rebind_moved_root_keeps_profiles_and_records_the_pins() {
    let fixture = Fixture::new();
    fixture.move_root();
    fs::write(
        fixture.restored.join("profiles/desktop.ini"),
        b"ordinary file",
    )
    .unwrap();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    assert_eq!(preview.record_count, 2);
    assert_eq!(preview.old_identity.file_id, preview.new_identity.file_id);
    assert_ne!(preview.old_identity.path, preview.new_identity.path);
    let first = fixture.restored.join(&fixture.records[0].target);
    let parked = fixture.scratch.join("parked");
    fs::rename(&first, &parked).unwrap();
    fs::rename(&parked, &first).unwrap();
    registry
        .commit_windows_rebind(
            &provenance(),
            &preview,
            |file| {
                assert!(
                    fs::rename(&first, &parked).is_err(),
                    "approval holds the profile through provenance sync"
                );
                file.sync_all()
            },
            || true,
        )
        .unwrap();
    fixture.assert_opens(&registry);
    let log: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.restored.join(PROFILE_ROOT_REBINDS_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(log["schema"], "ck-browser-profile-root-rebind/v2");
    assert_eq!(log["elicited"]["ask_id"], "actual-ask");
    assert_eq!(log["elicited"]["conversation_key"], "conversation");
    assert_eq!(log["generation_before"], preview.generation_before);
    assert_eq!(log["generation_after"], preview.generation_after);
    let pins = log["profiles"].as_array().unwrap();
    assert_eq!(pins.len(), 2);
    for (original, pins) in fixture.records.iter().zip(pins) {
        assert_eq!(pins["record_id"], original.project_id);
        assert_eq!(
            pins["old_pin"],
            serde_json::to_value(&original.windows_pin).unwrap()
        );
        let expected = registry.read_document().unwrap().unwrap().records[&original.project_id]
            .windows_pin
            .clone();
        assert_eq!(pins["new_pin"], serde_json::to_value(expected).unwrap());
    }
    assert!(matches!(
        registry.preview_rebind(),
        Err(RebindRefusal::AlreadyBound)
    ));
}

#[test]
fn windows_rebind_copied_root_accepts_new_file_ids() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    assert_ne!(preview.new_identity.file_id, preview.old_identity.file_id);
    assert!(preview
        .profiles
        .iter()
        .all(|pair| pair.old_pin.file_id != pair.new_pin.file_id));
    registry
        .rebind_managed_root_from_preview(&provenance(), &preview)
        .unwrap();
    fixture.assert_opens(&registry);
}

#[test]
fn windows_rebind_names_missing_and_unlisted_directories() {
    let fixture = Fixture::new();
    fixture.move_root();
    let target = &fixture.records[0].target;
    let missing_name = basename(target).unwrap();
    fs::rename(
        fixture.restored.join(target),
        fixture.restored.join("profiles/unlisted"),
    )
    .unwrap();
    // A same-named plain file cannot satisfy the record.
    fs::write(fixture.restored.join(target), b"not a profile").unwrap();
    let before = fixture.bytes();
    let registry = fixture.open();
    assert!(
        matches!(registry.preview_rebind(), Err(RebindRefusal::ProfileDirectoryMismatch { missing, unaccounted, record_count }) if missing == [missing_name] && unaccounted == ["unlisted"] && record_count == 2)
    );
    assert_eq!(fixture.bytes(), before);
    assert!(!fixture.restored.join(PROFILE_ROOT_REBINDS_FILE).exists());
}

#[test]
fn windows_rebind_refuses_directory_and_file_reparse_points() {
    let fixture = Fixture::new();
    fixture.move_root();
    let before = fixture.bytes();
    let profile = fixture.restored.join(&fixture.records[0].target);
    let parked = fixture.scratch.join("parked");
    fs::rename(&profile, &parked).unwrap();
    symlink_dir(&parked, &profile).unwrap();
    let registry = fixture.open();
    assert!(matches!(
        registry.preview_rebind(),
        Err(RebindRefusal::RootUnstable)
    ));
    fs::remove_dir(&profile).unwrap();
    fs::rename(&parked, &profile).unwrap();
    let ordinary_file = fixture.restored.join("profiles/desktop.ini");
    symlink_file(profile.join("Preferences"), &ordinary_file).unwrap();
    assert!(matches!(
        registry.preview_rebind(),
        Err(RebindRefusal::RootUnstable)
    ));
    fs::remove_file(ordinary_file).unwrap();
    assert_eq!(registry.preview_rebind().unwrap().record_count, 2);
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_refuses_profile_replaced_after_preview() {
    let fixture = Fixture::new();
    fixture.move_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    let before = fixture.bytes();
    let target = Path::new(&fixture.records[0].target);
    fs::rename(
        fixture.restored.join(target),
        fixture.scratch.join("parked"),
    )
    .unwrap();
    drop(registry.root.native.create_profile(target).unwrap());
    assert!(matches!(
        registry.rebind_managed_root_from_preview(&provenance(), &preview),
        Err(RebindRefusal::RootUnstable)
    ));
    assert_eq!(fixture.bytes(), before);
    assert!(!fixture.restored.join(PROFILE_ROOT_REBINDS_FILE).exists());
}

#[test]
fn windows_rebind_does_not_change_the_registry_if_provenance_sync_fails() {
    let fixture = Fixture::new();
    fixture.move_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    let before = fixture.bytes();
    assert!(
        matches!(registry.commit_windows_rebind(&provenance(), &preview, |_| Err(io::Error::other("injected provenance sync failure")), || true), Err(RebindRefusal::Io(error)) if error.to_string() == "injected provenance sync failure")
    );
    assert_eq!(fixture.bytes(), before);
    assert_eq!(registry.preview_rebind().unwrap(), preview);
}

#[test]
fn windows_rebind_rechecks_profile_dacl_after_provenance_sync() {
    assert_late_directory_dacl_refusal(|fixture| fixture.restored.join(&fixture.records[0].target));
}

#[test]
fn windows_rebind_rechecks_root_dacl_after_provenance_sync() {
    assert_late_directory_dacl_refusal(|fixture| fixture.restored.clone());
}

#[test]
fn windows_rebind_rechecks_profiles_parent_dacl_after_provenance_sync() {
    assert_late_directory_dacl_refusal(|fixture| fixture.restored.join("profiles"));
}

fn assert_late_directory_dacl_refusal(path: impl FnOnce(&Fixture) -> PathBuf) {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    let path = path(&fixture);
    let before = fixture.bytes();
    let result = registry.commit_windows_rebind(
        &provenance(),
        &preview,
        |file| {
            file.sync_all()
                .expect("fixture provenance sync must succeed");
            windows_fs::rebind_test_fixture::set_fixture_dacl_user_only(&path)
                .expect("the fixture must change the directory DACL after the first check");
            Ok(())
        },
        || true,
    );
    assert!(
        matches!(result, Err(RebindRefusal::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied)
    );
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_rechecks_staged_registry_dacl_before_publish() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    let before = fixture.bytes();
    let synced = std::cell::Cell::new(false);
    let result = registry.commit_windows_rebind(
        &provenance(),
        &preview,
        |file| {
            file.sync_all()?;
            synced.set(true);
            Ok(())
        },
        || {
            if synced.get() {
                let staging = fs::read_dir(&fixture.restored)
                    .unwrap()
                    .map(|entry| entry.unwrap())
                    .find(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with(&format!(".{REGISTRY_FILE}.ck-"))
                    })
                    .expect("the staged registry must exist before publish");
                windows_fs::rebind_test_fixture::set_fixture_dacl_user_only(&staging.path())
                    .expect("the staged file must allow a security-only open");
            }
            true
        },
    );
    assert!(
        matches!(result, Err(RebindRefusal::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied)
    );
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_cannot_publish_if_deadline_passes_during_staged_dacl_read() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    let before = fixture.bytes();
    let expired = std::cell::Cell::new(false);
    let result = registry.commit_windows_rebind_with_staged_dacl_read(
        &provenance(),
        &preview,
        File::sync_all,
        || !expired.get(),
        |staged| {
            let dacl = staged.owner_and_dacl()?;
            expired.set(true);
            Ok(dacl)
        },
    );
    assert!(expired.get(), "the staged DACL read must succeed");
    assert!(
        matches!(result, Err(RebindRefusal::Io(error)) if error.kind() == io::ErrorKind::TimedOut)
    );
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_names_the_foreign_owned_root_without_rewriting_security() {
    let fixture = Fixture::new();
    fixture.copy_root();
    windows_fs::rebind_test_fixture::set_fixture_owner_to_system(&fixture.restored)
        .expect("the native Windows fixture requires SeRestorePrivilege");
    let read = windows_fs::HeldRoot::open_for_security_read_with_alias_reading(
        &fixture.restored,
        false,
        require_windows_root_path,
    )
    .unwrap();
    assert_eq!(read.owner_sid().unwrap(), "S-1-5-18");
    let security = read.owner_and_dacl().unwrap();
    let before = fixture.bytes();
    let registry = fixture.open();
    assert!(
        matches!(registry.preview_rebind(), Err(RebindRefusal::Io(error)) if error.to_string() == "restored: its owner is not the signed-in user")
    );
    assert_eq!(read.owner_and_dacl().unwrap(), security);
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_refuses_same_owner_profile_with_wrong_dacl() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let profile = Path::new(&fixture.records[0].target);
    windows_fs::rebind_test_fixture::set_fixture_dacl_user_only(&fixture.restored.join(profile))
        .unwrap();
    let registry = fixture.open();
    let held = registry
        .root
        .native
        .inspect_profile_for_security_read(profile)
        .unwrap()
        .unwrap();
    assert_eq!(
        held.owner_sid().unwrap(),
        PrivateDirectories::read().unwrap().user
    );
    let before = fixture.bytes();
    assert!(
        matches!(registry.preview_rebind(), Err(RebindRefusal::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied)
    );
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_checks_owner_and_dacl_on_a_root_with_no_records() {
    let fixture = Fixture::new();
    let root = HeldManagedRoot::open_windows(&fixture.restored, true).unwrap();
    let registry = ProfileRegistry::from_held_root(root, RegistryConfig::default()).unwrap();
    let original = ProfileRegistry::open(&fixture.old).unwrap();
    let mut empty = original.read_document().unwrap().unwrap();
    empty.records.clear();
    registry.write_document(empty).unwrap();
    assert_eq!(registry.preview_rebind().unwrap().record_count, 0);
    let before = fixture.bytes();
    windows_fs::rebind_test_fixture::set_fixture_dacl_user_only(&fixture.restored).unwrap();
    assert!(
        matches!(registry.preview_rebind(), Err(RebindRefusal::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied)
    );
    windows_fs::rebind_test_fixture::set_fixture_owner_to_system(&fixture.restored)
        .expect("the native Windows fixture requires SeRestorePrivilege");
    assert!(
        matches!(registry.preview_rebind(), Err(RebindRefusal::Io(error)) if error.to_string() == "restored: its owner is not the signed-in user")
    );
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_refuses_linked_provenance_without_appending() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    let before = fixture.bytes();
    let shared = fixture.scratch.join("multi-link-fixture");
    let log = registry
        .root
        .native
        .append_file_no_follow(OsStr::new(PROFILE_ROOT_REBINDS_FILE))
        .unwrap();
    assert_eq!(
        descriptor_parts(&log.owner_and_dacl().unwrap()),
        descriptor_parts(&windows_fs::private_file_security().unwrap())
    );
    drop(log);
    fs::hard_link(fixture.restored.join(PROFILE_ROOT_REBINDS_FILE), &shared).unwrap();
    assert!(matches!(
        registry.rebind_managed_root_from_preview(&provenance(), &preview),
        Err(RebindRefusal::Io(_))
    ));
    assert_eq!(fs::metadata(shared).unwrap().len(), 0);
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_refuses_same_owner_provenance_with_wrong_dacl() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    let before = fixture.bytes();
    let log = fixture.restored.join(PROFILE_ROOT_REBINDS_FILE);
    let root = registry
        .windows_rebind_root(&PrivateDirectories::read().unwrap())
        .unwrap();
    drop(
        root.append_file_no_follow(OsStr::new(PROFILE_ROOT_REBINDS_FILE))
            .unwrap(),
    );
    windows_fs::rebind_test_fixture::set_fixture_dacl_user_only(&log).unwrap();
    let handle = root
        .append_file_no_follow(OsStr::new(PROFILE_ROOT_REBINDS_FILE))
        .unwrap();
    assert_eq!(
        handle.owner_sid().unwrap(),
        PrivateDirectories::read().unwrap().user
    );
    drop(handle);
    assert!(
        matches!(registry.rebind_managed_root_from_preview(&provenance(), &preview), Err(RebindRefusal::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied && !error.to_string().contains("its owner is not the signed-in user"))
    );
    assert_eq!(fs::metadata(log).unwrap().len(), 0);
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_never_reuses_existing_registry_staging_file() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    let legacy_staging = fixture.restored.join(".ck-browser-profile-registry-v1.tmp");
    fs::write(&legacy_staging, b"leftover staging bytes").unwrap();
    registry
        .rebind_managed_root_from_preview(&provenance(), &preview)
        .unwrap();
    assert_eq!(
        fs::read(legacy_staging).as_deref().ok(),
        Some(b"leftover staging bytes".as_slice())
    );
    let security = windows_fs::rebind_test_fixture::read_fixture_file_security(
        &fixture.restored.join(REGISTRY_FILE),
    )
    .unwrap();
    assert!(security.split_once("D:").unwrap().1.starts_with('P'));
    assert!(
        !security.contains(";ID;"),
        "registry must not carry inherited ACEs"
    );
}

#[test]
fn windows_rebind_startup_sweeps_only_registry_staging_names() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let before = fixture.bytes();
    let legacy = fixture
        .restored
        .join(format!(".{REGISTRY_FILE}.ck-42-0.tmp"));
    let random = fixture
        .restored
        .join(format!(".{REGISTRY_FILE}.ck-{}.tmp", "f".repeat(32)));
    let uppercase = fixture
        .restored
        .join(format!(".{REGISTRY_FILE}.ck-{}.tmp", "A".repeat(32)));
    let unrelated = fixture
        .restored
        .join(format!(".{REGISTRY_FILE}.ck-unrelated.tmp"));
    for path in [&legacy, &random, &uppercase, &unrelated] {
        fs::write(path, b"unfinished").unwrap();
    }

    fixture.open().sweep_windows_rebind_staging().unwrap();
    assert!(!random.exists());
    assert_eq!(fs::read(legacy).unwrap(), b"unfinished");
    assert_eq!(fs::read(uppercase).unwrap(), b"unfinished");
    assert_eq!(fs::read(unrelated).unwrap(), b"unfinished");
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_startup_refuses_a_mismatched_staging_root_handle() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let before = fixture.bytes();
    let staging = fixture
        .old
        .join(format!(".{REGISTRY_FILE}.ck-{}.tmp", "a".repeat(32)));
    fs::write(&staging, b"unrelated root").unwrap();
    let wrong = windows_fs::HeldRoot::open_for_entry_access(&fixture.old, false).unwrap();

    assert!(matches!(
        fixture.open().sweep_held_windows_rebind_staging(&wrong),
        Err(RebindRefusal::RootUnstable)
    ));
    assert_eq!(fs::read(staging).unwrap(), b"unrelated root");
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn windows_rebind_stages_registry_with_a_random_suffix() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    let synced = std::cell::Cell::new(false);
    registry
        .commit_windows_rebind(
            &provenance(),
            &preview,
            |file| {
                file.sync_all()?;
                synced.set(true);
                Ok(())
            },
            || {
                if synced.get() {
                    let suffix = fs::read_dir(&fixture.restored)
                        .unwrap()
                        .find_map(|entry| {
                            let name = entry.unwrap().file_name();
                            name.to_str()?
                                .strip_prefix(&format!(".{REGISTRY_FILE}.ck-"))?
                                .strip_suffix(".tmp")
                                .map(str::to_owned)
                        })
                        .expect("registry staging file should exist");
                    assert_eq!(suffix.len(), 32);
                    assert!(suffix.bytes().all(|byte| byte.is_ascii_hexdigit()));
                }
                true
            },
        )
        .unwrap();
    fixture.assert_opens(&registry);
}

#[test]
fn windows_rebind_uses_the_ordinary_registry_semantic_checks() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let mut document = registry.read_rebind_document().unwrap();
    let record = document.records.values_mut().next().unwrap();
    record.state = ProfileState::DeletionFailed;
    record.integrity = record_integrity(record);
    registry.write_document(document).unwrap();
    let before = fixture.bytes();
    assert!(matches!(
        registry.preview_rebind(),
        Err(RebindRefusal::Io(_))
    ));
    assert_eq!(fixture.bytes(), before);
}

#[tokio::test]
async fn windows_rebind_refuses_damaged_pending_cards_without_stranding_the_next_answer() {
    for edit in [
        (|_: Vec<u8>| b"{torn".to_vec()) as fn(Vec<u8>) -> Vec<u8>,
        |bytes| {
            let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            value["version"] = 0.into();
            serde_json::to_vec(&value).unwrap()
        },
        |bytes| {
            let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            value["version"] = u64::MAX.into();
            serde_json::to_vec(&value).unwrap()
        },
        |mut bytes| {
            bytes.resize(64 * 1024 + 1, b' ');
            bytes
        },
    ] {
        let fixture = Fixture::new();
        fixture.copy_root();
        let expires = save_question_for_restart(&fixture).await;
        pending::edit_saved(&fixture.scratch, edit);
        let before = fixture.bytes();
        let plane = Arc::new(management(&fixture));
        let (report, calls) = pending::drain(&fixture.scratch, plane.clone(), expires - 1).await;
        assert_rebind_drain_refused(&report, &calls);
        pending::assert_quarantined(&fixture.scratch);
        let (reply, question) = open_rebind(&plane, "conversation").await;
        assert_eq!(reply["outcome"], "refused");
        assert_eq!(reply["reason"], "io");
        assert!(reply["detail"]
            .as_str()
            .is_some_and(|detail| !detail.is_empty()));
        assert!(question.is_none());
        assert_eq!(fixture.bytes(), before);
        assert!(!fixture.restored.join(PROFILE_ROOT_REBINDS_FILE).exists());
    }
}

fn assert_rebind_drain_refused(
    report: &crate::cingulate_client::desk::DrainReport,
    calls: &[(String, serde_json::Value)],
) {
    assert_eq!(report.applied, ["next-answer"]);
    assert_eq!(report.without_effect, ["assigned-by-cingulate"]);
    assert_eq!(report.acked, Some(1));
    assert!(calls.iter().any(|(method, params)| {
        method == crate::cingulate_client::wire::CONSENT_REPORT_EXECUTION
            && params["elicitation_id"] == "assigned-by-cingulate"
            && params["execution"] == "approved_not_executed"
            && params["reason"] == "refused_at_dispatch"
    }));
}

#[tokio::test]
async fn windows_rebind_drain_reports_refusal_after_approval_and_profile_drift() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let expires = save_question_for_restart(&fixture).await;
    let registry = fixture.open();
    let path = Path::new(&fixture.records[0].target);
    fs::rename(fixture.restored.join(path), fixture.scratch.join("parked")).unwrap();
    drop(registry.root.native.create_profile(path).unwrap());
    drop(registry);

    let before = fixture.bytes();
    let (report, calls) = pending::drain(
        &fixture.scratch,
        Arc::new(management(&fixture)),
        expires - 1,
    )
    .await;
    assert_rebind_drain_refused(&report, &calls);
    assert_eq!(fixture.bytes(), before);
    assert!(!fixture.restored.join(PROFILE_ROOT_REBINDS_FILE).exists());
}

fn management(fixture: &Fixture) -> ManagementPlane {
    let mut plane = ManagementPlane::with_profile_lifecycle(
        Arc::new(PlatformResolver::new()),
        Arc::new(ProfileLifecycle::open(&fixture.restored).unwrap()),
    );
    plane.profiles = plane.profiles.with_isolated_storage(true);
    pending::with_store(plane, &fixture.scratch)
}

async fn open_rebind(
    plane: &ManagementPlane,
    conversation: &str,
) -> (
    serde_json::Value,
    Option<crate::profile::managed::RebindQuestion>,
) {
    let (live, _guard) = pending::live();
    plane
        .profiles
        .open_profile_root_rebind(conversation, true, Some(&live))
        .await
}

async fn save_question_for_restart(fixture: &Fixture) -> u64 {
    let plane = management(fixture);
    let (reply, question) = open_rebind(&plane, "conversation").await;
    assert_eq!(reply["outcome"], "consent_pending");
    let question = question.unwrap();
    assert!(question.card.body["params"]["prompt"]
        .as_str()
        .unwrap()
        .ends_with("\nKeeps 2 browser profiles."));
    for record in &fixture.records {
        assert!(!question
            .card
            .body
            .to_string()
            .contains(basename(&record.target).unwrap()));
    }
    pending::save(&fixture.scratch, &question, 1000);
    1000 + u64::try_from(question.card.deadline.as_millis()).unwrap()
}

#[tokio::test]
async fn windows_rebind_uses_the_saved_card_after_restart() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let expires = save_question_for_restart(&fixture).await;
    let restarted = management(&fixture);
    assert_eq!(
        restarted.profiles.profile_root_rebind_pending_count().await,
        0
    );
    assert_eq!(
        pending::allow(&fixture.scratch, &restarted, expires - 1),
        Apply::Applied
    );
    fixture.assert_opens(&fixture.open());
    let log: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.restored.join(PROFILE_ROOT_REBINDS_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(log["elicited"]["ask_id"], "assigned-by-cingulate");
    assert_eq!(
        pending::allow(&fixture.scratch, &restarted, expires - 1),
        Apply::RefusedAtDispatch
    );
}

#[tokio::test]
async fn windows_rebind_after_restart_does_not_apply_to_a_changed_profile() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let expires = save_question_for_restart(&fixture).await;
    let registry = fixture.open();
    let path = Path::new(&fixture.records[0].target);
    fs::rename(fixture.restored.join(path), fixture.scratch.join("parked")).unwrap();
    drop(registry.root.native.create_profile(path).unwrap());
    drop(registry);

    let before = fixture.bytes();
    let restarted = management(&fixture);
    assert_eq!(
        pending::allow(&fixture.scratch, &restarted, expires - 1),
        Apply::RefusedAtDispatch
    );
    assert_eq!(fixture.bytes(), before);
    assert!(!fixture.restored.join(PROFILE_ROOT_REBINDS_FILE).exists());
    let (reply, question) = open_rebind(&management(&fixture), "conversation").await;
    assert_eq!(reply["outcome"], "consent_pending");
    assert!(
        question.is_some(),
        "a fresh process previews the current root"
    );
    let (reply, question) = open_rebind(&restarted, "conversation").await;
    assert_eq!(reply["outcome"], "refused");
    assert_eq!(reply["reason"], "root_unstable");
    assert!(question.is_none());
    let (reply, question) = open_rebind(&restarted, "conversation").await;
    assert_eq!(reply["outcome"], "consent_pending");
    assert!(question.is_some(), "the replacement needs a fresh approval");
}

#[tokio::test]
async fn windows_rebind_preflight_ignores_an_unusable_pending_store() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    registry
        .rebind_windows_from_preview(&provenance(), &preview, || true)
        .unwrap();
    let before = fixture.bytes();
    pending::block_store_with_file(&fixture.scratch);

    let (reply, question) = open_rebind(&management(&fixture), "conversation").await;
    assert_eq!(reply["outcome"], "rebind_not_needed");
    assert!(question.is_none());
    assert_eq!(fixture.bytes(), before);
}

#[tokio::test]
async fn windows_rebind_does_not_use_a_saved_card_at_its_deadline() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let expires = save_question_for_restart(&fixture).await;
    let before = fixture.bytes();
    let plane = management(&fixture);
    assert_eq!(
        pending::allow(&fixture.scratch, &plane, expires),
        Apply::RefusedAtDispatch
    );
    assert_eq!(fixture.bytes(), before);
    assert!(!fixture.restored.join(PROFILE_ROOT_REBINDS_FILE).exists());
    let (reply, question) = open_rebind(&plane, "conversation").await;
    assert_eq!(reply["outcome"], "refused");
    assert_eq!(reply["reason"], "io");
    assert_eq!(
        reply["detail"],
        io::Error::from(io::ErrorKind::TimedOut).to_string()
    );
    assert!(question.is_none());
}

#[tokio::test]
async fn windows_rebind_replay_preserves_the_original_deadline_refusal() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let expires = save_question_for_restart(&fixture).await;
    let before = fixture.bytes();
    let plane = Arc::new(management(&fixture));
    pending::replay_after_failed_mark_save(&fixture.scratch, plane.clone(), expires).await;
    assert_eq!(fixture.bytes(), before);

    let (reply, question) = open_rebind(&plane, "conversation").await;
    assert_eq!(reply["outcome"], "refused");
    assert_eq!(reply["reason"], "io");
    assert_eq!(
        reply["detail"],
        io::Error::from(io::ErrorKind::TimedOut).to_string()
    );
    assert!(question.is_none());
}

#[tokio::test]
async fn windows_rebind_startup_sweep_removes_expired_preview_and_orphan_temp() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let expires = save_question_for_restart(&fixture).await;
    pending::assert_startup_sweep(&fixture.scratch, expires);
}

#[test]
fn windows_rebind_pending_cleanup_refuses_an_ancestor_link() {
    let fixture = Fixture::new();
    pending::assert_ancestor_link_is_untouched(&fixture.scratch);
}

#[tokio::test]
async fn windows_rebind_startup_sweep_discards_orphaned_preview_before_deadline() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let expires = save_question_for_restart(&fixture).await;
    pending::assert_orphan_sweep(&fixture.scratch, expires);
}

#[tokio::test]
async fn windows_rebind_admitted_drain_cleans_only_remote_terminal_previews() {
    use crate::cingulate_client::Reply;
    use serde_json::json;

    let record = |id, state| {
        Reply::Result(json!({
            "elicitation_id": id, "state": state, "answered_choice_id": "allow"
        }))
    };
    let id = "assigned-by-cingulate";
    for (reply, keep_preview, keep_card) in [
        (record(id, "pending"), true, true),
        (record(id, "answered"), true, true),
        (record("other-card", "withdrawn"), true, true),
        (Reply::Transport, true, true),
        (record(id, "expired"), false, true),
        (record(id, "withdrawn"), false, false),
        (Reply::Refused("elicitation_not_found"), false, false),
    ] {
        let fixture = Fixture::new();
        fixture.copy_root();
        save_question_for_restart(&fixture).await;
        let before = fixture.bytes();
        pending::assert_remote_cleanup(
            &fixture.scratch,
            management(&fixture),
            reply,
            keep_preview,
            keep_card,
        )
        .await;
        assert_eq!(fixture.bytes(), before);
        assert!(!fixture.restored.join(PROFILE_ROOT_REBINDS_FILE).exists());
    }
}

#[tokio::test]
async fn windows_rebind_retries_a_transient_pending_sharing_violation() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let expires = save_question_for_restart(&fixture).await;
    pending::assert_transient_read_retry(&fixture.scratch, expires - 1);
}

#[tokio::test]
async fn windows_rebind_no_deadline_card_replaces_older_pending_for_the_root() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let expires = save_question_for_restart(&fixture).await;
    let plane = management(&fixture);
    let (_, question) = open_rebind(&plane, "other conversation").await;
    pending::save_as(
        &fixture.scratch,
        &question.unwrap(),
        "newer-card",
        1001,
        None,
    );

    let before = fixture.bytes();
    assert_eq!(
        pending::allow_id(&fixture.scratch, &plane, "assigned-by-cingulate", 1002),
        Apply::RefusedAtDispatch
    );
    assert_eq!(fixture.bytes(), before);
    let (reply, question) = open_rebind(&plane, "conversation").await;
    assert_eq!(reply["outcome"], "consent_pending");
    assert!(question.is_some());
    assert_eq!(
        pending::allow_id(&fixture.scratch, &plane, "newer-card", expires + 100_000),
        Apply::Applied
    );
    fixture.assert_opens(&fixture.open());
}

#[test]
fn windows_rebind_cannot_publish_if_deadline_passes_during_commit() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let registry = fixture.open();
    let preview = registry.preview_rebind().unwrap();
    let before = fixture.bytes();
    let live = std::cell::Cell::new(true);
    let result = registry.commit_windows_rebind(
        &provenance(),
        &preview,
        |file| {
            file.sync_all()?;
            live.set(false);
            Ok(())
        },
        || live.get(),
    );
    assert!(
        matches!(result, Err(RebindRefusal::Io(error)) if error.kind() == io::ErrorKind::TimedOut)
    );
    assert_eq!(fixture.bytes(), before);
}

#[tokio::test]
async fn windows_rebind_late_older_allow_preserves_the_newer_io_refusal() {
    assert_newer_io_refusal(1001, false).await;
}

#[tokio::test]
async fn windows_rebind_orders_asks_raised_in_the_same_millisecond() {
    assert_newer_io_refusal(1000, true).await;
}

#[tokio::test]
async fn windows_rebind_orders_asks_across_a_backward_clock_step() {
    assert_newer_io_refusal(999, false).await;
}

fn replace_first_profile(fixture: &Fixture, registry: &ProfileRegistry) {
    let path = Path::new(&fixture.records[0].target);
    fs::rename(fixture.restored.join(path), fixture.scratch.join("parked")).unwrap();
    drop(registry.root.native.create_profile(path).unwrap());
}

async fn assert_newer_io_refusal(second_raised_at_ms: u64, older_settles_first: bool) {
    let fixture = Fixture::new();
    fixture.copy_root();
    let plane = management(&fixture);
    let (_, first) = open_rebind(&plane, "conversation").await;
    let first = first.unwrap();
    let older = pending::raise_at(&fixture.scratch, &first, "older-card", 1000).await;

    let registry = fixture.open();
    replace_first_profile(&fixture, &registry);
    let (_, second) = open_rebind(&plane, "conversation").await;
    let second = second.unwrap();
    assert_ne!(first.pending.subject(), second.pending.subject());
    let before = fixture.bytes();
    if older_settles_first {
        // Settle against the older preview after the profile changed, but before
        // the newer preview replaces it, so the older card records a refusal.
        assert_eq!(
            pending::allow_raised(&fixture.scratch, &plane, &older, 1002),
            Apply::RefusedAtDispatch
        );
        let (live, _guard) = pending::live();
        assert!(plane.profiles.has_windows_rebind_refusals(live.session()));
    }
    let newer =
        pending::raise_at(&fixture.scratch, &second, "newer-card", second_raised_at_ms).await;

    let log_name = OsStr::new(PROFILE_ROOT_REBINDS_FILE);
    drop(
        registry
            .root
            .native
            .append_file_no_follow(log_name)
            .unwrap(),
    );
    let linked_log = fixture.scratch.join("linked-log");
    fs::hard_link(fixture.restored.join(log_name), &linked_log).unwrap();
    assert_eq!(
        pending::allow_raised(&fixture.scratch, &plane, &newer, 1003),
        Apply::RefusedAtDispatch
    );
    if !older_settles_first {
        assert_eq!(
            pending::allow_raised(&fixture.scratch, &plane, &older, 1004),
            Apply::RefusedAtDispatch
        );
    }
    assert_eq!(fs::metadata(linked_log).unwrap().len(), 0);
    assert_eq!(fixture.bytes(), before);

    let (reply, question) = open_rebind(&plane, "conversation").await;
    assert_eq!(reply["outcome"], "refused");
    assert_eq!(reply["reason"], "io");
    assert_eq!(
        reply["detail"],
        io::Error::from(io::ErrorKind::InvalidData).to_string()
    );
    assert!(question.is_none());
}

#[tokio::test]
async fn windows_rebind_newer_success_clears_the_older_refusal() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let plane = management(&fixture);
    let (_, first) = open_rebind(&plane, "conversation").await;
    let first = first.unwrap();
    let older = pending::raise_at(&fixture.scratch, &first, "older-card", 1000).await;

    replace_first_profile(&fixture, &fixture.open());
    let (_, second) = open_rebind(&plane, "conversation").await;
    let second = second.unwrap();
    assert_ne!(first.pending.subject(), second.pending.subject());

    let before = fixture.bytes();
    assert_eq!(
        pending::allow_raised(&fixture.scratch, &plane, &older, 1002),
        Apply::RefusedAtDispatch
    );
    assert_eq!(fixture.bytes(), before);
    let (live, _guard) = pending::live();
    assert!(plane.profiles.has_windows_rebind_refusals(live.session()));

    let newer = pending::raise_at(&fixture.scratch, &second, "newer-card", 1001).await;
    assert_eq!(
        pending::allow_raised(&fixture.scratch, &plane, &newer, 1003),
        Apply::Applied
    );
    assert_ne!(fixture.bytes(), before);

    let (reply, question) = open_rebind(&plane, "conversation").await;
    assert_eq!(reply["outcome"], "rebind_not_needed");
    assert!(question.is_none());

    assert_eq!(
        pending::allow_raised(&fixture.scratch, &plane, &older, 1004),
        Apply::RefusedAtDispatch
    );
    let (reply, question) = open_rebind(&plane, "conversation").await;
    assert_eq!(reply["outcome"], "rebind_not_needed");
    assert!(question.is_none());
}

async fn restart_with_superseded_rebind() -> (Fixture, ManagementPlane) {
    let fixture = Fixture::new();
    fixture.copy_root();
    let plane = management(&fixture);
    let (_, older) = open_rebind(&plane, "conversation").await;
    let older = older.unwrap();
    pending::save_as(&fixture.scratch, &older, "older-card", 1000, None);

    replace_first_profile(&fixture, &fixture.open());
    let (_, newer) = open_rebind(&plane, "conversation").await;
    let newer = newer.unwrap();
    assert_ne!(older.pending.subject(), newer.pending.subject());
    pending::save_as(&fixture.scratch, &newer, "newer-card", 1001, None);
    drop(plane);

    let restarted = management(&fixture);
    assert_eq!(
        restarted.profiles.profile_root_rebind_pending_count().await,
        0
    );
    (fixture, restarted)
}

#[tokio::test]
async fn windows_rebind_superseded_after_restart_does_not_mask_newer_success() {
    let (fixture, restarted) = restart_with_superseded_rebind().await;
    assert_eq!(
        pending::allow_id(&fixture.scratch, &restarted, "older-card", 1002),
        Apply::RefusedAtDispatch
    );
    assert_eq!(
        pending::allow_id(&fixture.scratch, &restarted, "newer-card", 1003),
        Apply::Applied
    );

    let (reply, question) = open_rebind(&restarted, "conversation").await;
    assert_eq!(reply["outcome"], "rebind_not_needed", "{reply}");
    assert!(question.is_none());
}

#[tokio::test]
async fn windows_rebind_superseded_after_restart_leaves_cache_empty() {
    let (fixture, restarted) = restart_with_superseded_rebind().await;
    let before = fixture.bytes();
    assert_eq!(
        pending::allow_id(&fixture.scratch, &restarted, "older-card", 1002),
        Apply::RefusedAtDispatch
    );
    assert_eq!(fixture.bytes(), before);
    let (live, _guard) = pending::live();
    assert!(
        !restarted
            .profiles
            .has_windows_rebind_refusals(live.session()),
        "the older approval must not leave a cache entry while the newer card is unanswered"
    );

    let (reply, question) = open_rebind(&restarted, "conversation").await;
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    assert!(question.is_some());
}

async fn seed_deadline_refusal(
    fixture: &Fixture,
    plane: &ManagementPlane,
    conversation: &str,
    live: &crate::cingulate_client::live_call::LiveCall,
    ask_id: &str,
) {
    let (_, question) = plane
        .profiles
        .open_profile_root_rebind(conversation, true, Some(live))
        .await;
    pending::save_for(
        &fixture.scratch,
        &question.unwrap(),
        ask_id,
        1000,
        Some(2000),
        live,
    );
    assert_eq!(
        pending::allow_id(&fixture.scratch, plane, ask_id, 2000),
        Apply::RefusedAtDispatch
    );
}

#[tokio::test]
async fn windows_rebind_refusal_requires_the_raised_cards_session_and_agent() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let plane = management(&fixture);
    let (live, _guard) = pending::live();
    seed_deadline_refusal(&fixture, &plane, "conversation", &live, "card").await;

    let (next_epoch, _next_epoch_guard) = pending::live_for(&pending::stamp(2, "test-project"));
    let (other_agent, _other_agent_guard) = pending::live_for(&pending::stamp(1, "other-project"));
    for caller in [Some(&next_epoch), Some(&other_agent), None] {
        let (reply, question) = plane
            .profiles
            .open_profile_root_rebind("conversation", true, caller)
            .await;
        assert_eq!(reply["outcome"], "consent_pending");
        assert!(question.is_some());
    }
    let (reply, question) = open_rebind(&plane, "conversation").await;
    assert_eq!(reply["outcome"], "refused");
    assert_eq!(reply["reason"], "io");
    assert!(question.is_none());
}

#[tokio::test]
async fn windows_rebind_refusal_is_cleared_on_conversation_teardown() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let mut planes = crate::Planes::new(Arc::new(crate::HealthState::new()));
    planes.management = Arc::new(management(&fixture));
    let plane = &planes.management;
    let (live, _guard) = pending::live();
    let (other, _other_guard) = pending::live_for(&pending::stamp(2, "test-project"));
    seed_deadline_refusal(&fixture, plane, "conversation", &live, "card").await;
    seed_deadline_refusal(&fixture, plane, "other", &other, "other-card").await;

    crate::consent_drain::forget_session(&planes, live.session());
    crate::revoke_scope(&planes, &["conversation".into()].into()).await;

    let (reply, question) = open_rebind(plane, "conversation").await;
    assert_eq!(reply["outcome"], "consent_pending");
    assert!(question.is_some());
    let (reply, _) = plane
        .profiles
        .open_profile_root_rebind("other", true, Some(&other))
        .await;
    assert_eq!(reply["reason"], "io");
}

#[tokio::test]
async fn windows_rebind_scope_end_preserves_another_scopes_shared_label_refusal() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let mut planes = crate::Planes::new(Arc::new(crate::HealthState::new()));
    planes.management = Arc::new(management(&fixture));
    let (ended, _ended_guard) = pending::live();
    let mut stamp = pending::stamp(1, "test-project");
    stamp.scope_ref = "other-test-ref".into();
    let (still_live, _still_live_guard) = pending::live_for(&stamp);
    let plane = &planes.management;
    seed_deadline_refusal(&fixture, plane, "conversation", &ended, "ended-card").await;
    seed_deadline_refusal(&fixture, plane, "conversation", &still_live, "live-card").await;
    assert!(plane.profiles.has_windows_rebind_refusals(ended.session()));
    assert!(plane
        .profiles
        .has_windows_rebind_refusals(still_live.session()));

    crate::consent_drain::forget_session(&planes, ended.session());
    crate::revoke_scope(&planes, &["conversation".into()].into()).await;

    assert!(!plane.profiles.has_windows_rebind_refusals(ended.session()));
    let (reply, question) = plane
        .profiles
        .open_profile_root_rebind("conversation", true, Some(&still_live))
        .await;
    assert_eq!(reply["reason"], "io");
    assert!(question.is_none());
}

#[tokio::test]
async fn windows_rebind_refusal_is_cleared_on_scope_end_or_epoch_advance() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let mut planes = crate::Planes::new(Arc::new(crate::HealthState::new()));
    planes.management = Arc::new(management(&fixture));
    let (old, _old_guard) = pending::live();
    let stamp = pending::stamp(2, "test-project");
    let (current, _current_guard) = pending::live_for(&stamp);
    let plane = &planes.management;
    seed_deadline_refusal(&fixture, plane, "conversation", &old, "old-card").await;
    seed_deadline_refusal(&fixture, plane, "conversation", &current, "card").await;
    seed_deadline_refusal(&fixture, plane, "other", &current, "other-card").await;

    crate::consent_drain::forget_sessions_before(&planes, &stamp);
    let (reply, question) = open_rebind(plane, "conversation").await;
    assert_eq!(reply["outcome"], "consent_pending");
    assert!(question.is_some());
    let (reply, _) = plane
        .profiles
        .open_profile_root_rebind("conversation", true, Some(&current))
        .await;
    assert_eq!(reply["reason"], "io");

    crate::consent_drain::forget_session(&planes, current.session());
    assert!(!plane
        .profiles
        .has_windows_rebind_refusals(current.session()));
    let (reply, question) = plane
        .profiles
        .open_profile_root_rebind("other", true, Some(&current))
        .await;
    assert_eq!(reply["outcome"], "consent_pending");
    assert!(question.is_some());
}
