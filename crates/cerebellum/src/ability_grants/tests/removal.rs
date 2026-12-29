use std::path::Path;

use super::*;

type Resolution = NamedResolution<(), ()>;

fn resolve_folder(folder: &Path, ability: &str) -> Lookup<(), ()> {
    if folder.is_dir() {
        Lookup::Available(())
    } else {
        Lookup::Absent(Absent::for_test(ability))
    }
}

#[test]
fn removing_a_different_package_cannot_invalidate_a_grant_or_offer() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    let mut granted = row();
    granted.ability = "@example/ability-reader".into();
    save(&store, granted.clone());
    let before = store.snapshot(AGENT, &granted.ability).unwrap();
    assert!(before.row.is_some());
    let result: Result<Resolution, _> = store.resolve_named(
        AGENT,
        &granted.ability,
        || Lookup::Absent(Absent::for_test("@example/ability-other")),
        |_| panic!("a mismatch cannot retire an offer"),
        |_| panic!("a mismatch cannot publish a removal"),
    );
    assert!(matches!(result, Err(StoreError::DataHomeUnavailable)));
    assert_eq!(store.snapshot(AGENT, &granted.ability).unwrap(), before);
}

#[test]
fn deletion_reports_not_installed_once_and_restoration_has_no_grant() {
    let home = DataHome::new();
    let folder = home.0.join("@example/ability-reader");
    fs::create_dir_all(&folder).unwrap();
    let ability = "@example/ability-reader";
    let store = home.store(Some(MACHINE));
    let mut granted = row();
    granted.ability = ability.into();
    save(&store, granted.clone());
    let grant_before_deletion = store.snapshot(AGENT, ability).unwrap().stamp;
    fs::remove_dir(&folder).unwrap();

    let mut published = Vec::new();
    let missing = store.resolve_named(
        AGENT,
        ability,
        || resolve_folder(&folder, ability),
        |name| {
            assert_eq!(name, ability);
            assert!(store.grants.is_locked());
            BTreeSet::new()
        },
        |change| {
            assert!(!store.grants.is_locked(), "publication must run unlocked");
            assert!(store.snapshot(AGENT, ability).unwrap().row.is_none());
            let disk: Value = serde_json::from_slice(&fs::read(home.path()).unwrap()).unwrap();
            assert_eq!(disk["rows"], json!([]));
            published.push(change);
        },
    );
    assert_eq!(
        missing.unwrap(),
        Resolution::Missing(MissingAbility::NotInstalled)
    );
    assert_eq!(MissingAbility::NotInstalled.code(), "ability_not_installed");
    assert_eq!(
        published,
        [CommittedChange::new(
            Pair::new(AGENT, ability),
            AccessState::None,
            true
        )]
    );
    assert_eq!(
        store
            .resolve_named(
                AGENT,
                ability,
                || resolve_folder(&folder, ability),
                |_| BTreeSet::new(),
                |_| panic!("the removed row cannot publish again")
            )
            .unwrap(),
        Resolution::Missing(MissingAbility::Unknown)
    );
    assert_eq!(MissingAbility::Unknown.code(), "ability_unknown");

    fs::create_dir(&folder).unwrap();
    let restored = store
        .resolve_named(
            AGENT,
            ability,
            || resolve_folder(&folder, ability),
            |_| panic!("an installed ability is not removed"),
            |_| panic!("restoring a folder does not grant access"),
        )
        .unwrap();
    let Resolution::Resolved { grant, .. } = restored else {
        panic!("restored folder did not resolve");
    };
    assert_eq!(grant.row, None);
    assert_eq!(grant.stamp.generation, grant_before_deletion.generation + 1);
    assert!(store
        .compare_and_write(granted, grant_before_deletion)
        .unwrap()
        .is_none());
}

#[test]
fn pending_only_removal_retires_offers_and_a_grant_waiting_on_its_check() {
    let home = DataHome::new();
    let store = home.store(None);
    let waiting = snapshot(&store).stamp;
    let pending = [AGENT.to_owned(), "other-session-agent".to_owned()];
    let mut invalidated = BTreeSet::from(pending.clone());
    assert_eq!(
        store
            .resolve_named(
                AGENT,
                ABILITY,
                uninstalled,
                |name| {
                    assert_eq!(name, ABILITY);
                    std::mem::take(&mut invalidated)
                },
                |_| panic!("pending offers do not publish")
            )
            .unwrap(),
        Resolution::Missing(MissingAbility::NotInstalled)
    );
    assert!(invalidated.is_empty());
    let restored = store
        .resolve_named(
            AGENT,
            ABILITY,
            || Lookup::Available(()),
            |_| panic!("the folder resolves again"),
            |_| panic!("nothing was saved"),
        )
        .unwrap();
    assert_eq!(
        restored,
        Resolution::Resolved {
            ability: (),
            grant: Box::new(Snapshot {
                row: None,
                stamp: Stamp {
                    generation: waiting.generation,
                    removal_epoch: waiting.removal_epoch + 1
                }
            }),
        }
    );
    assert_eq!(
        store
            .snapshot(&pending[1], ABILITY)
            .unwrap()
            .stamp
            .removal_epoch,
        1
    );
    assert!(store.compare_and_write(row(), waiting).unwrap().is_none());
    assert!(!home.path().exists());
}

