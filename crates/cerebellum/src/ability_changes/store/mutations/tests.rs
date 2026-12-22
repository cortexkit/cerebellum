use std::cell::Cell;
use std::fs;

use cerebellum_ability::changes::target::{Caller, Sharing, VerifiedSharing};
use cerebellum_ability::changes::{Ability, Operation};
use cortexkit_test_support::ScratchDir;
use serde_json::json;

use super::super::{withdrawals::AttemptRefusal, Store};
use super::*;
use crate::ability_changes::{Phase, Step, Storage};
use crate::ability_grants::AbilityGrants;

const AGENT: &str = "test-fonso";
const COMPUTER: &str = "test-computer";
const CALENDAR: &str = "@cortexkit/ability-calendar";
const CONTACTS: &str = "@cortexkit/ability-contacts";
const CALENDAR_PAIR: (&str, StoredAbility) = (AGENT, StoredAbility::Calendar);

fn grant(ability: &str) -> GrantRow {
    serde_json::from_value(json!({
        "agent_id": AGENT,
        "ability": ability,
        "reach": {"apps": [], "sites": [], "stores": ["calendar"]},
        "picks": {"apps": [], "sites": [], "stores": {"calendar": ["picked"]}},
        "reach_digest": "sha256:test-reach",
        "acts_allowed": false,
        "granted_at_ms": 20,
        "machine_uuid": COMPUTER,
    }))
    .unwrap()
}

fn key(generation: GrantGeneration) -> RuleKey {
    RuleKey::new(
        Caller {
            computer: COMPUTER.into(),
            fonso: AGENT.into(),
        },
        Ability::Calendar,
        Operation::EventsEdit,
        "picked".into(),
        generation,
        [(
            "picked".into(),
            Sharing::VerifiedPrivate(VerifiedSharing {
                identity: "owner".into(),
                revision: "private-v1".into(),
            }),
        )]
        .into(),
    )
}

fn labels() -> Labels {
    Labels {
        place: "A calendar".into(),
        account: "An account".into(),
    }
}

#[test]
fn a_live_opt_in_binds_every_grant_field_but_not_other_grant_metadata() {
    let home = ScratchDir::new("organizer-opt-in-binding");
    let store = Store::open(&home);
    let mut locked = store.load(|| true).unwrap();
    let original = grant(CALENDAR);
    locked.enable_grants(&[&original], 30).unwrap();
    assert_eq!(locked.live_opt_in(&original).unwrap().unwrap().0, 31);

    let mut altered = original.clone();
    altered.agent_id = "other".into();
    assert!(locked.live_opt_in(&altered).unwrap().is_none());
    altered = original.clone();
    altered.ability = CONTACTS.into();
    assert!(locked.live_opt_in(&altered).unwrap().is_none());
    altered = original.clone();
    altered.machine_uuid = Some("other".into());
    assert!(locked.live_opt_in(&altered).unwrap().is_none());
    altered.machine_uuid = None;
    assert!(matches!(
        locked.live_opt_in(&altered),
        Err(SaveError::Unavailable)
    ));
    assert_eq!(
        locked.enable_grants(&[&altered], 31),
        Err(SaveError::Unavailable)
    );
    altered = original.clone();
    altered
        .picks
        .stores
        .get_mut("calendar")
        .unwrap()
        .push("new".into());
    assert!(locked.live_opt_in(&altered).unwrap().is_none());
    altered = original.clone();
    altered.reach_digest = "sha256:other-reach".into();
    assert!(locked.live_opt_in(&altered).unwrap().is_none());
    altered = original.clone();
    altered.granted_at_ms += 1;
    assert!(locked.live_opt_in(&altered).unwrap().is_none());

    altered = original.clone();
    altered.acts_allowed = true;
    assert_eq!(locked.live_opt_in(&altered).unwrap().unwrap().0, 31);
}

