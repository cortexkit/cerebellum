use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use super::storage::Fault;
use super::*;
use crate::ability_catalog::reconcile::resolve::{Absent, Lookup};

#[cfg(test)]
mod app_commands;
#[cfg(test)]
mod coverage;
mod invocation;
pub use invocation::CalendarCall;
#[cfg(test)]
mod removal;
#[cfg(test)]
mod retired_builtins;
#[cfg(test)]
mod scope_keys;
#[cfg(test)]
mod turn_on;

const AGENT: &str = "head";
const ABILITY: &str = "@cortexkit/ability-calendar";
const MACHINE: &str = "this-machine";

struct DataHome(PathBuf);

impl DataHome {
    fn new() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "ability-grants-tests-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> PathBuf {
        self.0
            .join("cortexkit/cerebellum/journal/ability-grants.json")
    }

    fn seed(&self, bytes: &[u8]) {
        fs::create_dir_all(self.path().parent().unwrap()).unwrap();
        fs::write(self.path(), bytes).unwrap();
    }

    fn store(&self, machine: Option<&str>) -> AbilityGrants {
        AbilityGrants::at_data_home(&self.0, machine.map(str::to_owned))
    }
}

impl Drop for DataHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn row_json() -> Value {
    json!({
        "agent_id": AGENT,
        "ability": ABILITY,
        "reach": {
            "apps": [{
                "title": "Calendar",
                "macos": {"bundle_id": "com.example.calendar", "team_id": "EXAMPLE"},
                "linux": {"desktop_id": "example.desktop"},
                "windows": {"publisher": "Example", "exe": "calendar.exe"}
            }],
            "sites": ["https://example.com"],
            "stores": ["calendar"]
        },
        "reach_digest": "sha256:example",
        "acts_allowed": false,
        "picks": {"apps": ["Calendar"], "sites": [], "stores": {"calendar": ["picked"]}},
        "granted_at_ms": 1,
        "machine_uuid": MACHINE
    })
}

fn row() -> GrantRow {
    serde_json::from_value(row_json()).unwrap()
}

fn snapshot(store: &AbilityGrants) -> Snapshot {
    store.snapshot(AGENT, ABILITY).unwrap()
}

fn save(store: &AbilityGrants, row: GrantRow) -> CommittedChange {
    let expected = store.snapshot(&row.agent_id, &row.ability).unwrap().stamp;
    store.compare_and_write(row, expected).unwrap().unwrap()
}

/// What the lookup answers once the package of [`ABILITY`] is uninstalled.
#[cfg(test)]
fn uninstalled<E>() -> Lookup<(), E> {
    Lookup::Absent(Absent::for_test(ABILITY))
}

#[cfg(test)]
fn remove_ability(store: &AbilityGrants) -> Result<Vec<CommittedChange>, StoreError> {
    let mut changes = Vec::new();
    store.resolve_named(
        AGENT,
        ABILITY,
        uninstalled::<()>,
        |_| BTreeSet::new(),
        |change| changes.push(change),
    )?;
    Ok(changes)
}

fn assert_unavailable(error: &StoreError) {
    assert_eq!(error.code(), "ability_grants_unavailable");
}

#[test]
fn missing_store_is_empty_and_first_durable_write_round_trips() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    assert_eq!(
        snapshot(&store),
        Snapshot {
            row: None,
            stamp: Stamp::default()
        }
    );
    assert!(store.rows_for_agent(AGENT).unwrap().is_empty());
    assert!(!home.path().exists());

    let mut unbound = row();
    unbound.machine_uuid = Some("not-the-current-machine".into());
    assert_eq!(
        save(&store, unbound),
        CommittedChange {
            agent_id: AGENT.into(),
            ability: ABILITY.into(),
            state: AccessState::Granted,
            row_removed: false
        }
    );
    let document: Value = serde_json::from_slice(&fs::read(home.path()).unwrap()).unwrap();
    assert_eq!(document, json!({"format": 1, "rows": [row_json()]}));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(home.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(!home.path().with_file_name("agent-grants.json").exists());
    assert_eq!(snapshot(&store).stamp.generation, 1);
    drop(store);

    let reopened = home.store(Some(MACHINE));
    assert_eq!(
        snapshot(&reopened),
        Snapshot {
            row: Some(row()),
            stamp: Stamp::default()
        }
    );
    assert!(reopened.rows_for_agent(AGENT).unwrap()[0].durable());
    assert!(reopened.rows_for_agent("other-agent").unwrap().is_empty());
}

