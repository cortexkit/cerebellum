use cerebellum_ability::{
    package::{
        builtin_mail_drafts_manifest, builtin_manifest, load_dir, parse_builtin, PHOTOSHOP_EXPORT,
    },
    Token,
};
use cerebellum_core::file_replace::directory_faults;
use cerebellum_core::format_floor::{read_floors, FORMAT_FLOOR_FILE};
use sha2::{Digest, Sha256};

use super::*;
use crate::ability_grants::turn_on::AbilityVersion;

pub(super) fn command_row() -> GrantRow {
    command_row_of(builtin_mail_drafts_manifest())
}

fn command_row_of(manifest: &[u8]) -> GrantRow {
    let version = AbilityVersion::from_package(&parse_builtin(manifest).unwrap());
    GrantRow {
        ability: version.ability,
        reach: version.reach,
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
        picks: Picks {
            mail_address: None,
            apps: vec![],
            sites: vec![],
            stores: Default::default(),
        },
        ..row()
    }
}

#[test]
fn command_coverage_requires_the_subset_and_never_uses_app_or_store_grants() {
    let both = command_row();
    let mut draft_only = both.clone();
    draft_only.reach.app_commands.truncate(1);
    assert!(!draft_only.covers(&both.reach, true));
    assert!(both.covers(&draft_only.reach, true));
    let narrowed = both.allowed_reach(&draft_only.reach, true).unwrap();
    assert_eq!(
        narrowed.app_commands().unwrap(),
        draft_only.reach.app_commands
    );
    assert_eq!(narrowed.apps(), Err(OutOfReach));
    assert_eq!(narrowed.sites(), Err(OutOfReach));
    assert_eq!(narrowed.store_ids(Token::Mail.as_str()), Err(OutOfReach));

    let mut app_only = row();
    app_only.acts_allowed = true;
    app_only.reach.apps[0].macos.as_mut().unwrap().bundle_id = "com.apple.mail".into();
    app_only.reach.stores.clear();
    app_only.reach.sites.clear();
    let mut with_commands = app_only.reach.clone();
    with_commands.app_commands = both.reach.app_commands.clone();
    assert!(!app_only.covers(&with_commands, true));

    let reader =
        AbilityVersion::from_package(&parse_builtin(builtin_manifest(Token::Mail)).unwrap());
    let reader_row = GrantRow {
        ability: reader.ability,
        reach: reader.reach,
        reach_digest: reader.reach_digest,
        ..row()
    };
    assert!(reader_row.covers(&reader_row.reach, false));
    assert!(!reader_row.covers(&both.reach, true));
    assert!(!both.covers(&reader_row.reach, false));
}

#[test]
fn legacy_builtin_and_installed_reach_digests_are_unchanged() {
    for (token, pinned) in [
        (
            Token::Calendar,
            "c908b2c2651bcb32947090fee432bee84a4eb56845818b7fe41d2c3e5a65b52c",
        ),
        (
            Token::Contacts,
            "7b8a73b8ac85691e1d49ccdd40b51571d3f80a20833764e5a104988e3c082c3e",
        ),
        (
            Token::Mail,
            "43d6fb28102e78f5e5ab2de044061cb928c366cd17595f6daeb2184e39696360",
        ),
        (
            Token::Messages,
            "79aaa132ad47daf1b09c93663066b4d29d1f58d53edcdaf96f5859f44398a5fd",
        ),
        (
            Token::Reminders,
            "f748c13841eb8418d14ee59627008a50039d5620b7ac3b2b5d4b884b72aa249a",
        ),
    ] {
        let package = parse_builtin(builtin_manifest(token)).unwrap();
        let version = AbilityVersion::from_package(&package);
        assert_eq!(version.reach_digest, format!("sha256:{pinned}"));
        assert_eq!(
            serde_json::to_value(version.reach).unwrap(),
            package.manifest()["reach"]
        );
    }
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../cerebellum-ability/tests/vectors/package-v1/valid-reach/@acme/ability-sample");
    let package = load_dir(path).unwrap();
    let version = AbilityVersion::from_package(&package);
    assert_eq!(
        version.reach_digest,
        "sha256:2b858cbef989d62261955a33afad6b3cc8dc3200e259fe53cb986a1ad1e3c567"
    );
    assert_eq!(
        serde_json::to_value(version.reach).unwrap(),
        package.manifest()["reach"]
    );
}

