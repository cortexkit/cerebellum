//! When `agent-grants.json` moves to version 2, and what a build that reads
//! only version 1 does with the result.

use super::*;
use crate::agent_grants::browser_answer::{BrowserAnswerAdmission, BrowserAnswerWrite};
use crate::authorization::{HazardClass, COMPOSE, MUTATE_DURABLE, MUTATE_REVERSIBLE};
use cerebellum_core::format_floor::{read_floors, FormatFloor};

const NEW_SITE: &str = "https://new.example";

/// A file as an older build saved it. Its rows are an app, the agent's own
/// browser at level 2 (which that build offered together with typing), and the
/// person's browser at the two levels it could store there.
const OLDER_FILE: &str = r#"{
  "version": 1,
  "grants": [
    {
      "id": "grt_app",
      "holder": {
        "kind": "head",
        "agent_id": "head"
      },
      "subject": {
        "kind": "app",
        "value": "app.example"
      },
      "browser_target": null,
      "machine_uuid": "this-machine",
      "granted_at_ms": 10,
      "expires_at_ms": null,
      "card_ref": "el-app",
      "max_level": 4,
      "hazards": [],
      "team_id": "TEAM",
      "designated_requirement": "signed requirement"
    },
    {
      "id": "grt_own",
      "holder": {
        "kind": "head",
        "agent_id": "head"
      },
      "subject": {
        "kind": "domain",
        "value": "own-example.com"
      },
      "browser_target": "agent_profile",
      "machine_uuid": "this-machine",
      "granted_at_ms": 10,
      "expires_at_ms": null,
      "card_ref": "el-own",
      "max_level": 2,
      "hazards": [],
      "team_id": null,
      "designated_requirement": null
    },
    {
      "id": "grt_chrome",
      "holder": {
        "kind": "head",
        "agent_id": "head"
      },
      "subject": {
        "kind": "domain",
        "value": "chrome-example.com"
      },
      "browser_target": "user_browser",
      "machine_uuid": "this-machine",
      "granted_at_ms": 10,
      "expires_at_ms": null,
      "card_ref": "el-chrome",
      "max_level": 3,
      "hazards": [],
      "team_id": null,
      "designated_requirement": null
    },
    {
      "id": "grt_forms",
      "holder": {
        "kind": "head",
        "agent_id": "head"
      },
      "subject": {
        "kind": "origin",
        "value": "https://forms.example"
      },
      "browser_target": "user_browser",
      "machine_uuid": "this-machine",
      "granted_at_ms": 10,
      "expires_at_ms": null,
      "card_ref": "el-forms",
      "max_level": 4,
      "hazards": [
        "credential_form_submit",
        "financial_form_submit",
        "unverified_form_contents"
      ],
      "team_id": null,
      "designated_requirement": null
    }
  ]
}"#;

struct Fixture {
    scratch: Scratch,
    path: PathBuf,
}

impl Fixture {
    fn older() -> Self {
        let scratch = Scratch::new();
        let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
        fs::write(&path, OLDER_FILE).unwrap();
        Self { scratch, path }
    }

    /// Open the store as a newly started service does.
    fn open(&self) -> AgentGrants {
        let storage = FilesystemAgentGrantStorage::new(&self.path)
            .with_format_floor(FormatFloor::at(self.floor_path()));
        let store = open(Arc::new(storage), &empty_legacy()).with_test_website_clock();
        assert_eq!(store.store_error(), None);
        store
    }

    fn floor_path(&self) -> PathBuf {
        self.scratch.0.join("format-floor.json")
    }

    fn floor(&self) -> Option<u64> {
        read_floors(&self.floor_path())
            .unwrap()
            .get("agent-grants")
            .copied()
    }

    fn text(&self) -> String {
        fs::read_to_string(&self.path).unwrap()
    }

    fn version(&self) -> u64 {
        version(self.text().as_bytes()).unwrap()
    }
}

fn version(bytes: &[u8]) -> Option<u64> {
    let value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    value["version"].as_u64()
}