#[cfg(test)]
fn assert_refuses_all_mutations(store: &AbilityGrants) {
    assert_unavailable(
        &store
            .compare_and_write(row(), Stamp::default())
            .unwrap_err(),
    );
    assert_unavailable(&store.revoke(AGENT, ABILITY).unwrap_err());
    assert_unavailable(&remove_ability(store).unwrap_err());
}

#[cfg(unix)]
#[test]
fn a_new_grant_in_a_folder_others_can_write_is_not_read_or_changed() {
    use std::os::unix::fs::PermissionsExt;

    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    assert!(snapshot(&store).row.is_none());

    let bytes = serde_json::to_vec(&json!({"format": 1, "rows": [row_json()]})).unwrap();
    home.seed(&bytes);
    let path = home.path();
    let directory = path.parent().unwrap();
    fs::set_permissions(directory, fs::Permissions::from_mode(0o777)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    assert!(matches!(
        store.snapshot(AGENT, ABILITY),
        Err(StoreError::Read(_))
    ));
    assert_refuses_all_mutations(&store);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
}

#[test]
#[ignore = "measurement: timing on a normal local folder"]
fn measure_permission_check_per_lookup() {
    use std::time::Instant;

    const LOOKUPS: u32 = 2000;
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    save(&store, row());
    let path = home.path();
    let measure = |read: fn(&std::path::Path) -> std::io::Result<Vec<u8>>| {
        let started = Instant::now();
        for _ in 0..LOOKUPS {
            let bytes = read(&path).unwrap();
            std::hint::black_box(storage::Filesystem::decode(&bytes, store.platform()).unwrap());
        }
        started.elapsed() / LOOKUPS
    };
    let plain = measure(|path| fs::read(path));
    let checked = measure(crate::permission_files::read);
    eprintln!(
        "{LOOKUPS} reads and decodes each; plain {plain:?}, checked {checked:?}, added {:?}",
        checked.saturating_sub(plain)
    );
}

#[test]
fn document_rejects_duplicate_pairs_and_unknown_or_missing_members() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    let mut unknown_row_member = row_json();
    unknown_row_member["generation"] = json!(1);
    let mut missing_row_member = row_json();
    missing_row_member
        .as_object_mut()
        .unwrap()
        .remove("machine_uuid");
    let mut unknown_nested_member = row_json();
    unknown_nested_member["reach"]["apps"][0]["linux"]["bundle_id"] = json!("unexpected");
    let mut missing_nested_member = row_json();
    missing_nested_member["picks"]
        .as_object_mut()
        .unwrap()
        .remove("apps");
    let mut positional_picks = row_json();
    positional_picks["picks"] = json!([[], [], {}]);
    for (document, duplicate) in [
        (json!({"format": 1, "rows": [row_json(), row_json()]}), true),
        (
            json!({"format": 1, "rows": [], "unrecognized": true}),
            false,
        ),
        (json!({"format": 1}), false),
        (json!([1, []]), false),
        (json!({"format": 1, "rows": [unknown_row_member]}), false),
        (json!({"format": 1, "rows": [missing_row_member]}), false),
        (json!({"format": 1, "rows": [unknown_nested_member]}), false),
        (json!({"format": 1, "rows": [missing_nested_member]}), false),
        (json!({"format": 1, "rows": [positional_picks]}), false),
    ] {
        let contents = serde_json::to_vec(&document).unwrap();
        home.seed(&contents);
        let error = store.snapshot(AGENT, ABILITY).unwrap_err();
        assert!(
            match error {
                StoreError::DuplicatePair => duplicate,
                StoreError::Malformed(_) => !duplicate,
                other => panic!("wrong error for {document}: {other:?}"),
            },
            "wrong error for {document}"
        );
        assert_unavailable(&error);
        assert_refuses_all_mutations(&store);
        assert_eq!(fs::read(home.path()).unwrap(), contents);
    }
}

