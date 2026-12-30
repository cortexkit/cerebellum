use std::cell::Cell;
use std::fs;
use std::sync::TryLockError;

use cortexkit_test_support::ScratchDir;

use crate::ability_changes::tests::{example, publish_test};
use crate::ability_changes::{format_floor, Phase, Step, FORMAT};

use super::*;

#[test]
fn startup_repairs_pending_and_each_use_reloads_under_the_lock() {
    let home = ScratchDir::new("ability-changes-startup");
    let paths = Storage::new(&home);
    let empty = Image {
        highest_generation: 20,
        ..Image::default()
    };
    publish_test(&paths.path, &example());
    publish_test(&paths.pending, &empty);

    let store = Store::open(&home);
    // Check before doing any other load, which would otherwise mask missing
    // startup recovery.
    assert!(!paths.pending.exists());
    assert_eq!(fs::read(&paths.path).unwrap(), empty.encode().unwrap());
    let loaded = store
        .load(|| {
            assert!(matches!(store.0.try_lock(), Err(TryLockError::WouldBlock)));
            true
        })
        .unwrap();
    assert_eq!(loaded.state(), StoreState::Usable);
    assert!(loaded.image().is_some_and(|image| *image == empty));
    drop(loaded);

    fs::write(&paths.path, b"unreadable now").unwrap();
    let loaded = store.load(|| true).unwrap();
    assert_eq!(loaded.state(), StoreState::Unreadable { newer: false });
    assert!(loaded.image().is_none());
}

#[test]
fn stopped_request_does_not_finish_recovery_or_empty_the_store() {
    let home = ScratchDir::new("ability-changes-stopped");
    let store = Store::open(&home);
    let paths = Storage::new(&home);
    let empty = Image::default();
    publish_test(&paths.path, &example());
    publish_test(&paths.pending, &empty);
    let checks = Cell::new(0);
    assert!(matches!(
        store.load(|| {
            checks.set(checks.get() + 1);
            checks.get() == 1
        }),
        Err(LoadError::Stopped)
    ));
    assert_eq!(fs::read(&paths.path).unwrap(), example().encode().unwrap());
    assert_eq!(fs::read(&paths.pending).unwrap(), empty.encode().unwrap());

    let live = Cell::new(true);
    let mut loaded = store.load(|| live.get()).unwrap();
    live.set(false);
    assert_eq!(
        loaded.empty(|| panic!("a stopped withdrawal must not run")),
        Err(SaveError::Unavailable)
    );
    assert_eq!(loaded.save(example()), Err(SaveError::Unavailable));
    assert!(loaded.image().is_none());
}

#[test]
fn confirmation_rejects_a_changed_state_except_recovering_to_usable() {
    let home = ScratchDir::new("ability-changes-confirmation");
    let store = Store::open(&home);
    let paths = Storage::new(&home);
    let captured = store.load(|| true).unwrap().state();
    assert_eq!(captured, StoreState::Fresh);
    publish_test(&paths.path, &example());
    let mut loaded = store.load(|| true).unwrap();
    assert_eq!(
        loaded.prepare_settings_save(captured, true, || panic!("stale confirmation")),
        Err(SettingsSaveError::Changed)
    );
    drop(loaded);

    publish_test(&paths.pending, &example());
    store.0.lock().unwrap().faults = vec![(Step::Recovery, Phase::Before)];
    let mut loaded = store.load(|| true).unwrap();
    let captured = loaded.state();
    assert_eq!(captured, StoreState::Recovering);
    assert!(loaded.image().is_none());
    assert_eq!(
        loaded.prepare_settings_save(captured, false, || panic!("must not empty in recovery")),
        Err(SettingsSaveError::Unconfirmed)
    );
    drop(loaded);

    store.0.lock().unwrap().faults.clear();
    let mut loaded = store.load(|| true).unwrap();
    assert_eq!(loaded.state(), StoreState::Usable);
    assert_eq!(
        loaded.prepare_settings_save(captured, false, || panic!("recovery is complete")),
        Ok(())
    );
}

