//! The durable format and exclusive ownership of an address on this computer.

use cerebellum_ability::Platform;
use cerebellum_core::format_floor::{read_floors, FORMAT_FLOOR_FILE};

use super::app_commands::command_row;
use super::*;
use crate::ability::MAIL_ADDRESS;

const ADDRESS: &str = "Ada@example.com";

/// `address_row()` exactly as it stands in the file.
const SAVED_ROW: &str = r#"    {
      "agent_id": "head",
      "ability": "@cortexkit/ability-mail-address",
      "reach": {
        "apps": [],
        "sites": [],
        "stores": [],
        "mail_address": true
      },
      "reach_digest": "sha256:mail-address",
      "acts_allowed": true,
      "picks": {
        "apps": [],
        "sites": [],
        "stores": {},
        "mail_address": "Ada@example.com"
      },
      "granted_at_ms": 1,
      "machine_uuid": "this-machine"
    }"#;

fn address_row() -> GrantRow {
    GrantRow::for_mail_address(AGENT, ADDRESS, MACHINE)
}

fn seed(home: &DataHome, format: u64, rows: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(&json!({"format": format, "rows": rows})).unwrap();
    home.seed(&bytes);
    bytes
}

fn saved(home: &DataHome) -> (String, u64) {
    let text = fs::read_to_string(home.path()).unwrap();
    let document: Value = serde_json::from_str(&text).unwrap();
    (text, document["format"].as_u64().unwrap())
}

fn floor(home: &DataHome) -> u64 {
    read_floors(&home.path().with_file_name(FORMAT_FLOOR_FILE)).unwrap()["ability-grants"]
}

#[test]
fn an_address_row_survives_every_change_to_other_rows_byte_for_byte() {
    let home = DataHome::new();
    let command = command_row();
    // The rows in the order the store saves them.
    let indented = |row: &GrantRow| {
        let text = serde_json::to_string_pretty(row).unwrap();
        format!("    {}", text.replace('\n', "\n    "))
    };
    let rows = [indented(&row()), SAVED_ROW.into(), indented(&command)].join(",\n");
    home.seed(format!("{{\n  \"format\": 3,\n  \"rows\": [\n{rows}\n  ]\n}}").as_bytes());

    let store = home.store(Some(MACHINE));
    assert_eq!(snapshot(&store).row, Some(row()));
    let read = |ability: &str| store.snapshot(AGENT, ability).unwrap().row;
    assert_eq!(read(&command.ability), Some(command.clone()));
    assert_eq!(read(MAIL_ADDRESS), Some(address_row()));

    // Saving a row that is already there writes the same file again.
    let seeded = saved(&home);
    save(&store, row());
    assert_eq!(saved(&home), seeded);
    assert_eq!(floor(&home), 3);

    let mut other = row();
    other.agent_id = "other".into();
    save(&store, other);
    assert!(saved(&home).0.contains(SAVED_ROW));
    store.revoke(AGENT, ABILITY).unwrap().unwrap();
    assert!(saved(&home).0.contains(SAVED_ROW));
    assert_eq!(remove_ability(&store).unwrap().len(), 1);
    store.revoke(AGENT, &command.ability).unwrap().unwrap();
    let (text, format) = saved(&home);
    assert_eq!(
        text,
        format!("{{\n  \"format\": 3,\n  \"rows\": [\n{SAVED_ROW}\n  ]\n}}")
    );
    assert_eq!(format, 3);
    drop(store);
    assert_eq!(
        home.store(Some(MACHINE)).rows_for_agent(AGENT).unwrap(),
        [address_row()]
    );
}