#[test]
fn permission_denial_corrupt_bytes_and_future_format_fail_closed() {
    let home = DataHome::new();
    let mut store = home.store(Some(MACHINE));
    save(&store, row());
    for (bytes, fault) in [
        (fs::read(home.path()).unwrap(), Some(Fault::Read)),
        (b"\xffnot JSON".to_vec(), None),
        (br#"{"format":4,"rows":[]}"#.to_vec(), None),
    ] {
        home.seed(&bytes);
        store.grants.storage_mut().fault = fault;
        let error = store.snapshot(AGENT, ABILITY).unwrap_err();
        match error {
            StoreError::Read(ref error) => {
                assert_eq!(fault, Some(Fault::Read));
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            }
            StoreError::Malformed(_) => assert_eq!(bytes, b"\xffnot JSON"),
            StoreError::UnsupportedFormat(version) => assert_eq!(version, 4),
            other => panic!("unexpected refusal: {other:?}"),
        }
        assert_unavailable(&error);
        assert_unavailable(&store.rows_for_agent(AGENT).unwrap_err());
        assert_refuses_all_mutations(&store);
        assert_eq!(fs::read(home.path()).unwrap(), bytes);
    }
}

#[test]
fn staged_failure_after_partial_write_leaves_the_store_unchanged() {
    assert_staged_failure_keeps_store_unchanged(Fault::Write);
}

#[test]
fn staged_failure_after_sync_before_rename_leaves_the_store_unchanged() {
    assert_staged_failure_keeps_store_unchanged(Fault::Rename);
}

#[cfg(test)]
fn assert_staged_failure_keeps_store_unchanged(fault: Fault) {
    use cerebellum_core::file_replace::replacement_faults::{
        Fault as ReplacementFault, StagedFailure,
    };

    let home = DataHome::new();
    let path = home.path();
    let mut store = home.store(Some(MACHINE));
    save(&store, row());
    let mut other = row();
    other.agent_id = "other".into();
    save(&store, other.clone());
    let before = snapshot(&store);
    let contents = fs::read(&path).unwrap();
    let mut updated = row();
    updated.granted_at_ms = 9;
    store.grants.storage_mut().fault = Some(fault);

    let original: Value = serde_json::from_slice(&contents).unwrap();
    let mut after_grant = original.clone();
    after_grant["rows"][0]["granted_at_ms"] = json!(9);
    let mut after_revoke = original.clone();
    after_revoke["rows"].as_array_mut().unwrap().remove(0);
    let mut after_removal = original;
    after_removal["rows"] = json!([]);
    for (error, expected) in [
        (
            store.compare_and_write(updated, before.stamp).unwrap_err(),
            after_grant,
        ),
        (store.revoke(AGENT, ABILITY).unwrap_err(), after_revoke),
        (remove_ability(&store).unwrap_err(), after_removal),
    ] {
        assert_unavailable(&error);
        let StoreError::Write(error) = error else {
            panic!("expected a write error for {fault:?}, got {error:?}");
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let staged = error
            .get_ref()
            .and_then(|source| source.downcast_ref::<StagedFailure>())
            .unwrap_or_else(|| panic!("{fault:?} must fail with evidence from the staged file"));
        assert_ne!(staged.temporary, path);
        assert_eq!(staged.temporary.parent(), path.parent());
        assert!(
            !staged.temporary.exists(),
            "failed writes must remove their temp"
        );
        match fault {
            Fault::Write => {
                assert_eq!(staged.fault, ReplacementFault::Write);
                assert_eq!(staged.bytes, b"{");
            }
            Fault::Rename => {
                assert_eq!(staged.fault, ReplacementFault::Rename);
                let prepared: Value = serde_json::from_slice(&staged.bytes).unwrap();
                assert_eq!(prepared, expected);
            }
            Fault::Read => unreachable!(),
        }
    }
    let after = snapshot(&store);
    assert!(
        after.row.is_none(),
        "a row must not cover while removal is owed"
    );
    assert_eq!(after.stamp.generation, before.stamp.generation);
    assert_eq!(after.stamp.removal_epoch, before.stamp.removal_epoch + 1);
    assert_eq!(
        store.snapshot("other", ABILITY).unwrap().stamp.generation,
        1
    );
    assert_eq!(fs::read(&path).unwrap(), contents);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

    drop(store);
    let restarted = home.store(Some(MACHINE));
    assert_eq!(
        snapshot(&restarted),
        Snapshot {
            row: Some(row()),
            stamp: Stamp::default()
        }
    );
    assert_eq!(restarted.rows_for_agent("other").unwrap(), vec![other]);
}

fn batch(store: &AbilityGrants, abilities: &[&str]) -> Vec<(GrantRow, Stamp)> {
    abilities
        .iter()
        .map(|ability| {
            let mut row = row();
            row.ability = (*ability).into();
            (row, store.snapshot(AGENT, ability).unwrap().stamp)
        })
        .collect()
}

#[test]
fn a_settings_batch_saves_every_row_in_one_write_or_none() {
    const MAIL: &str = "@cortexkit/ability-mail";
    const NOTES: &str = "@cortexkit/ability-notes";
    let order = [NOTES, ABILITY, MAIL];
    for machine in [Some(MACHINE), None] {
        let home = DataHome::new();
        let store = home.store(machine);
        let abilities = || {
            store
                .rows_for_agent(AGENT)
                .unwrap()
                .into_iter()
                .map(|row| row.ability)
                .collect::<Vec<_>>()
        };

        // A stale stamp writes nothing even when the caller would admit it.
        let grants = batch(&store, &order);
        store.revoke(AGENT, ABILITY).unwrap();
        let mut seen = Vec::new();
        let refused = store.commit_settings_grants(grants, |stale| {
            seen = stale.to_vec();
            true
        });
        assert_eq!(refused.unwrap(), None);
        assert_eq!(seen, [false, true, false]);
        // So does a caller that declines current stamps.
        let declined = store.commit_settings_grants(batch(&store, &order), |_| false);
        assert_eq!(declined.unwrap(), None);
        assert!(abilities().is_empty());
        assert_eq!(store.save_count(), 0);

        let saved = store
            .commit_settings_grants(batch(&store, &order), |_| true)
            .unwrap()
            .unwrap();
        assert_eq!(
            saved,
            order.map(|ability| CommittedChange::new(
                Pair::new(AGENT, ability),
                AccessState::Granted,
                false
            ))
        );
        assert_eq!(store.save_count(), u64::from(machine.is_some()));
        assert_eq!(abilities(), [ABILITY, MAIL, NOTES]);
        assert_eq!(snapshot(&store).stamp.generation, 2);
        assert_eq!(store.snapshot(AGENT, MAIL).unwrap().stamp.generation, 1);
    }
}

#[test]
fn a_settings_batch_that_cannot_be_written_changes_nothing() {
    for fault in [Fault::Write, Fault::Rename] {
        let home = DataHome::new();
        let mut store = home.store(Some(MACHINE));
        save(&store, row());
        let before = snapshot(&store);
        let contents = fs::read(home.path()).unwrap();
        let mut grants = batch(&store, &[ABILITY, "@cortexkit/ability-mail"]);
        grants[0].0.granted_at_ms = 9;
        store.grants.storage_mut().fault = Some(fault);
        assert!(matches!(
            store.commit_settings_grants(grants, |_| true),
            Err(StoreError::Write(_))
        ));
        assert_eq!(snapshot(&store), before);
        assert_eq!(store.rows_for_agent(AGENT).unwrap(), [row()]);
        assert_eq!(fs::read(home.path()).unwrap(), contents);
    }
}

#[test]
fn no_machine_keeps_grants_in_memory_without_creating_a_file() {
    let home = DataHome::new();
    let store = home.store(None);
    assert_eq!(save(&store, row()).state, AccessState::Granted);
    let visible = store.rows_for_agent(AGENT).unwrap();
    assert_eq!(visible.len(), 1);
    assert!(!visible[0].durable());
    let mut unbound = row();
    unbound.machine_uuid = None;
    assert_eq!(snapshot(&store).row, Some(unbound));
    assert!(!home.path().exists());

    drop(store);
    assert_eq!(
        snapshot(&home.store(None)),
        Snapshot {
            row: None,
            stamp: Stamp::default()
        }
    );
}

#[test]
fn no_machine_leaves_stored_rows_inert_even_on_revoke_and_removal() {
    let home = DataHome::new();
    save(&home.store(Some(MACHINE)), row());
    let bytes = fs::read(home.path()).unwrap();
    let store = home.store(None);
    assert!(snapshot(&store).row.is_none());
    assert!(store.rows_for_agent(AGENT).unwrap().is_empty());
    // The stored row can work again after a restart that reads the id, so
    // neither revoke may answer that access is gone.
    assert_unavailable(&store.revoke(AGENT, ABILITY).unwrap_err());
    assert_eq!(snapshot(&store).stamp.generation, 1);
    assert!(remove_ability(&store).unwrap().is_empty());

    save(&store, row());
    assert!(!snapshot(&store).row.unwrap().durable());
    assert_unavailable(&store.revoke(AGENT, ABILITY).unwrap_err());
    assert!(snapshot(&store).row.is_none());

    save(&store, row());
    let removed = remove_ability(&store).unwrap();
    assert_eq!(
        removed,
        [CommittedChange::new(
            Pair::new(AGENT, ABILITY),
            AccessState::None,
            true
        )]
    );
    assert!(snapshot(&store).row.is_none());
    assert_eq!(fs::read(home.path()).unwrap(), bytes);
    drop(store);
    assert_eq!(snapshot(&home.store(Some(MACHINE))).row, Some(row()));
}

#[test]
fn a_named_revoke_is_unavailable_only_for_a_stored_pair_it_cannot_identify() {
    let home = DataHome::new();
    save(&home.store(Some(MACHINE)), row());
    let bytes = fs::read(home.path()).unwrap();
    let store = home.store(None);
    let revoke = |agent: &str, installed: bool| {
        store.revoke_named(
            agent,
            ABILITY,
            || {
                if installed {
                    Lookup::Available(())
                } else {
                    uninstalled::<()>()
                }
            },
            |_| Default::default(),
            |change| panic!("no withdrawal completed: {change:?}"),
        )
    };
    for installed in [true, false] {
        assert_unavailable(&revoke(AGENT, installed).unwrap_err());
        assert_eq!(revoke("other-agent", installed).unwrap(), AccessState::None);
    }
    assert_eq!(fs::read(home.path()).unwrap(), bytes);
}

#[test]
fn the_latest_withdrawal_owes_the_off_notice_until_it_is_claimed_or_access_is_granted() {
    let home = DataHome::new();
    for machine in [Some(MACHINE), None] {
        let store = home.store(machine);
        let revoke = || {
            store
                .revoke_named_then(
                    AGENT,
                    ABILITY,
                    || Lookup::<_, ()>::Available(()),
                    |_| Default::default(),
                    |change| panic!("published before it settled: {change:?}"),
                    |_| (),
                )
                .unwrap()
                .0
        };
        save(&store, row());
        let first = revoke().expect("the row was removed");
        let repeat = revoke().expect("the notice is still owed");
        assert_eq!(published(&store, first.clone()), None);
        assert_eq!(
            published(&store, repeat.clone()),
            Some(CommittedChange::new(
                Pair::new(AGENT, ABILITY),
                AccessState::None,
                true
            ))
        );
        for spent in [first, repeat] {
            assert_eq!(published(&store, spent), None);
        }
        assert!(revoke().is_none(), "the notice was already published");

        save(&store, row());
        let withdrawn = revoke().unwrap();
        save(&store, row());
        assert_eq!(published(&store, withdrawn), None);
        assert!(revoke().is_some());
    }
}

fn published(store: &AbilityGrants, owed: super::removal::OwedNotice) -> Option<CommittedChange> {
    let mut published = None;
    store
        .publish_notice(owed, |change| published = Some(change))
        .unwrap();
    published
}

#[test]
fn a_newer_grant_cannot_queue_its_notice_before_the_off_notice() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    save(&store, row());
    let (owed, ()) = store
        .revoke_named_then(
            AGENT,
            ABILITY,
            || Lookup::<_, ()>::Available(()),
            |_| Default::default(),
            |_| {},
            |_| (),
        )
        .unwrap();
    let queue = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        store
            .publish_notice(owed.unwrap(), |change| {
                let (granted, done) = std::sync::mpsc::channel();
                let (store, queue) = (&store, &queue);
                scope.spawn(move || {
                    save(store, row());
                    queue.lock().unwrap().push(AccessState::Granted);
                    let _ = granted.send(());
                });
                // Give the grant time to overtake if nothing holds it back.
                let _ = done.recv_timeout(std::time::Duration::from_millis(200));
                queue.lock().unwrap().push(change.state);
            })
            .unwrap();
    });
    assert_eq!(
        queue.into_inner().unwrap(),
        [AccessState::None, AccessState::Granted]
    );
}