#[test]
fn emptying_withdraws_all_under_the_lock_and_a_leftover_pending_cannot_restore_rows() {
    let home = ScratchDir::new("ability-changes-global-withdrawal");
    let store = Store::open(&home);
    let paths = Storage::new(&home);
    let row = example();
    publish_test(&paths.path, &row);
    fs::write(&paths.pending, b"bad pending image").unwrap();

    // An empty primary becomes visible, but pending cleanup is interrupted.
    store.0.lock().unwrap().faults = vec![(Step::Cleanup, Phase::Before)];
    let mut loaded = store.load(|| true).unwrap();
    let captured = loaded.state();
    assert!(captured.needs_emptying());
    let withdrawn = Cell::new(false);
    assert_eq!(
        loaded.prepare_settings_save(captured, false, || {
            assert!(matches!(store.0.try_lock(), Err(TryLockError::WouldBlock)));
            withdrawn.set(true);
        }),
        Err(SettingsSaveError::Unconfirmed)
    );
    assert!(withdrawn.get());
    assert!(loaded.image().is_none());
    drop(loaded);
    assert_eq!(fs::read(&paths.pending).unwrap(), b"bad pending image");

    // Even a readable old pending image would intersect with the empty
    // primary, rather than revive the removed opt-in or its standing rule.
    publish_test(&paths.pending, &row);
    let reopened = Store::open(&home);
    let loaded = reopened.load(|| true).unwrap();
    let image = loaded.image().unwrap();
    assert!(image.opt_ins.is_empty() && image.rules.is_empty());
    assert_eq!(image.highest_generation, row.highest_generation);
    assert!(!paths.pending.exists());
}

#[test]
fn a_failed_global_withdrawal_is_retried_primary_first() {
    let home = ScratchDir::new("ability-changes-empty-retry");
    let store = Store::open(&home);
    let paths = Storage::new(&home);
    let row = example();
    publish_test(&paths.path, &row);
    store.0.lock().unwrap().faults = vec![(Step::Final, Phase::Before)];

    let mut loaded = store.load(|| true).unwrap();
    assert_eq!(loaded.empty(|| {}), Err(SaveError::Unavailable));
    drop(loaded);
    let loaded = store.load(|| true).unwrap();
    assert_eq!(loaded.state(), StoreState::Recovering);
    assert!(loaded.image().is_none());
    assert_eq!(fs::read(&paths.path).unwrap(), row.encode().unwrap());
    assert!(!paths.pending.exists());
    drop(loaded);

    store.0.lock().unwrap().faults.clear();
    let loaded = store.load(|| true).unwrap();
    let image = loaded.image().unwrap();
    assert!(image.opt_ins.is_empty() && image.rules.is_empty());
    assert_eq!(image.highest_generation, row.highest_generation);
}

#[test]
fn only_saves_enabling_changes_repair_a_truncated_floor_or_zero_entry() {
    for bad_floor in [
        br#"{"version":1,"floors":{"ability-changes":"#.as_slice(),
        br#"{"version":1,"floors":{"ability-changes":0}}"#.as_slice(),
    ] {
        let home = ScratchDir::new("ability-changes-floor-repair");
        let paths = Storage::new(&home);
        publish_test(&paths.path, &example());
        let floor = paths.floor.path().unwrap();
        fs::write(floor, bad_floor).unwrap();
        let store = Store::open(&home);

        let mut loaded = store.load(|| true).unwrap();
        let captured = loaded.state();
        assert_eq!(captured, StoreState::Unreadable { newer: false });
        assert!(loaded.image().is_none());
        assert_eq!(fs::read(floor).unwrap(), bad_floor);
        assert_eq!(loaded.prepare_settings_save(captured, false, || {}), Ok(()));
        assert_eq!(fs::read(floor).unwrap(), bad_floor);
        assert!(loaded.image().is_none());
        assert_eq!(
            fs::read(&paths.path).unwrap(),
            Image {
                highest_generation: example().highest_generation,
                ..Image::default()
            }
            .encode()
            .unwrap()
        );
        drop(loaded);

        // The enabling save first establishes a usable empty store, then can
        // publish only the newly issued opt-in after saving the read grant.
        let mut loaded = store.load(|| true).unwrap();
        assert_eq!(loaded.prepare_settings_save(captured, true, || {}), Ok(()));
        assert_eq!(loaded.state(), StoreState::Usable);
        assert!(loaded.image().unwrap().opt_ins.is_empty());
        let format = format_floor::read_floors(floor).unwrap();
        assert_eq!(format.len(), 1);
        assert_eq!(format[FORMAT.name], 1);

        let generation = loaded.allocate_generation(2).unwrap();
        assert!(generation > example().highest_generation);
        let mut opt_ins = example().opt_ins;
        opt_ins[0].generation = generation;
        let new = Image {
            highest_generation: generation,
            opt_ins,
            ..Image::default()
        };
        loaded.save(new.clone()).unwrap();
        drop(loaded);
        assert!(Store::open(&home)
            .load(|| true)
            .unwrap()
            .image()
            .is_some_and(|image| *image == new));
    }
}