#[test]
fn the_format_falls_back_without_the_address_row_but_the_floor_stays() {
    for (kept, format) in [(command_row(), 2), (row(), 1)] {
        let home = DataHome::new();
        seed(&home, 3, &json!([kept, address_row()]));
        let store = home.store(Some(MACHINE));
        store.enable_unrestricted_mail_fixture(AGENT);
        save(&store, kept.clone());
        assert_eq!((saved(&home).1, floor(&home)), (3, 3));
        let removed = store.revoke(AGENT, MAIL_ADDRESS).unwrap().unwrap();
        assert!(removed.row_removed);
        let (text, saved_format) = saved(&home);
        assert_eq!((saved_format, floor(&home)), (format, 3));
        assert!(!text.contains("mail_address"));
        assert_eq!(store.rows_for_agent(AGENT).unwrap(), [kept]);
    }
}

#[test]
fn a_file_with_an_address_row_is_not_written_unless_the_floor_can_be_raised() {
    let home = DataHome::new();
    let bytes = seed(&home, 3, &json!([row(), address_row()]));
    fs::write(home.path().with_file_name(FORMAT_FLOOR_FILE), b"invalid").unwrap();
    let store = home.store(Some(MACHINE));
    assert!(matches!(
        store.revoke(AGENT, ABILITY),
        Err(StoreError::Write(_))
    ));
    assert_eq!(fs::read(home.path()).unwrap(), bytes);
}

fn opens(home: &DataHome, format: u64, rows: &Value) -> bool {
    let bytes = seed(home, format, rows);
    let store = home.store(Some(MACHINE));
    // Look up an unrelated ability: an invalid row makes the whole file unusable.
    match store.snapshot(AGENT, ABILITY) {
        Ok(_) => true,
        Err(StoreError::Malformed(error)) => {
            let text = error.to_string();
            assert!(!text.contains("example"), "{text} repeats the address");
            assert_refuses_all_mutations(&store);
            assert_eq!(fs::read(home.path()).unwrap(), bytes);
            false
        }
        Err(other) => panic!("wrong error for {rows}: {other:?}"),
    }
}

#[test]
fn an_address_row_needs_both_members_a_valid_address_and_format_3() {
    let home = DataHome::new();
    let valid = json!(address_row());
    assert!(opens(&home, 3, &json!([valid])));
    for format in [1, 2] {
        assert!(!opens(&home, format, &json!([valid])), "format {format}");
    }
    // As with format 2 and a file without commands, a format 3 file without an
    // address row is accepted and saved in the lower format next time.
    assert!(opens(&home, 3, &json!([row_json(), command_row()])));

    for part in ["reach", "picks"] {
        let mut row = valid.clone();
        row[part].as_object_mut().unwrap().remove("mail_address");
        assert!(!opens(&home, 3, &json!([row])), "without {part}");
    }
    for value in [json!(false), json!(null), json!("true"), json!(1)] {
        let mut row = valid.clone();
        row["reach"]["mail_address"] = value;
        assert!(!opens(&home, 3, &json!([row])), "{row}");
        // `false` isn't another way to leave the member out.
        row["picks"].as_object_mut().unwrap().remove("mail_address");
        assert!(!opens(&home, 3, &json!([row])), "{row}");
    }
    for value in [
        json!(null),
        json!(""),
        json!(true),
        json!([ADDRESS]),
        json!("example.com"),
        json!("ada@home@example.com"),
        json!("Ada <ada@example.com>"),
        json!("ada@example.com,bob@example.com"),
        json!(format!("{}@example.com", "a".repeat(100))),
    ] {
        let mut row = valid.clone();
        row["picks"]["mail_address"] = value;
        assert!(!opens(&home, 3, &json!([row])), "{row}");
    }
}

#[test]
fn one_computer_gives_an_address_to_one_agent_only() {
    let home = DataHome::new();
    let row = |address: &str, machine: &str| GrantRow::for_mail_address("other", address, machine);
    for (second, valid) in [
        (row(ADDRESS, MACHINE), false),
        (row("aDA@EXAMPLE.com", MACHINE), false),
        (row(ADDRESS, "other-machine"), true),
        (row("ada+notes@example.com", MACHINE), true),
    ] {
        let rows = json!([address_row(), second]);
        assert_eq!(opens(&home, 3, &rows), valid, "{rows}");
    }
}