#[test]
fn legacy_grant_bytes_and_floor_stay_unchanged_until_a_command_grant() {
    let home = DataHome::new();
    let floor = home.path().with_file_name(FORMAT_FLOOR_FILE);
    let store = home.store(Some(MACHINE));
    store.enable_unrestricted_mail_fixture(AGENT);
    save(&store, row());
    let legacy_bytes = fs::read(home.path()).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(&legacy_bytes)),
        "3a77670281773544d3d5b70d1df632083370b57668d5b758421822f045fdbc81"
    );
    assert!(!floor.exists());

    let command = command_row();
    save(&store, command.clone());
    let command_image: Value = serde_json::from_slice(&fs::read(home.path()).unwrap()).unwrap();
    assert_eq!(
        command_image["format"],
        json!(2),
        "a command image must not pass the old reader's exact format-1 check"
    );
    assert_eq!(read_floors(&floor).unwrap()["ability-grants"], 2);
    let reopened = home.store(Some(MACHINE));
    assert_eq!(snapshot(&reopened).row, Some(row()));
    assert_eq!(
        reopened.snapshot(AGENT, &command.ability).unwrap().row,
        Some(command.clone())
    );

    save(&store, row());
    let rewritten: Value = serde_json::from_slice(&fs::read(home.path()).unwrap()).unwrap();
    assert_eq!(rewritten, command_image);

    store.revoke(AGENT, &command.ability).unwrap();
    assert_eq!(fs::read(home.path()).unwrap(), legacy_bytes);
    assert_eq!(read_floors(&floor).unwrap()["ability-grants"], 2);
}

/// The store knows no review keys, so this holds in builds with and without
/// Photoshop's: its commands are plain text that every reader of format 2 keeps.
#[test]
fn a_photoshop_permission_survives_loading_and_saving_beside_mail_permissions() {
    let photoshop = command_row_of(
        cerebellum_ability::package::HOST_BUILTINS
            .iter()
            .find(|builtin| builtin.name == PHOTOSHOP_EXPORT)
            .unwrap()
            .manifest,
    );
    assert_eq!(photoshop.reach.app_commands.len(), 2);
    let mail = [
        command_row(),
        GrantRow::for_mail_address(AGENT, "ada@example.com", MACHINE),
    ];
    // Mail to one address already needs format 3. Photoshop never does.
    for (mail, format) in [(&mail[..0], 2), (&mail[..1], 2), (&mail[..], 3)] {
        let home = DataHome::new();
        let store = home.store(Some(MACHINE));
        store.enable_unrestricted_mail_fixture(AGENT);
        let saved = [mail, std::slice::from_ref(&photoshop)].concat();
        for row in &saved {
            save(&store, row.clone());
        }
        assert_eq!(document(&home)["format"], json!(format));
        assert_eq!(
            read_floors(&floor_path(&home)).unwrap()["ability-grants"],
            format
        );
        let before = fs::read(home.path()).unwrap();
        drop(store);

        let reopened = home.store(Some(MACHINE));
        let assert_kept = |rows: &[GrantRow]| {
            for row in rows {
                let kept = reopened.snapshot(AGENT, &row.ability).unwrap().row;
                assert_eq!(kept.as_ref(), Some(row));
            }
        };
        assert_kept(&saved);
        // Each of these changes writes the whole file again.
        save(&reopened, row());
        assert_kept(&saved);
        reopened.revoke(AGENT, ABILITY).unwrap().unwrap();
        assert_eq!(fs::read(home.path()).unwrap(), before);

        reopened.revoke(AGENT, PHOTOSHOP_EXPORT).unwrap().unwrap();
        let left = home.store(Some(MACHINE)).rows_for_agent(AGENT).unwrap();
        assert_eq!(left.len(), mail.len());
        assert_kept(mail);
    }
}

/// An early Mail build could have saved a command row in a format 1 file. Such
/// a file is refused rather than converted: every computer that ran one was
/// checked, and none had saved such a row.
#[test]
fn version_one_with_a_command_row_is_malformed_even_for_a_legacy_row_lookup() {
    let home = DataHome::new();
    let contents =
        serde_json::to_vec(&json!({"format": 1, "rows": [row(), command_row()]})).unwrap();
    home.seed(&contents);
    let store = home.store(Some(MACHINE));
    assert!(matches!(
        store.snapshot(AGENT, ABILITY),
        Err(StoreError::Malformed(_))
    ));
}

#[test]
fn command_grant_does_not_replace_the_store_if_the_floor_cannot_be_raised() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    store.enable_unrestricted_mail_fixture(AGENT);
    save(&store, row());
    let legacy_bytes = fs::read(home.path()).unwrap();
    fs::write(
        home.path().with_file_name(FORMAT_FLOOR_FILE),
        b"invalid floor",
    )
    .unwrap();
    let command = command_row();
    let stamp = store.snapshot(AGENT, &command.ability).unwrap().stamp;
    assert!(matches!(
        store.compare_and_write(command, stamp),
        Err(StoreError::Write(_))
    ));
    assert_eq!(fs::read(home.path()).unwrap(), legacy_bytes);
}

