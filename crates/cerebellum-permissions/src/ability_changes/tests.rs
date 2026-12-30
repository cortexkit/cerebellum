use std::cell::Cell;

use cerebellum_ability::changes::target::{Sharing, VerifiedSharing};
use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};

use super::image::{Labels, OptIn, Rule, StoredAbility, StoredCaller, StoredKey, StoredOperation};
use super::*;

fn opt_in(agent_id: &str, generation: u64) -> OptIn {
    OptIn {
        agent_id: agent_id.into(),
        ability: StoredAbility::Calendar,
        generation,
        grant_digest: "sha256:test-grant".into(),
    }
}

fn rule(row: &OptIn, id: &str) -> Rule {
    Rule {
        id: id.into(),
        rule_version: 17,
        created_at_ms: 20,
        key: StoredKey {
            caller: StoredCaller {
                computer: "test-computer".into(),
                agent_id: row.agent_id.clone(),
            },
            ability: row.ability,
            operation: StoredOperation::EventsEdit,
            place: "calendar-id".into(),
            generation: row.generation,
            sharing: [(
                "calendar-id".into(),
                Sharing::VerifiedPrivate(VerifiedSharing {
                    identity: "owner-id".into(),
                    revision: "sharing-revision".into(),
                }),
            )]
            .into(),
        },
        labels: Labels {
            place: "Test calendar".into(),
            account: "Local account".into(),
        },
    }
}

pub(super) fn example() -> Image {
    let opt_in = opt_in("head", 12);
    Image {
        highest_generation: 19,
        rules: vec![rule(&opt_in, "change-rule-example")],
        opt_ins: vec![opt_in],
    }
}

pub(super) fn publish_test(path: &Path, image: &Image) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, image.encode().unwrap()).unwrap();
}

fn usable(snapshot: Snapshot) -> Image {
    let Snapshot::Usable(image) = snapshot else {
        panic!("expected a usable store");
    };
    image
}

#[test]
fn full_v1_example_pins_the_file_bytes() {
    let scratch = ScratchDir::new("ability-changes-format");
    let mut store = Storage::new(&scratch);
    let before = store.load(|| true);
    assert!(matches!(before, Snapshot::Fresh));
    store.save(&before, example()).unwrap();
    let fixture = include_str!("example-v1.json").strip_suffix('\n').unwrap();
    let actual = fs::read(&store.path).unwrap();
    assert_eq!(actual, fixture.as_bytes());
    assert!(usable(Storage::new(&scratch).load(|| true)) == example());
    assert_eq!(
        format_floor::read_floors(store.floor.path().unwrap()).unwrap()[FORMAT.name],
        1
    );
}

#[test]
fn writes_a_fixed_row_order() {
    let scratch = ScratchDir::new("ability-changes-order");
    let mut store = Storage::new(&scratch);
    let mut image = example();
    let opt_in = opt_in("another-fonso", 7);
    image.rules.push(rule(&opt_in, "a-first-id"));
    image.opt_ins.push(opt_in);
    let before = store.load(|| true);
    store.save(&before, image.clone()).unwrap();
    let first = fs::read(&store.path).unwrap();
    image.rules.reverse();
    image.opt_ins.reverse();
    let before = store.load(|| true);
    store.save(&before, image).unwrap();
    assert_eq!(fs::read(&store.path).unwrap(), first);
    let decoded = usable(store.load(|| true));
    assert_eq!(decoded.opt_ins[0].agent_id, "another-fonso");
    assert_eq!(decoded.rules[0].id, "a-first-id");
}