#[test]
fn writing_checks_this_computers_rows_including_memory_only_grants() {
    let home = DataHome::new();
    let foreign = GrantRow::for_mail_address("foreign", ADDRESS, "foreign-machine");
    let bytes = seed(&home, 3, &json!([foreign]));
    for machine in [None, Some(MACHINE)] {
        let store = home.store(machine);
        store.enable_unrestricted_mail_fixture(AGENT);
        store.enable_unrestricted_mail_fixture("other");
        assert!(store
            .snapshot("foreign", MAIL_ADDRESS)
            .unwrap()
            .row
            .is_none());
        assert_eq!(store.mail_address_owner(AGENT, ADDRESS).unwrap(), None);
        save(&store, address_row());
        let other = GrantRow::for_mail_address("other", "aDA@EXAMPLE.com", MACHINE);
        assert_eq!(
            store
                .mail_address_owner("other", "aDA@EXAMPLE.com")
                .unwrap()
                .as_deref(),
            Some(AGENT)
        );
        assert_eq!(
            store.mail_address_owner(AGENT, "aDA@EXAMPLE.com").unwrap(),
            None
        );
        let stamp = store.snapshot("other", MAIL_ADDRESS).unwrap().stamp;
        assert!(
            matches!(store.compare_and_write(other, stamp), Err(StoreError::AddressTaken { agent_id }) if agent_id == AGENT)
        );
        assert!(store.snapshot("other", MAIL_ADDRESS).unwrap().row.is_none());
        let tagged = GrantRow::for_mail_address("other", "ada+tag@example.com", MACHINE);
        save(&store, tagged);
        if machine.is_none() {
            assert_eq!(fs::read(home.path()).unwrap(), bytes);
        }
    }
}

#[test]
fn an_address_is_reserved_even_when_the_row_is_hidden_by_pending_cleanup() {
    let store = AbilityGrants::in_memory();
    store.enable_unrestricted_mail_fixture(AGENT);
    save(&store, address_row());
    {
        let mut state = store.lock().unwrap();
        store
            .grants
            .publish(&mut state)
            .owe_removal(Absent::for_test(MAIL_ADDRESS), Default::default());
    }
    assert!(store.snapshot(AGENT, MAIL_ADDRESS).unwrap().row.is_none());
    assert_eq!(
        store
            .mail_address_owner("other", "ada@EXAMPLE.COM")
            .unwrap()
            .as_deref(),
        Some(AGENT)
    );
}

#[test]
fn a_row_from_another_ability_cannot_make_the_next_write_unreadable() {
    let home = DataHome::new();
    let mut unexpected = address_row();
    unexpected.ability = ABILITY.into();
    let original = seed(&home, 3, &json!([unexpected]));
    let store = home.store(Some(MACHINE));
    store.enable_unrestricted_mail_fixture(AGENT);
    let stamp = store.snapshot(AGENT, MAIL_ADDRESS).unwrap().stamp;
    assert!(matches!(
        store.compare_and_write(address_row(), stamp),
        Err(StoreError::Write(error)) if error.kind() == std::io::ErrorKind::InvalidData
    ));
    assert_eq!(fs::read(home.path()).unwrap(), original);
}

#[test]
fn only_an_address_row_covers_a_reach_that_needs_one() {
    let needed = address_row().reach;
    assert!(address_row().covers(&needed, true));
    assert!(!row().covers(&needed, false));
}

#[test]
fn an_installation_record_with_an_address_row_is_refused() {
    let load = |row: GrantRow| CatalogRowEffect::Narrow(Box::new(row)).load(Platform::Linux);
    assert!(load(row()).is_ok());
    assert!(load(address_row()).is_err());
}
