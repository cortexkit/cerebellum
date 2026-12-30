use cortexkit_test_support::ScratchDir;
use serde_json::json;

use super::*;
use crate::ability_changes::store::Store;

const LISTS: &str = "@cortexkit/ability-reminders";

fn grant(agent: &str, computer: &str) -> GrantRow {
    serde_json::from_value(json!({
        "agent_id": agent, "ability": LISTS, "machine_uuid": computer,
        "reach": {"apps": [], "sites": [], "stores": ["reminders"]},
        "picks": {"apps": [], "sites": [], "stores": {"reminders": ["home"]}},
        "reach_digest": "sha256:test-reach", "acts_allowed": false, "granted_at_ms": 20,
    }))
    .unwrap()
}

fn item(id: &str, revision: &str) -> ReadItem {
    ReadItem {
        place: "home".into(),
        item: id.into(),
        revision: revision.into(),
    }
}

/// Whether the item is known, and if so whether it came back uncut.
fn known<Live: Fn() -> bool>(
    store: &LockedStore<'_, Live>,
    scope: &ReadScope,
    id: &str,
    revision: &str,
) -> Option<bool> {
    let read = store.authorized_read(scope, item(id, revision))?;
    assert_eq!((&*read.item, &*read.revision), (id, revision));
    assert_eq!(read.place, "home");
    Some(read.untruncated == KnownBool::Yes)
}

#[test]
fn a_record_holds_two_thousand_items_and_drops_the_oldest_first() {
    let home = ScratchDir::new("organizer-reads-cap");
    let store = Store::open(&home);
    let (lin, sam) = (grant("lin", "here"), grant("sam", "here"));
    let mut changes = store.load(|| true).unwrap();
    changes.enable_grants(&[&lin, &sam], 1).unwrap();
    let scope = changes.read_scope(&lin).unwrap();
    let other = changes.read_scope(&sam).unwrap();
    changes.record_reads(&other, Some(&sam), vec![(item("sams", "1"), true)]);

    let page = (0..MAX_ITEMS).map(|id| (item(&id.to_string(), "1"), true));
    changes.record_reads(&scope, Some(&lin), page.collect());
    assert_eq!(known(&changes, &scope, "0", "1"), Some(true));
    // Reading an item again makes it the newest.
    changes.record_reads(&scope, Some(&lin), vec![(item("0", "1"), true)]);
    changes.record_reads(&scope, Some(&lin), vec![(item("0", "2"), true)]);
    assert_eq!(known(&changes, &scope, "1", "1"), None);
    for (id, revision) in [("0", "1"), ("0", "2"), ("2", "1"), ("1999", "1")] {
        assert_eq!(known(&changes, &scope, id, revision), Some(true), "{id}");
    }
    // Each Fonso has a record of its own.
    assert_eq!(known(&changes, &other, "sams", "1"), Some(true));
    assert_eq!(known(&changes, &other, "0", "1"), None);
    assert_eq!(known(&changes, &scope, "sams", "1"), None);
}

#[test]
fn an_uncut_read_of_the_same_revision_stays_uncut() {
    let home = ScratchDir::new("organizer-reads-cut");
    let store = Store::open(&home);
    let lin = grant("lin", "here");
    let mut changes = store.load(|| true).unwrap();
    changes.enable_grants(&[&lin], 1).unwrap();
    let scope = changes.read_scope(&lin).unwrap();
    for (uncut, expected) in [(false, false), (true, true), (false, true)] {
        changes.record_reads(&scope, Some(&lin), vec![(item("a", "1"), uncut)]);
        assert_eq!(known(&changes, &scope, "a", "1"), Some(expected));
    }
    changes.record_reads(&scope, Some(&lin), vec![(item("a", "2"), false)]);
    assert_eq!(known(&changes, &scope, "a", "2"), Some(false));
}

#[test]
fn only_a_live_opt_in_of_the_same_grant_records_and_a_withdrawal_forgets() {
    let home = ScratchDir::new("organizer-reads-generation");
    let store = Store::open(&home);
    let (lin, sam) = (grant("lin", "here"), grant("sam", "here"));
    let mut changes = store.load(|| true).unwrap();
    assert!(changes.read_scope(&lin).is_none());
    changes.enable_grants(&[&lin, &sam], 1).unwrap();
    let old = changes.read_scope(&lin).unwrap();
    let sams = changes.read_scope(&sam).unwrap();
    let read = || vec![(item("a", "1"), true)];
    changes.record_reads(&old, None, read());
    changes.record_reads(&old, Some(&sam), read());
    changes.record_reads(&old, Some(&grant("lin", "elsewhere")), read());
    assert_eq!(known(&changes, &old, "a", "1"), None);
    changes.record_reads(&old, Some(&lin), read());
    changes.record_reads(&sams, Some(&sam), read());

    let pairs = [("lin", StoredAbility::Reminders)];
    changes.replace_grants(&pairs, || {}, || {}).unwrap();
    changes.record_reads(&old, Some(&lin), read());
    assert_eq!(known(&changes, &old, "a", "1"), None);
    changes.enable_grants(&[&lin], 1).unwrap();
    let new = changes.read_scope(&lin).unwrap();
    changes.record_reads(&old, Some(&lin), read());
    for scope in [&old, &new] {
        assert_eq!(known(&changes, scope, "a", "1"), None);
    }
    assert_eq!(known(&changes, &sams, "a", "1"), Some(true));
    changes.empty(|| {}).unwrap();
    assert_eq!(known(&changes, &sams, "a", "1"), None);
}