#[test]
fn stored_grant_for_another_machine_is_not_visible() {
    let home = DataHome::new();
    save(&home.store(Some(MACHINE)), row());
    let store = home.store(Some("other-machine"));
    assert!(snapshot(&store).row.is_none());
    assert!(store.rows_for_agent(AGENT).unwrap().is_empty());
}

#[test]
fn foreign_machine_row_survives_revoke_without_a_committed_change() {
    let home = DataHome::new();
    save(&home.store(Some(MACHINE)), row());
    let original = fs::read(home.path()).unwrap();
    let store = home.store(Some("other-machine"));

    assert_eq!(store.revoke(AGENT, ABILITY).unwrap(), None);
    assert_eq!(snapshot(&store).stamp.generation, 1);
    assert_eq!(fs::read(home.path()).unwrap(), original);
    drop(store);
    assert_eq!(snapshot(&home.store(Some(MACHINE))).row, Some(row()));
}

#[test]
fn foreign_machine_row_survives_ability_removal_and_only_local_rows_are_reported() {
    let home = DataHome::new();
    save(&home.store(Some(MACHINE)), row());
    let original = fs::read(home.path()).unwrap();
    let store = home.store(Some("other-machine"));

    assert!(remove_ability(&store).unwrap().is_empty());
    assert_eq!(fs::read(home.path()).unwrap(), original);
    let mut local = row();
    local.agent_id = "local".into();
    save(&store, local);
    assert_eq!(
        remove_ability(&store).unwrap(),
        [CommittedChange {
            agent_id: "local".into(),
            ability: ABILITY.into(),
            state: AccessState::None,
            row_removed: true,
        }]
    );
    assert_eq!(snapshot(&store).stamp.generation, 0);
    assert_eq!(
        store.snapshot("local", ABILITY).unwrap().stamp.generation,
        2
    );
    assert!(store.rows_for_agent("local").unwrap().is_empty());
    assert_eq!(fs::read(home.path()).unwrap(), original);
}