fn floor_path(home: &DataHome) -> PathBuf {
    home.path().with_file_name(FORMAT_FLOOR_FILE)
}

fn document(home: &DataHome) -> Value {
    serde_json::from_slice(&fs::read(home.path()).unwrap()).unwrap()
}

fn abilities(store: &AbilityGrants) -> Vec<String> {
    store
        .rows_for_agent(AGENT)
        .unwrap()
        .into_iter()
        .map(|row| row.ability)
        .collect()
}

/// Rows with the stamps a request that starts now would hold.
fn stamped(store: &AbilityGrants, rows: [GrantRow; 2]) -> Vec<(GrantRow, Stamp)> {
    rows.map(|row| {
        let stamp = store.snapshot(AGENT, &row.ability).unwrap().stamp;
        (row, stamp)
    })
    .into()
}

/// Fails every directory sync in the store's folder, so a save replaces the
/// file but can't be confirmed as durable.
struct UnsyncedSaves(PathBuf);

impl UnsyncedSaves {
    fn new(home: &DataHome) -> Self {
        let folder = home.path().parent().unwrap().to_owned();
        directory_faults::fail(&folder, io::ErrorKind::PermissionDenied);
        Self(folder)
    }
}

impl Drop for UnsyncedSaves {
    fn drop(&mut self) {
        directory_faults::clear(&self.0);
    }
}

#[test]
fn a_batch_with_a_command_permission_and_one_without_is_one_format_2_save() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    store.enable_unrestricted_mail_fixture(AGENT);
    let command = command_row();
    // The floor comes first: if it can't be raised, neither row is saved.
    fs::create_dir_all(home.path().parent().unwrap()).unwrap();
    fs::write(floor_path(&home), b"invalid floor").unwrap();
    let grants = stamped(&store, [row(), command.clone()]);
    assert!(matches!(
        store.commit_settings_grants(grants, |_| true),
        Err(StoreError::Write(_))
    ));
    assert!(!home.path().exists());
    assert!(abilities(&store).is_empty());

    fs::remove_file(floor_path(&home)).unwrap();
    let saves = store.save_count();
    // The failed save changed nothing, so its stamps are still current.
    let grants = vec![
        (row(), Stamp::default()),
        (command.clone(), Stamp::default()),
    ];
    let saved = store.commit_settings_grants(grants, |_| true).unwrap();
    assert_eq!(saved.unwrap().len(), 2);
    assert_eq!(store.save_count(), saves + 1);
    assert_eq!(document(&home)["format"], json!(2));
    assert_eq!(
        read_floors(&floor_path(&home)).unwrap()["ability-grants"],
        2
    );
    let reopened = home.store(Some(MACHINE));
    assert_eq!(snapshot(&reopened).row, Some(row()));
    assert_eq!(
        reopened.snapshot(AGENT, &command.ability).unwrap().row,
        Some(command)
    );
}

#[test]
fn a_command_batch_that_fails_before_the_rename_keeps_the_narrower_and_withdrawn_state() {
    for fault in [Fault::Write, Fault::Rename] {
        let home = DataHome::new();
        let mut store = home.store(Some(MACHINE));
        store.enable_unrestricted_mail_fixture(AGENT);
        // The saved permission covers drafts only, and another was withdrawn.
        let mut drafts_only = command_row();
        drafts_only.reach.app_commands.truncate(1);
        save(&store, drafts_only.clone());
        save(&store, row());
        store.revoke(AGENT, ABILITY).unwrap().unwrap();
        let before = fs::read(home.path()).unwrap();

        let grants = stamped(&store, [command_row(), row()]);
        let stamps = [grants[0].1, grants[1].1];
        store.grants.storage_mut().fault = Some(fault);
        assert!(matches!(
            store.commit_settings_grants(grants, |_| true),
            Err(StoreError::Write(_))
        ));
        assert_eq!(fs::read(home.path()).unwrap(), before);
        let kept = store.snapshot(AGENT, &drafts_only.ability).unwrap();
        assert_eq!(kept.row, Some(drafts_only.clone()));
        assert_eq!([kept.stamp, snapshot(&store).stamp], stamps);
        drop(store);
        let reopened = home.store(Some(MACHINE));
        assert_eq!(abilities(&reopened), [drafts_only.ability]);
    }
}