#[test]
fn refuses_unknown_or_duplicate_members_and_invalid_rows() {
    let encoded = example().encode().unwrap();
    let fixture = String::from_utf8(encoded.clone()).unwrap();
    for (old, new) in [
        ("\"format\": 1", "\"format\": 1, \"format\": 1"),
        ("\"format\": 1", "\"format\": 1, \"unknown\": 5"),
        (
            "\"agent_id\": \"head\"",
            "\"agent_id\": \"head\", \"item_name\": \"wrong\"",
        ),
        (
            "\"place\": \"calendar-id\"",
            "\"place\": \"calendar-id\", \"place\": \"calendar-id\"",
        ),
        (
            "\"calendar-id\": {",
            "\"other-calendar\": \"unknown\", \"other-calendar\": \"unknown\", \"calendar-id\": {",
        ),
        ("\"generation\": 12", "\"generation\": 21"),
        ("\"events.edit\"", "\"contacts.edit\""),
    ] {
        let changed = fixture.replacen(old, new, 1);
        assert_ne!(changed, fixture);
        assert!(
            matches!(Image::decode(changed.as_bytes()), Err(ReadError::Invalid)),
            "{new}"
        );
    }

    let sample: Value = serde_json::from_slice(&encoded).unwrap();
    for (list, pointer, replacement) in [
        ("opt_ins", "/generation", json!(13)),
        ("rules", "/id", json!("different-id")),
        ("rules", "/key/operation", json!("events.delete")),
    ] {
        let mut document = sample.clone();
        let mut duplicate = document[list][0].clone();
        *duplicate.pointer_mut(pointer).unwrap() = replacement;
        document[list].as_array_mut().unwrap().push(duplicate);
        assert!(matches!(
            Image::decode(&serde_json::to_vec(&document).unwrap()),
            Err(ReadError::Invalid)
        ));
    }
}