/// The version check exactly as builds that read only version 1 make it, before
/// they look at any row. Its limit is a literal so that it can't follow the
/// current reader.
fn older_build_reads(bytes: &[u8]) -> Result<(), AgentGrantStoreError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| AgentGrantStoreError::Corrupt {
            detail: error.to_string(),
        })?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| AgentGrantStoreError::Corrupt {
            detail: "missing unsigned version".into(),
        })?;
    if version != 1 {
        return Err(AgentGrantStoreError::UnknownVersion { found: version });
    }
    Ok(())
}

fn always(target: BrowserTarget, level: u8, hazards: &[HazardClass]) -> AgentGrant {
    AgentGrant {
        subject: GrantSubject::Origin(NEW_SITE.into()),
        browser_target: Some(target),
        expires_at_ms: None,
        max_level: level,
        hazards: hazards.to_vec(),
        team_id: None,
        designated_requirement: None,
        ..row()
    }
}

fn answer(
    store: &AgentGrants,
    row: AgentGrant,
) -> Result<BrowserAnswerWrite, AgentGrantStoreError> {
    store.apply_browser_answer(
        vec![(row, BrowserAnswerAdmission::Insert)],
        Some(NOW),
        NOW,
        None,
    )
}

fn applied(result: Result<BrowserAnswerWrite, AgentGrantStoreError>) -> String {
    match result {
        Ok(BrowserAnswerWrite::Applied(mut ids)) => ids.remove(0),
        other => panic!("the answer was not applied: {other:?}"),
    }
}

/// An own-browser level 2 row from an older card has the same bytes as a new
/// Browse row. Loading and saving it must not close the file to the build that
/// wrote it.
#[test]
fn an_older_file_stays_version_1_byte_for_byte_through_saves_and_restarts() {
    let fixture = Fixture::older();
    let store = fixture.open();
    assert_eq!(store.live_rows(None, NOW).unwrap().len(), 4);
    assert_eq!(fixture.text(), OLDER_FILE, "loading writes nothing");

    // Withdrawing a missing row still saves the file.
    assert!(!store.revoke("missing", NOW).unwrap());
    assert_eq!(fixture.floor(), Some(1), "the save ran");
    assert_eq!(fixture.text(), OLDER_FILE);

    let added = store.upsert(row(), NOW).unwrap();
    assert_eq!(fixture.version(), 1);
    drop(store);
    let store = fixture.open();
    assert!(store.revoke(&added, NOW).unwrap());
    assert_eq!(fixture.text(), OLDER_FILE);

    for id in ["grt_own", "grt_chrome", "grt_forms", "grt_app"] {
        assert!(store.revoke(id, NOW).unwrap(), "{id}");
        assert_eq!(fixture.version(), 1, "{id}");
    }
    assert_eq!(fixture.text(), "{\n  \"version\": 1,\n  \"grants\": []\n}");
    assert_eq!(fixture.floor(), Some(1));
}

#[test]
fn an_always_browse_answer_in_either_browser_moves_the_file_to_version_2_for_good() {
    for target in [BrowserTarget::AgentProfile, BrowserTarget::UserBrowser] {
        let fixture = Fixture::older();
        let store = fixture.open();
        let id = applied(answer(&store, always(target, COMPOSE, &[])));
        assert_eq!(fixture.version(), 2, "{target:?}");
        assert_eq!(fixture.floor(), Some(2), "{target:?}");
        assert_eq!(
            older_build_reads(fixture.text().as_bytes()),
            Err(AgentGrantStoreError::UnknownVersion { found: 2 })
        );

        // Only the version changed: the older rows are still all there.
        let rows = fixture.open().live_rows(None, NOW).unwrap();
        assert_eq!(rows, store.live_rows(None, NOW).unwrap());
        assert_eq!(rows.len(), 5);

        assert!(store.revoke(&id, NOW).unwrap());
        assert_eq!(fixture.version(), 2, "the last Browse approval is gone");
        drop(store);
        let store = fixture.open();
        store.upsert(row(), NOW).unwrap();
        store.revoke_matching(NOW, |_| true).unwrap();
        assert!(store.live_rows(None, NOW).unwrap().is_empty());
        assert_eq!(fixture.version(), 2);
        assert_eq!(fixture.floor(), Some(2));
    }
}