#[test]
fn a_rule_is_exact_and_removal_cannot_revoke_a_later_rule_at_the_same_key() {
    let home = ScratchDir::new("organizer-rule-binding");
    let store = Store::open(&home);
    let mut locked = store.load(|| true).unwrap();
    let original = grant(CALENDAR);
    locked.enable_grants(&[&original], 100).unwrap();
    let generation = locked.live_opt_in(&original).unwrap().unwrap();
    let key = key(generation);
    let first = locked
        .save_rule(
            &original,
            COMPUTER,
            &key,
            SaveExpectation::Absent,
            labels(),
            40,
        )
        .unwrap();
    assert!(is_rule_id(&first.id));
    assert_eq!(first.created_at_ms, 40);
    assert_eq!(first.labels.place, "A calendar");
    assert_eq!(
        locked.live_rules(&original, COMPUTER).unwrap()[0]
            .key
            .to_rule_key(),
        key
    );
    assert!(locked
        .live_rules(&original, "another-computer")
        .unwrap()
        .is_empty());
    let other_labels = Labels {
        place: "Renamed calendar".into(),
        account: "Renamed account".into(),
    };
    assert!(matches!(
        locked.save_rule(
            &original,
            COMPUTER,
            &key,
            SaveExpectation::Absent,
            other_labels,
            40
        ),
        Err(RuleSaveError::AlreadyPresent)
    ));

    let mut edited = original.clone();
    edited.granted_at_ms += 1;
    assert!(locked.live_rules(&edited, COMPUTER).unwrap().is_empty());
    assert!(matches!(
        locked.save_rule(
            &edited,
            COMPUTER,
            &key,
            SaveExpectation::Absent,
            labels(),
            40
        ),
        Err(RuleSaveError::StaleGrant)
    ));
    assert!(locked
        .remove_rule(&first.id, |row| assert_eq!(row.id, first.id))
        .unwrap());
    drop(locked);
    let reopened = Store::open(&home);
    let mut locked = reopened.load(|| true).unwrap();
    let later = locked
        .save_rule(
            &original,
            COMPUTER,
            &key,
            SaveExpectation::Absent,
            labels(),
            1,
        )
        .unwrap();
    assert!(later.rule_version > first.rule_version);
    assert_ne!(later.id, first.id);
    assert!(!locked
        .remove_rule(&first.id, |_| panic!("a later rule was removed"))
        .unwrap());
    assert_eq!(
        locked.live_rules(&original, COMPUTER).unwrap()[0].id,
        later.id
    );
}

#[test]
fn a_failed_batch_withdrawal_fences_its_pairs_and_never_replaces_the_grants() {
    let home = ScratchDir::new("organizer-opt-in-transaction");
    let store = Store::open(&home);
    let calendar = grant(CALENDAR);
    let contacts = grant(CONTACTS);
    let mut locked = store.load(|| true).unwrap();
    locked.enable_grants(&[&calendar, &contacts], 300).unwrap();
    let before = locked.live_opt_in(&calendar).unwrap().unwrap();
    let old_key = key(before);
    locked
        .save_rule(
            &calendar,
            COMPUTER,
            &old_key,
            SaveExpectation::Absent,
            labels(),
            40,
        )
        .unwrap();
    let begin = |grant| locked.begin_attempt(grant).unwrap().unwrap();
    let (edit, other_edit) = (begin(&calendar), begin(&contacts));
    drop(locked);

    store.0.lock().unwrap().fault = Some((Step::Pending, Phase::Before));
    let voided = Cell::new(false);
    let mut locked = store.load(|| true).unwrap();
    assert_eq!(
        locked.with_grant_mutation(
            &[CALENDAR_PAIR],
            GrantMutation::Replace,
            || {
                assert!(store.0.try_lock().is_err());
                voided.set(true);
            },
            || panic!("a grant write must follow a durable withdrawal")
        ),
        Err(SaveError::Unavailable)
    );
    assert!(voided.get());
    drop(locked);

    store.0.lock().unwrap().fault = None;
    let mut locked = store.load(|| true).unwrap();
    assert!(matches!(
        locked.live_opt_in(&calendar),
        Err(SaveError::Unavailable)
    ));
    assert!(locked.live_opt_in(&contacts).unwrap().is_some());
    // The withdrawal wasn't saved, but it still refuses what had started.
    assert_eq!(
        locked.recheck_attempt(&edit, Some(&calendar)),
        Err(AttemptRefusal::Withdrawn)
    );
    assert!(locked.begin_attempt(&calendar).is_err());
    assert_eq!(locked.recheck_attempt(&other_edit, Some(&contacts)), Ok(()));
    assert_eq!(
        locked.recheck_attempt(&other_edit, None),
        Err(AttemptRefusal::Withdrawn)
    );
    let batch = [CALENDAR_PAIR, (AGENT, StoredAbility::Contacts)];
    // Simulate a crash after the withdrawal, before the grant save completes.
    let disk = Storage::new(&home);
    let grant_save = locked
        .with_grant_mutation(
            &batch,
            GrantMutation::Replace,
            || {},
            || {
                let saved = super::super::Image::decode(&fs::read(&disk.path).unwrap()).unwrap();
                assert!(saved.opt_ins.is_empty() && saved.rules.is_empty());
                Err::<(), _>("the grant was not saved")
            },
        )
        .unwrap();
    assert_eq!(grant_save, Err("the grant was not saved"));
    drop(locked);

    let reopened = Store::open(&home);
    let mut locked = reopened.load(|| true).unwrap();
    assert!(locked.live_opt_in(&calendar).unwrap().is_none());
    assert!(locked.live_opt_in(&contacts).unwrap().is_none());
    locked.enable_grants(&[&calendar], 5).unwrap();
    assert!(locked.live_opt_in(&calendar).unwrap().unwrap().0 > before.0);
    assert!(locked.live_rules(&calendar, COMPUTER).unwrap().is_empty());
    assert!(matches!(
        locked.save_rule(
            &calendar,
            COMPUTER,
            &old_key,
            SaveExpectation::Absent,
            labels(),
            5
        ),
        Err(RuleSaveError::StaleGrant)
    ));
}