#[test]
fn pair_generations_guard_absent_revoke_write_replacement_and_removal() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    let absent_stamp = snapshot(&store).stamp;
    assert_eq!(
        store.revoke(AGENT, ABILITY).unwrap().unwrap(),
        CommittedChange {
            agent_id: AGENT.into(),
            ability: ABILITY.into(),
            state: AccessState::None,
            row_removed: false
        }
    );
    assert_eq!(snapshot(&store).stamp.generation, 1);
    assert!(store
        .compare_and_write(row(), absent_stamp)
        .unwrap()
        .is_none());
    assert!(!home.path().exists());

    save(&store, row());
    let first = snapshot(&store).stamp;
    assert_eq!(first.generation, 2);
    let mut replacement = row();
    replacement.granted_at_ms = 2;
    save(&store, replacement.clone());
    assert_eq!(snapshot(&store).stamp.generation, 3);
    assert!(store.compare_and_write(row(), first).unwrap().is_none());
    assert_eq!(snapshot(&store).row, Some(replacement));

    let mut other = row();
    other.agent_id = "other".into();
    save(&store, other);
    let absent = store.snapshot("third", ABILITY).unwrap().stamp;
    let mut unrelated = row();
    unrelated.ability = "@cortexkit/ability-mail".into();
    save(&store, unrelated.clone());
    let changes = remove_ability(&store).unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[0].agent_id, AGENT);
    assert_eq!(changes[1].agent_id, "other");
    assert!(changes.iter().all(|change| change.row_removed
        && change.ability == ABILITY
        && change.state == AccessState::None));
    assert_eq!(
        snapshot(&store).stamp,
        Stamp {
            generation: 4,
            removal_epoch: 1
        }
    );
    assert_eq!(
        store.snapshot("other", ABILITY).unwrap().stamp.generation,
        2
    );
    let mut third = row();
    third.agent_id = "third".into();
    assert!(store.compare_and_write(third, absent).unwrap().is_none());
    assert_eq!(store.rows_for_agent(AGENT).unwrap(), [unrelated.clone()]);
    assert!(store.rows_for_agent("other").unwrap().is_empty());
    drop(store);
    let reopened = home.store(Some(MACHINE));
    assert_eq!(reopened.rows_for_agent(AGENT).unwrap(), [unrelated]);
    assert_eq!(snapshot(&reopened).stamp, Stamp::default());
}