/// Older builds read these levels correctly, so approving them must not take
/// away the way back.
#[test]
fn edit_full_and_timed_browse_answers_leave_the_file_at_version_1() {
    for target in [BrowserTarget::AgentProfile, BrowserTarget::UserBrowser] {
        for (level, hazards) in [
            (MUTATE_REVERSIBLE, &[][..]),
            (MUTATE_DURABLE, &HazardClass::ALL[..]),
        ] {
            let fixture = Fixture::older();
            applied(answer(&fixture.open(), always(target, level, hazards)));
            assert_eq!(fixture.version(), 1, "{target:?} at level {level}");
            assert_eq!(fixture.floor(), Some(1));
            older_build_reads(fixture.text().as_bytes()).unwrap();
        }

        // A timed approval stays in memory, so the file has nothing to misread.
        let fixture = Fixture::older();
        let store = fixture.open();
        let mut timed = always(target, COMPOSE, &[]);
        timed.expires_at_ms = Some(store.now_ms() + 60_000);
        store.seed_grant(timed, NOW).unwrap();
        assert_eq!(fixture.text(), OLDER_FILE, "{target:?}");
        assert_eq!(fixture.floor(), Some(1));
    }
}

/// Older builds never saved the person's browser below level 3, so the row
/// itself shows that a new card wrote it.
#[test]
fn a_level_2_row_for_the_persons_browser_moves_the_file_at_its_next_save() {
    let fixture = Fixture::older();
    let mut state = FilesystemAgentGrantStorage::decode_snapshot(OLDER_FILE.as_bytes()).unwrap();
    state.grants[2].max_level = COMPOSE;
    let bytes = serde_json::to_vec_pretty(&state).unwrap();
    assert_eq!(version(&bytes), Some(1));
    fs::write(&fixture.path, &bytes).unwrap();

    let store = fixture.open();
    assert_eq!(fs::read(&fixture.path).unwrap(), bytes);
    assert!(!store.revoke("missing", NOW).unwrap());
    assert_eq!(fixture.version(), 2);
    assert_eq!(fixture.floor(), Some(2));
}

#[test]
fn versions_this_build_does_not_know_are_refused() {
    for unknown in [0, 3] {
        assert_eq!(
            FilesystemAgentGrantStorage::decode_snapshot(
                format!("{{\"version\":{unknown},\"grants\":[]}}").as_bytes()
            ),
            Err(AgentGrantStoreError::UnknownVersion { found: unknown })
        );
    }
}