#[test]
fn an_unrelated_agents_grant_does_not_make_a_name_known_to_the_caller() {
    let home = DataHome::new();
    let store = home.store(None);
    save(&store, row());
    let mut published = Vec::new();
    assert_eq!(
        store
            .resolve_named(
                "other",
                ABILITY,
                uninstalled,
                |_| BTreeSet::new(),
                |change| published.push(change)
            )
            .unwrap(),
        Resolution::Missing(MissingAbility::Unknown)
    );
    assert_eq!(
        published,
        [CommittedChange::new(
            Pair::new(AGENT, ABILITY),
            AccessState::None,
            true
        )]
    );
}

#[test]
fn owed_cleanup_blocks_every_named_lookup_and_revoke_even_after_restoration() {
    let home = DataHome::new();
    let mut store = home.store(Some(MACHINE));
    save(&store, row());
    let mut another = row();
    another.agent_id = "other".into();
    save(&store, another);
    let before = fs::read(home.path()).unwrap();
    let waiting = snapshot(&store).stamp;
    let mut pending = BTreeSet::from([AGENT.into()]);
    let no_publish = |_| panic!("a failed cleanup must not publish");
    store.grants.storage_mut().fault = Some(Fault::Rename);
    let call = store.resolve_named(
        AGENT,
        ABILITY,
        uninstalled::<()>,
        |_| std::mem::take(&mut pending),
        no_publish,
    );
    assert!(matches!(call, Err(StoreError::Write(_))));
    assert_unavailable(&call.unwrap_err());
    assert!(pending.is_empty());
    let guard = snapshot(&store);
    assert!(guard.row.is_none());
    assert_eq!(guard.stamp.generation, waiting.generation);
    assert_eq!(guard.stamp.removal_epoch, waiting.removal_epoch + 1);
    assert!(store.rows_for_agent(AGENT).unwrap().is_empty());
    assert!(matches!(
        store.compare_and_write(row(), guard.stamp),
        Err(StoreError::RemovalOwed)
    ));

    let recovered_folder =
        || -> Lookup<(), ()> { panic!("the cleanup write must succeed before resolution") };
    let no_offers = |_: &str| panic!("the offers were invalidated on the first attempt");
    let get = store.resolve_named(AGENT, ABILITY, recovered_folder, no_offers, no_publish);
    let revoke = store.revoke_named(AGENT, ABILITY, recovered_folder, no_offers, no_publish);
    assert!(matches!(get, Err(StoreError::Write(_))));
    assert!(matches!(revoke, Err(StoreError::Write(_))));
    assert_unavailable(&get.unwrap_err());
    assert_unavailable(&revoke.unwrap_err());
    assert_eq!(fs::read(home.path()).unwrap(), before);
    assert_eq!(snapshot(&store).stamp, guard.stamp);

    store.grants.storage_mut().fault = None;
    let mut published = Vec::new();
    let restored = store
        .resolve_named(
            AGENT,
            ABILITY,
            || {
                let disk: Value = serde_json::from_slice(&fs::read(home.path()).unwrap()).unwrap();
                assert_eq!(disk["rows"], json!([]));
                Lookup::Available(())
            },
            no_offers,
            |change| published.push(change),
        )
        .unwrap();
    assert_eq!(
        restored,
        Resolution::Resolved {
            ability: (),
            grant: Box::new(Snapshot {
                row: None,
                stamp: Stamp {
                    generation: waiting.generation + 1,
                    removal_epoch: waiting.removal_epoch + 1
                }
            }),
        }
    );
    assert_eq!(
        published,
        [
            CommittedChange::new(Pair::new(AGENT, ABILITY), AccessState::None, true),
            CommittedChange::new(Pair::new("other", ABILITY), AccessState::None, true),
        ]
    );
    assert!(store.compare_and_write(row(), waiting).unwrap().is_none());
    assert_eq!(save(&store, row()).state, AccessState::Granted);
}