#[test]
fn every_grant_writer_and_unreadable_store_advances_the_launch_publication_count() {
    let mut store = AbilityGrants::in_memory();
    let mut last = 0;
    let mut advanced = |store: &AbilityGrants, what: &str| {
        let now = store.grants.publication().unwrap();
        assert!(now > last, "{what} did not count as a publication");
        last = now;
    };
    save(&store, row());
    advanced(&store, "compare_and_write");
    store.invalidate_catalog(|_| true);
    advanced(&store, "catalog invalidation");
    store
        .apply_catalog("commit", &[CatalogRowEffect::Remove(Pair::from(&row()))])
        .unwrap();
    advanced(&store, "apply_catalog");
    store.revoke(AGENT, ABILITY).unwrap();
    advanced(&store, "revoke");
    remove_ability(&store).unwrap();
    advanced(&store, "removal");
    store.grants.storage_mut().fault = Some(Fault::Read);
    assert!(store.snapshot(AGENT, ABILITY).is_err());
    advanced(&store, "an unreadable store");
}

#[test]
fn a_settings_batch_is_one_publication_and_keeps_launches_out_while_it_saves() {
    const MAIL: &str = "@cortexkit/ability-mail";
    for machine in [Some(MACHINE), None] {
        let home = DataHome::new();
        let mut store = home.store(machine);
        let before = store.grants.publication().unwrap();

        // Neither checking a batch nor turning it down may refuse a launch.
        let declined = store.commit_settings_grants(batch(&store, &[ABILITY, MAIL]), |_| {
            assert!(store.grants.exclude_writers(before).is_some());
            false
        });
        assert_eq!(declined.unwrap(), None);
        let mut stale = batch(&store, &[ABILITY, MAIL]);
        stale[1].1.generation += 1;
        assert_eq!(store.commit_settings_grants(stale, |_| true).unwrap(), None);
        assert_eq!(store.grants.publication(), Some(before));

        let grants = batch(&store, &[ABILITY, MAIL]);
        let (started, in_publication) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        store.grants.pause_next_publication(started, released);
        std::thread::scope(|scope| {
            let saving = scope.spawn(|| store.commit_settings_grants(grants, |_| true));
            in_publication
                .recv_timeout(crate::test_support::HANG_GUARD)
                .unwrap();
            assert_eq!(store.save_count(), 0, "the count is held before the save");
            assert!(store.grants.exclude_writers(before).is_none());
            drop(release);
            assert_eq!(saving.join().unwrap().unwrap().unwrap().len(), 2);
        });
        assert_eq!(store.grants.publication(), Some(before + 1));

        // Ordinary reads leave the count alone.
        store.snapshot(AGENT, MAIL).unwrap();
        store.rows_for_agent(AGENT).unwrap();
        assert!(store.grants.exclude_writers(before + 1).is_some());

        if machine.is_some() {
            store.fail_saves();
            let grants = batch(&store, &[ABILITY, MAIL]);
            store.commit_settings_grants(grants, |_| true).unwrap_err();
            assert_eq!(store.grants.publication(), Some(before + 2));
        }
    }
}
#[test]
fn the_live_store_reservation_survives_until_the_last_owner_drops() {
    static SLOT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let owner = super::ProductionOwner::acquire(&SLOT).unwrap();
    let store = std::sync::Arc::new(AbilityGrants {
        _production: Some(owner),
        ..AbilityGrants::in_memory()
    });
    let outstanding_call = std::sync::Arc::clone(&store);
    assert!(matches!(
        super::ProductionOwner::acquire(&SLOT),
        Err(StoreError::AlreadyOpen)
    ));
    drop(store);
    assert!(matches!(
        super::ProductionOwner::acquire(&SLOT),
        Err(StoreError::AlreadyOpen)
    ));
    drop(outstanding_call);
    assert!(super::ProductionOwner::acquire(&SLOT).is_ok());
}