/// Without a recorded floor, staging could later accept a build that can't read
/// the file, so no version 2 bytes may exist until the floor does.
#[test]
fn no_version_2_bytes_are_written_when_the_floor_cannot_be_recorded() {
    let fixture = Fixture::older();
    fs::write(fixture.floor_path(), "not a floor file").unwrap();
    let store = fixture.open();
    assert!(matches!(
        answer(&store, always(BrowserTarget::AgentProfile, COMPOSE, &[])),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert_eq!(fixture.text(), OLDER_FILE);
    assert_eq!(
        fs::read_dir(&fixture.scratch.0).unwrap().count(),
        3,
        "only the grants, the floor and the floor's lock may exist"
    );
    assert_eq!(store.live_rows(None, NOW).unwrap().len(), 4);

    // The failed answer leaves the store at version 1 in memory too.
    fs::remove_file(fixture.floor_path()).unwrap();
    assert!(!store.revoke("missing", NOW).unwrap());
    assert_eq!(fixture.text(), OLDER_FILE);
    assert_eq!(fixture.floor(), Some(1));
}

#[cfg(unix)]
mod interrupted {
    use super::super::super::storage::{fail_grant_write_after, fail_grant_write_at, FaultPoint};
    use super::*;

    /// Stopping between the two writes leaves the floor ahead of the file. This
    /// build still reads the file, and so does an older one.
    #[test]
    fn stopping_after_the_floor_leaves_a_readable_version_1_file() {
        let fixture = Fixture::older();
        let store = fixture.open();
        assert!(!store.revoke("missing", NOW).unwrap());
        assert_eq!(fixture.floor(), Some(1));

        // The marker is the first file written after the floor.
        fail_grant_write_at(&[FaultPoint::MarkerFileSync]);
        assert!(answer(&store, always(BrowserTarget::AgentProfile, COMPOSE, &[])).is_err());
        drop(store);
        assert_eq!(fixture.floor(), Some(2));
        assert_eq!(fixture.text(), OLDER_FILE);

        let store = fixture.open();
        assert_eq!(store.live_rows(None, NOW).unwrap().len(), 4);
        assert!(!store.revoke("missing", NOW).unwrap());
        assert_eq!(
            fixture.text(),
            OLDER_FILE,
            "a floor of 2 alone moves nothing"
        );
        older_build_reads(fixture.text().as_bytes()).unwrap();
    }

    /// The unconfirmed image is refused by an older build in both places it can
    /// be found, and this build puts the confirmed version 1 file back.
    #[test]
    fn an_unconfirmed_browse_answer_is_version_2_in_the_marker_and_the_file() {
        let fixture = Fixture::older();
        let store = fixture.open();
        fail_grant_write_at(&[FaultPoint::Grant, FaultPoint::RecoveryBefore]);
        assert!(answer(&store, always(BrowserTarget::AgentProfile, COMPOSE, &[])).is_err());
        drop(store);

        let marker = FilesystemAgentGrantStorage::new(&fixture.path).marker_path();
        let pending: serde_json::Value =
            serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        let image = |name: &str| -> Vec<u8> {
            serde_json::from_value(pending[name]["bytes"].clone()).unwrap()
        };
        let refused = Err(AgentGrantStoreError::UnknownVersion { found: 2 });
        assert_eq!(image("before"), OLDER_FILE.as_bytes());
        assert_eq!(older_build_reads(&image("after")), refused);
        assert_eq!(older_build_reads(fixture.text().as_bytes()), refused);
        assert_eq!(fixture.floor(), Some(2));

        let store = fixture.open();
        assert_eq!(store.live_rows(None, NOW).unwrap().len(), 4);
        assert_eq!(fixture.text(), OLDER_FILE);
        assert!(!marker.exists());
    }

    /// Replacing Full with Browse while adding another approval saves twice. If
    /// the second save fails, the first one is what stays, and it already holds
    /// the Browse row.
    #[test]
    fn the_first_save_of_a_mixed_change_is_already_version_2() {
        let fixture = Fixture::older();
        let store = fixture.open();
        let full = always(
            BrowserTarget::AgentProfile,
            MUTATE_DURABLE,
            &HazardClass::ALL,
        );
        applied(answer(&store, full));
        assert_eq!(fixture.version(), 1);

        let mut browse = always(BrowserTarget::AgentProfile, COMPOSE, &[]);
        browse.card_ref = Some("el-browse".into());
        fail_grant_write_after(FaultPoint::Grant, 1);
        assert!(store.upsert_all(vec![browse, row()], NOW).is_err());
        let rows = store.live_rows(None, NOW).unwrap();
        assert_eq!(rows.len(), 5);
        assert!(rows
            .iter()
            .any(|row| row.card_ref.as_deref() == Some("el-browse")));
        assert_eq!(fixture.version(), 2);
        assert_eq!(fixture.open().live_rows(None, NOW).unwrap(), rows);

        assert!(!store.revoke("missing", NOW).unwrap());
        assert_eq!(fixture.version(), 2);
    }
}
