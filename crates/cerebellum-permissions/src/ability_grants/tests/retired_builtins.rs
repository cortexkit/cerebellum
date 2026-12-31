use super::*;
use cerebellum_ability::package::MAIL_ADDRESS;
use cerebellum_core::format_floor::{read_floors, FormatFloor, FORMAT_FLOOR_FILE};

fn retired(agent: &str) -> Value {
    json!({
        "agent_id": agent,
        "ability": MAIL_ADDRESS,
        "reach": {"apps": [], "sites": [], "stores": [], "mail_address": true},
        "reach_digest": "sha256:mail-address",
        "acts_allowed": true,
        "picks": {"apps": [], "sites": [], "stores": {}, "mail_address": "one@example.invalid"},
        "granted_at_ms": 1,
        "machine_uuid": MACHINE,
    })
}

#[test]
fn two_retired_grants_for_one_address_are_dropped_in_all_readable_formats() {
    for (input_format, kept) in [
        (1, vec![row()]),
        (2, vec![row(), app_commands::command_row()]),
        (3, vec![row(), app_commands::command_row()]),
    ] {
        let home = DataHome::new();
        let mut with_retired = vec![retired(AGENT), retired("other")];
        with_retired.extend(kept.iter().map(|row| serde_json::to_value(row).unwrap()));
        let before =
            serde_json::to_vec(&json!({"format": input_format, "rows": with_retired})).unwrap();
        #[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
        validate_store_snapshot(&before).unwrap();
        home.seed(&before);

        let floor = home.path().with_file_name(FORMAT_FLOOR_FILE);
        FormatFloor::at(&floor)
            .raise(ABILITY_GRANTS_FORMAT)
            .unwrap();
        let store = home.store(Some(MACHINE));
        store.enable_unrestricted_mail_fixture(AGENT);
        assert_eq!(store.rows_for_agent(AGENT).unwrap().len(), kept.len());
        for row in &kept {
            assert_eq!(
                store.snapshot(AGENT, &row.ability).unwrap().row.as_ref(),
                Some(row)
            );
        }
        assert!(store.snapshot(AGENT, MAIL_ADDRESS).unwrap().row.is_none());
        assert!(store.rows_for_agent("other").unwrap().is_empty());
        assert_eq!(fs::read(home.path()).unwrap(), before);

        let baseline = DataHome::new();
        let original = baseline.store(Some(MACHINE));
        original.enable_unrestricted_mail_fixture(AGENT);
        for row in kept {
            save(&original, row);
        }
        save(&store, row());
        assert_eq!(
            fs::read(home.path()).unwrap(),
            fs::read(baseline.path()).unwrap()
        );
        assert_eq!(read_floors(&floor).unwrap()["ability-grants"], 3);
    }
}

#[test]
fn failed_first_write_does_not_restore_retired_grants() {
    let home = DataHome::new();
    let before =
        serde_json::to_vec(&json!({"format": 3, "rows": [row_json(), retired(AGENT)]})).unwrap();
    home.seed(&before);
    let mut store = home.store(Some(MACHINE));
    store.grants.storage_mut().fault = Some(Fault::Write);
    assert!(matches!(
        store.compare_and_write(row(), snapshot(&store).stamp),
        Err(StoreError::Write(_))
    ));
    assert_eq!(store.rows_for_agent(AGENT).unwrap(), [row()]);
    assert!(store.snapshot(AGENT, MAIL_ADDRESS).unwrap().row.is_none());
    assert_eq!(fs::read(home.path()).unwrap(), before);

    drop(store);
    let store = home.store(Some(MACHINE));
    assert!(store.snapshot(AGENT, MAIL_ADDRESS).unwrap().row.is_none());
    save(&store, row());
    let written: Value = serde_json::from_slice(&fs::read(home.path()).unwrap()).unwrap();
    assert_eq!(written, json!({"format": 1, "rows": [row_json()]}));
}