#[test]
fn a_catalog_owner_cannot_be_substituted_after_startup() {
    use crate::ability_catalog::reconcile::resolve::ReadOffers;
    use crate::ability_catalog::reconcile::{
        tests::{Home, ROOT},
        ProductionCatalog,
    };

    static SLOT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let grants = Arc::new(AbilityGrants {
        _production: Some(super::ProductionOwner::acquire(&SLOT).unwrap()),
        ..AbilityGrants::in_memory()
    });
    let home = Home::new();
    let wrong_home = Home::new();
    let wrong = wrong_home.load();
    let alternate = wrong_home.load_for(Arc::clone(&grants));
    let right = home.load_for(Arc::clone(&grants));
    fn lookup(
        grants: &AbilityGrants,
        serving: Option<&crate::ability_catalog::reconcile::Serving<'_>>,
    ) -> Result<
        NamedResolution<
            crate::ability_catalog::reconcile::resolve::ResolvedPackage,
            crate::ability_catalog::reconcile::resolve::ResolutionError,
        >,
        StoreError,
    > {
        grants.resolve_named_read(
            AGENT,
            ROOT,
            serving,
            ReadOffers::new(&[], grants.platform()),
            |_| panic!("a lookup without proof must not publish a removal"),
        )
    }
    assert!(matches!(
        lookup(&grants, Some(&right.serving().unwrap())),
        Err(StoreError::DataHomeUnavailable)
    ));
    grants
        .initialize_catalog(|| ProductionCatalog {
            copies: None,
            installations: Some(Arc::clone(&right)),
        })
        .unwrap();
    let wrong_serving = wrong.serving().unwrap();
    assert!(matches!(
        lookup(&grants, Some(&wrong_serving)),
        Err(StoreError::DataHomeUnavailable)
    ));
    assert!(matches!(
        lookup(&grants, Some(&alternate.serving().unwrap())),
        Err(StoreError::DataHomeUnavailable)
    ));
    assert!(matches!(
        lookup(&grants, Some(&right.serving().unwrap())),
        Ok(NamedResolution::Missing(MissingAbility::Unknown))
    ));
    drop(right);
    assert!(matches!(
        grants.installed_catalog(),
        Err(StoreError::DataHomeUnavailable)
    ));
    assert!(matches!(
        grants.initialize_catalog(|| panic!("must not reopen a lost catalog")),
        Err(StoreError::AlreadyOpen)
    ));
}

#[test]
fn a_failed_catalog_load_is_final_for_its_grant_owner() {
    use crate::ability_catalog::reconcile::ProductionCatalog;
    let grants = AbilityGrants::in_memory();
    grants
        .initialize_catalog(|| ProductionCatalog {
            copies: None,
            installations: None,
        })
        .unwrap();
    assert!(matches!(
        grants.installed_catalog(),
        Err(StoreError::DataHomeUnavailable)
    ));
    assert!(matches!(
        grants.initialize_catalog(|| panic!("must not retry a failed load")),
        Err(StoreError::AlreadyOpen)
    ));
}