#[test]
fn an_older_builds_grant_write_does_not_reenable_an_opt_in() {
    let home = ScratchDir::new("organizer-opt-in-older-grant");
    let grants = AbilityGrants::at_data_home(&home, Some(COMPUTER.into()));
    let store = Store::open(&home);
    let snapshot = || grants.snapshot(AGENT, CALENDAR).unwrap();
    let original = grant(CALENDAR);
    grants
        .compare_and_write(original.clone(), snapshot().stamp)
        .unwrap()
        .unwrap();
    store
        .load(|| true)
        .unwrap()
        .enable_grants(&[&snapshot().row.unwrap()], 50)
        .unwrap();
    grants.revoke(AGENT, CALENDAR).unwrap().unwrap();
    assert!(snapshot().row.is_none());
    // The old release can recreate the same picks, but dates each grant save.
    let mut recreated = original;
    recreated.granted_at_ms -= 1;
    grants
        .compare_and_write(recreated, snapshot().stamp)
        .unwrap()
        .unwrap();
    let reopened = Store::open(&home);
    let locked = reopened.load(|| true).unwrap();
    assert!(locked.image().unwrap().opt_ins.len() == 1);
    assert!(locked
        .live_opt_in(&snapshot().row.unwrap())
        .unwrap()
        .is_none());
}

#[test]
fn revoke_proceeds_without_emptying_an_unreadable_store() {
    let home = ScratchDir::new("organizer-opt-in-unreadable-revoke");
    let store = Store::open(&home);
    let disk = Storage::new(&home);
    fs::create_dir_all(disk.path.parent().unwrap()).unwrap();
    fs::write(&disk.path, b"unreadable").unwrap();
    let mut locked = store.load(|| true).unwrap();
    let voided = Cell::new(false);
    assert_eq!(
        locked.with_grant_mutation(
            &[CALENDAR_PAIR],
            GrantMutation::Revoke,
            || voided.set(true),
            || {
                assert!(voided.get());
                "grant removed"
            }
        ),
        Ok("grant removed")
    );
    assert_eq!(fs::read(disk.path).unwrap(), b"unreadable");
}

#[test]
fn losing_the_primary_and_setting_back_the_clock_cannot_reissue_a_generation() {
    let home = ScratchDir::new("organizer-opt-in-lost-file");
    let store = Store::open(&home);
    let original = grant(CALENDAR);
    let mut locked = store.load(|| true).unwrap();
    locked.enable_grants(&[&original], 300).unwrap();
    let old = locked.live_opt_in(&original).unwrap().unwrap().0;
    drop(locked);

    fs::remove_file(Storage::new(&home).path).unwrap();
    let mut locked = store.load(|| true).unwrap();
    let state = locked.state();
    assert!(state.needs_emptying());
    assert!(matches!(
        locked.live_opt_in(&original),
        Err(SaveError::Unavailable)
    ));
    locked.prepare_settings_save(state, true, || {}).unwrap();
    locked.enable_grants(&[&original], 10).unwrap();
    assert!(locked.live_opt_in(&original).unwrap().unwrap().0 > old);
}