#[test]
fn recovers_only_identical_rows_with_surviving_opt_ins_at_the_highest_watermark() {
    let scratch = ScratchDir::new("ability-changes-intersection");
    let mut store = Storage::new(&scratch);
    let mut first = example();
    for (name, generation) in [
        ("digest", 13),
        ("generation", 14),
        ("labels", 15),
        ("version", 16),
    ] {
        let row = opt_in(name, generation);
        first.rules.push(rule(&row, name));
        first.opt_ins.push(row);
    }
    let mut second = first.clone();
    second.highest_generation = 45;
    second.opt_ins[1].grant_digest = "different-digest".into();
    second.opt_ins[2].generation = 40;
    second.rules[2].key.generation = 40;
    second.rules[3].labels.place = "Different label".into();
    second.rules[4].rule_version = 18;
    publish_test(&store.path, &first);
    publish_test(&store.pending, &second);

    let recovered = usable(store.load(|| true));
    assert_eq!(recovered.highest_generation, 45);
    assert_eq!(
        recovered
            .opt_ins
            .iter()
            .map(|r| r.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["head", "labels", "version"]
    );
    assert_eq!(
        recovered
            .rules
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["change-rule-example"]
    );
    assert!(!store.pending.exists());
    assert!(usable(Storage::new(&scratch).load(|| true)) == recovered);
    assert_eq!(store.allocate_generation(2), Some(46));
    assert_eq!(store.allocate_generation(1), Some(47));
    assert_eq!(store.allocate_generation(80), Some(81));
}

#[test]
fn first_save_does_not_raise_a_floor_over_a_missing_primary() {
    for (step, phase, has_primary) in [
        (Step::Initialize, Phase::Before, false),
        (Step::Initialize, Phase::Sync, true),
        (Step::Floor, Phase::Before, true),
        (Step::Pending, Phase::Before, true),
    ] {
        let scratch = ScratchDir::new("ability-changes-bootstrap");
        let mut store = Storage::new(&scratch);
        let before = store.load(|| true);
        store.faults = vec![(step, phase)];
        assert!(store.save(&before, example()).is_err());
        let mut reopened = Storage::new(&scratch);
        if has_primary {
            assert!(usable(reopened.load(|| true)) == Image::default());
        } else {
            assert!(matches!(reopened.load(|| true), Snapshot::Fresh));
        }
    }
}

#[test]
fn crash_during_save_never_revives_a_removed_opt_in_or_rule() {
    let mut before = example();
    let removed = opt_in("removed", 13);
    before.rules.push(rule(&removed, "removed-with-opt-in"));
    before.opt_ins.push(removed);
    let retained = opt_in("retained", 14);
    before.rules.push(rule(&retained, "removed-rule-only"));
    before.opt_ins.push(retained.clone());
    let mut after = example();
    after.opt_ins.push(retained);
    let added = opt_in("new", 28);
    after.rules.push(rule(&added, "new-rule"));
    after.opt_ins.push(added);
    after.highest_generation = 28;
    let mut strict = example();
    strict.opt_ins.push(opt_in("retained", 14));
    strict.highest_generation = 28;
    before.sort_rows();
    after.sort_rows();
    strict.sort_rows();

    for (step, phase, expected) in [
        (Step::Pending, Phase::Before, &before),
        (Step::Pending, Phase::Sync, &strict),
        (Step::Final, Phase::Before, &strict),
        (Step::Final, Phase::Sync, &strict),
        (Step::Cleanup, Phase::Before, &strict),
        (Step::Cleanup, Phase::Sync, &after),
    ] {
        let scratch = ScratchDir::new("ability-changes-crash");
        let mut store = Storage::new(&scratch);
        let fresh = store.load(|| true);
        store.save(&fresh, before.clone()).unwrap();
        let prior = store.load(|| true);
        store.faults = vec![(step, phase)];
        assert!(store.save(&prior, after.clone()).is_err());
        let mut reopened = Storage::new(&scratch);
        assert!(
            usable(reopened.load(|| true)) == *expected,
            "{step:?}/{phase:?}"
        );

        if (step, phase) == (Step::Cleanup, Phase::Sync) {
            // If the unlink did not survive the crash, the still-present pending
            // image prevents the new permissions from taking effect.
            publish_test(&reopened.pending, &strict);
            assert!(usable(Storage::new(&scratch).load(|| true)) == strict);
        }
    }
}

#[test]
fn stopped_load_does_not_repair_and_recovery_can_resume_after_each_failed_step() {
    for (step, phase) in [
        (Step::Recovery, Phase::Before),
        (Step::Recovery, Phase::Sync),
        (Step::RecoveryCleanup, Phase::Before),
        (Step::RecoveryCleanup, Phase::Sync),
    ] {
        let scratch = ScratchDir::new("ability-changes-recovery");
        let mut store = Storage::new(&scratch);
        let empty = Image {
            highest_generation: 20,
            ..Image::default()
        };
        publish_test(&store.path, &example());
        publish_test(&store.pending, &empty);
        assert!(matches!(store.load(|| false), Snapshot::Stopped));
        assert_eq!(fs::read(&store.path).unwrap(), example().encode().unwrap());
        assert_eq!(fs::read(&store.pending).unwrap(), empty.encode().unwrap());

        store.faults = vec![(step, phase)];
        assert!(matches!(store.load(|| true), Snapshot::Recovering));
        store.faults.clear();
        assert!(usable(store.load(|| true)) == empty);
        assert!(usable(Storage::new(&scratch).load(|| true)) == empty);
    }
}

#[test]
fn failed_cleanup_fences_new_authority_until_recovery_is_durable() {
    let scratch = ScratchDir::new("ability-changes-fenced-cleanup");
    let mut store = Storage::new(&scratch);
    let before = store.load(|| true);
    store.faults = vec![(Step::Cleanup, Phase::Sync)];
    assert!(matches!(
        store.save(&before, example()),
        Err(SaveError::Unconfirmed)
    ));
    assert!(!store.pending.exists());
    store.faults = vec![(Step::Recheck, Phase::Sync)];
    assert!(matches!(store.load(|| true), Snapshot::Recovering));
    store.faults = vec![(Step::Rearm, Phase::Before)];
    assert!(matches!(store.load(|| true), Snapshot::Recovering));
    store.faults.clear();
    let image = usable(store.load(|| true));
    assert!(image.opt_ins.is_empty() && image.rules.is_empty());
    assert_eq!(image.highest_generation, 19);
    assert_eq!(store.allocate_generation(2), Some(20));
}

#[test]
fn missing_or_unreadable_images_distinguish_loss_from_a_new_store() {
    let scratch = ScratchDir::new("ability-changes-unreadable");
    let mut store = Storage::new(&scratch);
    assert!(matches!(store.load(|| true), Snapshot::Fresh));
    publish_test(&store.pending, &example());
    assert!(matches!(
        store.load(|| true),
        Snapshot::Unreadable { newer: false }
    ));
    fs::remove_file(&store.pending).unwrap();
    store.floor.raise(FORMAT).unwrap();
    store.needs_sync = true;
    store.faults = vec![(Step::Recheck, Phase::Sync)];
    assert!(matches!(
        store.load(|| true),
        Snapshot::Unreadable { newer: false }
    ));
    store.faults.clear();
    fs::write(&store.path, b"broken").unwrap();
    fs::write(&store.pending, br#"{"format": 2, "new_field": true}"#).unwrap();
    assert!(matches!(
        store.load(|| true),
        Snapshot::Unreadable { newer: true }
    ));
    fs::remove_file(&store.pending).unwrap();
    publish_test(&store.path, &example());
    fs::write(store.floor.path().unwrap(), b"broken floor").unwrap();
    assert!(matches!(
        store.load(|| true),
        Snapshot::Unreadable { newer: false }
    ));
    store.empty(|| {}).unwrap();
    assert_eq!(
        fs::read(store.floor.path().unwrap()).unwrap(),
        b"broken floor"
    );
    assert!(matches!(
        store.load(|| true),
        Snapshot::Unreadable { newer: false }
    ));
}

#[test]
fn empty_replaces_the_primary_before_removing_an_unreadable_pending_image() {
    let scratch = ScratchDir::new("ability-changes-empty");
    let mut store = Storage::new(&scratch);
    let fresh = store.load(|| true);
    store.save(&fresh, example()).unwrap();
    fs::write(&store.pending, b"broken pending").unwrap();
    store.faults = vec![(Step::Final, Phase::Before)];
    assert!(matches!(store.empty(|| {}), Err(SaveError::Unavailable)));
    assert_eq!(fs::read(&store.path).unwrap(), example().encode().unwrap());
    assert_eq!(fs::read(&store.pending).unwrap(), b"broken pending");

    store.faults = vec![(Step::Cleanup, Phase::Before)];
    assert!(matches!(store.empty(|| {}), Err(SaveError::Unconfirmed)));
    let empty = Image {
        highest_generation: 19,
        ..Image::default()
    };
    assert_eq!(fs::read(&store.path).unwrap(), empty.encode().unwrap());
    assert_eq!(fs::read(&store.pending).unwrap(), b"broken pending");

    let mut reopened = Storage::new(&scratch);
    assert!(matches!(
        reopened.load(|| true),
        Snapshot::Unreadable { newer: false }
    ));
    reopened.empty(|| {}).unwrap();
    assert!(!reopened.pending.exists());
    assert!(usable(reopened.load(|| true)) == empty);
}

#[test]
fn a_failed_read_is_retried_but_a_missing_file_is_not() {
    let attempts = Cell::new(0);
    let value = retry(|| {
        attempts.set(attempts.get() + 1);
        if attempts.get() == 1 {
            Err(ReadError::Invalid)
        } else {
            Ok(None::<Image>)
        }
    });
    assert!(matches!(value, Ok(None)));
    assert_eq!(attempts.get(), 2);
    assert!(matches!(
        retry(|| {
            attempts.set(attempts.get() + 1);
            Ok(None::<Image>)
        }),
        Ok::<_, ReadError>(None)
    ));
    assert_eq!(attempts.get(), 3);
}

#[test]
fn writing_changes_leaves_a_historical_calendar_grant_and_its_floor_untouched() {
    use crate::ability_grants::AbilityGrants;

    let scratch = ScratchDir::new("ability-changes-legacy-grant");
    let journal = format_floor::module_directory(&scratch).join("journal");
    fs::create_dir_all(&journal).unwrap();
    let grant_path = journal.join("ability-grants.json");
    let historical = include_bytes!("../ability_grants/tests/scope_keys/earlier_macos.json");
    fs::write(&grant_path, historical).unwrap();
    let floor = journal.join(FORMAT_FLOOR_FILE);
    let floor_bytes = br#"{"version":1,"floors":{"ability-grants":1}}"#;
    fs::write(&floor, floor_bytes).unwrap();
    let mut changes = Storage::new(&scratch);
    let fresh = changes.load(|| true);
    changes.save(&fresh, example()).unwrap();
    let grants = AbilityGrants::at_data_home_on(
        &scratch,
        Some("this-machine".into()),
        cerebellum_ability::Platform::MacOs,
    );
    assert!(grants
        .snapshot("head", "@cortexkit/ability-calendar")
        .unwrap()
        .row
        .is_some());
    assert_eq!(fs::read(grant_path).unwrap(), historical);
    assert_eq!(fs::read(floor).unwrap(), floor_bytes);
}

/// The refusal of an unknown name lists every kind that exists, so a new one
/// fails here until it is added to `ALL`.
#[test]
fn all_abilities_are_the_ones_the_file_can_name() {
    let refused = serde_json::from_str::<StoredAbility>("\"none\"")
        .err()
        .unwrap();
    let refused = refused.to_string();
    let quoted: Vec<&str> = refused.split('`').skip(1).step_by(2).collect();
    assert_eq!(quoted[0], "none");
    let all = StoredAbility::ALL.map(|ability| json!(ability));
    assert_eq!(json!(quoted[1..]), json!(all));
}