#[test]
fn a_command_batch_that_fails_after_the_rename_is_never_reported_or_split() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    store.enable_unrestricted_mail_fixture(AGENT);
    let command = command_row();
    let withdrawn = GrantRow {
        ability: "@cortexkit/ability-notes".into(),
        ..row()
    };
    save(&store, withdrawn.clone());
    let unsynced = UnsyncedSaves::new(&home);
    // This withdrawal is visible but not durable, so it isn't confirmed.
    assert_unavailable(&store.revoke(AGENT, &withdrawn.ability).unwrap_err());

    let grants = stamped(&store, [row(), command.clone()]);
    let stamps = [grants[0].1, grants[1].1];
    assert_unavailable(&store.commit_settings_grants(grants, |_| true).unwrap_err());
    // One replacement of the file: both rows are visible, and the withdrawn
    // permission is not back.
    let expected = [ABILITY.to_owned(), command.ability.clone()];
    assert_eq!(abilities(&store), expected);
    // Every pair in the batch got a new stamp, so nothing checked before the
    // failed save goes on under the replaced rows.
    for (ability, before) in expected.iter().zip(stamps) {
        let after = store.snapshot(AGENT, ability).unwrap().stamp;
        assert_eq!(after.generation, before.generation + 1, "{ability}");
    }
    // No withdrawal is confirmed until the folder can be synced again.
    for ability in [&withdrawn.ability, &command.ability] {
        assert_unavailable(&store.revoke(AGENT, ability).unwrap_err());
    }
    assert_eq!(abilities(&store), [ABILITY]);
    drop(unsynced);
    for ability in [&withdrawn.ability, &command.ability] {
        let change = store.revoke(AGENT, ability).unwrap().unwrap();
        assert!(
            change.row_removed,
            "{ability} was withdrawn without a notice"
        );
    }
    drop(store);
    assert_eq!(abilities(&home.store(Some(MACHINE))), [ABILITY]);
}

#[test]
fn a_withdrawal_during_a_batch_save_waits_for_it_and_then_wins() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    store.enable_unrestricted_mail_fixture(AGENT);
    let command = command_row();
    let (asked, start) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let (store, ability) = (&store, command.ability.clone());
        let withdrawal = scope.spawn(move || {
            start.recv().unwrap();
            store.revoke(AGENT, &ability)
        });
        let saved = store.commit_settings_grants(stamped(store, [row(), command.clone()]), |_| {
            // The batch holds the store here, so the withdrawal can't
            // finish between its check and its save.
            asked.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(!withdrawal.is_finished());
            true
        });
        assert_eq!(saved.unwrap().unwrap().len(), 2);
        let change = withdrawal.join().unwrap().unwrap().unwrap();
        assert_eq!(
            (change.state, change.row_removed),
            (AccessState::None, true)
        );
    });
    assert_eq!(abilities(&store), [ABILITY]);
    assert_eq!(document(&home)["format"], json!(1));
}

#[test]
fn a_withdrawal_before_a_batch_save_refuses_it_even_when_unconfirmed() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    store.enable_unrestricted_mail_fixture(AGENT);
    let command = command_row();
    save(&store, command.clone());
    for confirmed in [true, false] {
        let grants = stamped(&store, [row(), command.clone()]);
        let unsynced = (!confirmed).then(|| UnsyncedSaves::new(&home));
        assert_eq!(store.revoke(AGENT, &command.ability).is_ok(), confirmed);
        drop(unsynced);
        let mut stale = Vec::new();
        let saved = store.commit_settings_grants(grants, |seen| {
            stale = seen.to_vec();
            true
        });
        assert_eq!(saved.unwrap(), None);
        assert_eq!(stale, [false, true]);
        assert!(abilities(&store).is_empty(), "the batch brought it back");
        save(&store, command.clone());
    }
}

#[test]
fn an_owed_off_notice_is_not_published_once_an_unconfirmed_batch_is_visible() {
    for visible in [true, false] {
        let home = DataHome::new();
        let mut store = home.store(Some(MACHINE));
        store.enable_unrestricted_mail_fixture(AGENT);
        let command = command_row();
        save(&store, command.clone());
        let (owed, ()) = store
            .revoke_named_then(
                AGENT,
                &command.ability,
                || Lookup::<_, ()>::Available(()),
                |_| Default::default(),
                |change| panic!("published before it settled: {change:?}"),
                |_| (),
            )
            .unwrap();
        let unsynced = visible.then(|| UnsyncedSaves::new(&home));
        if !visible {
            store.grants.storage_mut().fault = Some(Fault::Rename);
        }
        let grants = stamped(&store, [row(), command.clone()]);
        assert_unavailable(&store.commit_settings_grants(grants, |_| true).unwrap_err());
        drop(unsynced);
        let on = store.snapshot(AGENT, &command.ability).unwrap().row;
        assert_eq!(on.is_some(), visible);
        let mut notices = Vec::new();
        store
            .publish_notice(owed.unwrap(), |change| notices.push(change))
            .unwrap();
        assert_eq!(notices.is_empty(), visible);
    }
}