#[test]
fn an_inaccessible_floor_is_never_replaced() {
    let home = ScratchDir::new("ability-changes-floor-inaccessible");
    let paths = Storage::new(&home);
    publish_test(&paths.path, &example());
    let floor = paths.floor.path().unwrap();
    fs::create_dir(floor).unwrap();
    let content = floor.join("not-a-floor");
    fs::write(&content, b"leave intact").unwrap();

    let store = Store::open(&home);
    let mut loaded = store.load(|| true).unwrap();
    let captured = loaded.state();
    assert_eq!(captured, StoreState::Unreadable { newer: false });
    assert_eq!(
        loaded.prepare_settings_save(captured, true, || {}),
        Err(SettingsSaveError::Unconfirmed)
    );
    assert!(loaded.image().is_none());
    assert_eq!(fs::read(content).unwrap(), b"leave intact");
}

#[test]
fn enabling_changes_with_newer_data_refuses_without_writing_any_file() {
    let row = example().encode().unwrap();
    let floor = br#"{"version":1,"floors":{"ability-changes":1}}"#;
    for (primary_bytes, pending_bytes, floor_bytes) in [
        (
            row.as_slice(),
            row.as_slice(),
            br#"{"version":1,"floors":{"ability-changes":2}}"#.as_slice(),
        ),
        (
            row.as_slice(),
            row.as_slice(),
            br#"{"version":1,"floors":{"another-format":1}}"#.as_slice(),
        ),
        (
            row.as_slice(),
            row.as_slice(),
            br#"{"version":2,"unrecognized":true}"#.as_slice(),
        ),
        (
            br#"{"format":2}"#.as_slice(),
            row.as_slice(),
            floor.as_slice(),
        ),
        (
            row.as_slice(),
            br#"{"format":2}"#.as_slice(),
            floor.as_slice(),
        ),
    ] {
        let home = ScratchDir::new("ability-changes-newer-writer");
        let paths = Storage::new(&home);
        let floor = paths.floor.path().unwrap();
        fs::create_dir_all(paths.path.parent().unwrap()).unwrap();
        fs::write(&paths.path, primary_bytes).unwrap();
        fs::write(&paths.pending, pending_bytes).unwrap();
        fs::write(floor, floor_bytes).unwrap();

        let store = Store::open(&home);
        let mut loaded = store.load(|| true).unwrap();
        let captured = loaded.state();
        assert_eq!(captured, StoreState::Unreadable { newer: true });
        assert_eq!(
            loaded.prepare_settings_save(captured, true, || panic!("must not withdraw")),
            Err(SettingsSaveError::Unavailable)
        );
        assert_eq!(fs::read(&paths.path).unwrap(), primary_bytes);
        assert_eq!(fs::read(&paths.pending).unwrap(), pending_bytes);
        assert_eq!(fs::read(floor).unwrap(), floor_bytes);
    }
}

#[test]
fn a_crash_before_floor_repair_keeps_changes_off_until_enabling_again() {
    let home = ScratchDir::new("ability-changes-floor-repair-crash");
    let paths = Storage::new(&home);
    publish_test(&paths.path, &example());
    let floor = paths.floor.path().unwrap();
    fs::write(floor, b"incomplete floor").unwrap();
    let store = Store::open(&home);
    store.0.lock().unwrap().faults = vec![(Step::RepairFloor, Phase::Before)];
    let mut loaded = store.load(|| true).unwrap();
    let captured = loaded.state();
    assert_eq!(
        loaded.prepare_settings_save(captured, true, || {}),
        Err(SettingsSaveError::Unconfirmed)
    );
    drop(loaded);
    drop(store);

    let store = Store::open(&home);
    let mut loaded = store.load(|| true).unwrap();
    assert_eq!(loaded.state(), captured);
    assert!(loaded.image().is_none());
    assert!(!paths.pending.exists());
    assert_eq!(fs::read(floor).unwrap(), b"incomplete floor");
    assert_eq!(loaded.prepare_settings_save(captured, true, || {}), Ok(()));
    let image = loaded.image().unwrap();
    assert!(image.opt_ins.is_empty() && image.rules.is_empty());
}