#[test]
fn visible_package_removal_stays_owed_until_the_survivor_is_durable() {
    use cerebellum_core::file_replace::directory_faults;

    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    save(&store, row());
    let path = home.path();
    let dir = path.parent().unwrap();
    directory_faults::fail(dir, std::io::ErrorKind::PermissionDenied);
    assert_unavailable(&remove_ability(&store).unwrap_err());
    let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(disk["rows"], json!([]));

    let waiting = snapshot(&store);
    assert!(matches!(
        store.compare_and_write(row(), waiting.stamp),
        Err(StoreError::RemovalOwed)
    ));
    let retry = || {
        let mut published = Vec::new();
        store
            .resolve_named(
                AGENT,
                ABILITY,
                || Lookup::<_, ()>::Available(()),
                |_| panic!("the package was restored"),
                |change| published.push(change),
            )
            .map(|_| published)
    };
    assert_unavailable(&retry().unwrap_err());
    directory_faults::clear(dir);
    assert_eq!(
        retry().unwrap(),
        [CommittedChange::new(
            Pair::new(AGENT, ABILITY),
            AccessState::None,
            true
        )]
    );
    assert!(retry().unwrap().is_empty());
}

#[test]
fn replayed_catalog_removal_does_not_confirm_an_unsynced_noop() {
    use cerebellum_core::file_replace::directory_faults;

    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    save(&store, row());
    let effects = [CatalogRowEffect::Remove(Pair::new(AGENT, ABILITY))];
    let path = home.path();
    let dir = path.parent().unwrap();
    directory_faults::fail(dir, std::io::ErrorKind::PermissionDenied);
    assert_unavailable(&store.apply_catalog("withdraw", &effects).unwrap_err());
    assert!(snapshot(&store).row.is_none());
    drop(store);
    let reopened = home.store(Some(MACHINE));
    assert_unavailable(&reopened.apply_catalog("withdraw", &effects).unwrap_err());
    directory_faults::clear(dir);
    reopened.apply_catalog("withdraw", &effects).unwrap();
    assert!(snapshot(&reopened).row.is_none());
}

#[test]
fn retry_can_report_not_installed_for_a_pair_with_only_an_invalidated_offer() {
    let home = DataHome::new();
    let mut store = home.store(Some(MACHINE));
    save(&store, row());
    store.grants.storage_mut().fault = Some(Fault::Write);
    let missing = uninstalled::<()>;
    assert_unavailable(
        &store
            .resolve_named(
                "pending-agent",
                ABILITY,
                missing,
                |_| BTreeSet::from(["pending-agent".into()]),
                |_| panic!("a failed cleanup must not publish"),
            )
            .unwrap_err(),
    );
    store.grants.storage_mut().fault = None;
    let mut published = Vec::new();
    assert_eq!(
        store
            .resolve_named(
                "pending-agent",
                ABILITY,
                missing,
                |_| panic!("offers were already removed"),
                |change| published.push(change),
            )
            .unwrap(),
        Resolution::Missing(MissingAbility::NotInstalled)
    );
    assert_eq!(
        published,
        [CommittedChange::new(
            Pair::new(AGENT, ABILITY),
            AccessState::None,
            true
        )]
    );
}

#[test]
fn an_invalid_package_is_not_a_missing_package() {
    let home = DataHome::new();
    let store = home.store(None);
    save(&store, row());
    let before = snapshot(&store);
    assert_eq!(
        store
            .resolve_named(
                AGENT,
                ABILITY,
                || Lookup::<(), _>::Failed("package_invalid"),
                |_| panic!("invalid is not missing"),
                |_| panic!("invalid is not a removal"),
            )
            .unwrap(),
        NamedResolution::Invalid("package_invalid")
    );
    assert_eq!(snapshot(&store), before);
}

#[test]
fn a_catalog_revoke_reaches_the_first_lookup_after_a_restart() {
    let home = DataHome::new();
    save(&home.store(Some(MACHINE)), row());
    // A fresh store has tracked no pair yet, as after a restart.
    let store = home.store(Some(MACHINE));
    let NamedResolution::Resolved { grant, .. } = store
        .resolve_named(
            AGENT,
            ABILITY,
            || Lookup::<_, ()>::Available(()),
            |_| BTreeSet::new(),
            |_| {},
        )
        .unwrap()
    else {
        panic!("the granted ability resolves");
    };
    assert!(grant.row.is_some());

    store.invalidate_catalog(|ability| ability == ABILITY);

    assert_ne!(
        snapshot(&store).stamp,
        grant.stamp,
        "a call bound to the lookup's stamp must fail its first check"
    );
}
