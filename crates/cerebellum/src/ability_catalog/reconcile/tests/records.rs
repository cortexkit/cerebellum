//! Installation records across builds: the optional namespace member of an
//! applied record, and the store names of the grant rows in a pending one.

use cerebellum_ability::{Platform, Token};
use serde_json::json;

use super::*;
use crate::ability_catalog::reconcile::records::InstalledPackage;
use crate::ability_grants::GrantRow;

#[tokio::test]
async fn applied_records_decode_with_and_without_a_namespace() {
    let home = Home::new();
    let install = home.load();
    apply_card_version(&install, 1, "1.0.0", "inc", false).await;
    let current = install.applied_snapshot().packages[ROOT].clone();
    let mut record = serde_json::to_value(&current).unwrap();
    // The fixture's catalog entry declares no namespace, so none is written.
    assert!(record.get("namespace").is_none(), "{record}");

    // A record from an older build, which never wrote the member.
    let older: InstalledPackage = serde_json::from_value(record.clone()).unwrap();
    assert_eq!(older.namespace, None);
    assert_eq!(older, current);

    // A record from this build for a package that declares one.
    record["namespace"] = json!("planner");
    let named: InstalledPackage = serde_json::from_value(record.clone()).unwrap();
    assert_eq!(named.namespace.as_deref(), Some("planner"));
    assert_eq!(serde_json::to_value(&named).unwrap(), record);
}

/// Leave a commit interrupted before its rows were saved, as a build that
/// saved `stores` left it, and load it on macOS. The package reads Messages.
async fn replay_interrupted(home: &Home, stores: &str) -> Arc<Reconciler> {
    let install = home.load();
    let mut fixture = calendar_fixture();
    fixture.ability["reach"]["stores"] = json!([Token::Messages.as_str()]);
    let (bytes, entry) = publish_fixture(fixture, ROOT, "1.0.0", "inc", true);
    run(&install, &active(1, "old", &[entry], vec![bytes]), "1")
        .await
        .unwrap();
    let mut row = grant_effects::row(&install, "agent").0;
    row.machine_uuid = Some("test-computer".into());
    drop(install);

    let mut saved = serde_json::to_value(row).unwrap();
    saved["reach"]["stores"] = json!([stores]);
    saved["picks"]["stores"] = json!({stores: ["all"]});
    fs::write(
        home.grant_document(),
        serde_json::to_vec(&json!({"format": 1, "rows": [&saved]})).unwrap(),
    )
    .unwrap();
    let applied = home.records().load().unwrap().0;
    // A different time tells the pending row from the one in the grant file.
    saved["granted_at_ms"] = json!(11);
    let record = json!({"target": applied, "effects": {"remove": [], "update": [ROOT]},
        "committing": {"id": "commit", "rows": [{"Narrow": saved}], "set_withdrawn": [],
            "delete_withdrawn": [], "notices": [], "reports": [], "retire": []}});
    fs::write(
        home.file(PENDING_FILE),
        serde_json::to_vec(&json!({"format": 1, "record": record})).unwrap(),
    )
    .unwrap();

    let reopened = home.try_load_on(Platform::MacOs).unwrap();
    assert_no_pending(home);
    reopened.install
}

/// The row an interrupted update left, whether it reads Messages, and the name
/// its picks are saved under.
fn replayed(home: &Home, install: &Reconciler) -> (GrantRow, bool, Value) {
    let row = install.grants.snapshot("agent", ROOT).unwrap().row.unwrap();
    assert_eq!(row.granted_at_ms, 11, "the pending row was replayed");
    let version = grant_effects::row(install, "agent").1;
    let covers = row.covers(&version.reach, version.acts);
    let document: Value =
        serde_json::from_slice(&fs::read(home.grant_document()).unwrap()).unwrap();
    (row, covers, document["rows"][0]["picks"]["stores"].clone())
}

#[tokio::test]
async fn an_older_builds_interrupted_update_replays_messages_as_an_inactive_choice() {
    let home = Home::new();
    let install = replay_interrupted(&home, Token::Messages.as_str()).await;
    let (row, covers, saved) = replayed(&home, &install);
    assert!(!covers);
    let version = grant_effects::row(&install, "agent").1;
    assert_eq!(row.allowed_reach(&version.reach, version.acts), None);
    assert_eq!(row.scopes_to_pick_again(&version.reach), [Token::Messages]);
    // The file keeps the name the older build knows.
    assert_eq!(saved, json!({"cap/messages.read@1": ["all"]}));
}

#[tokio::test]
async fn this_builds_interrupted_update_replays_messages_as_picked() {
    let home = Home::new();
    let install = replay_interrupted(&home, "macos:messages.people/v1").await;
    let (_, covers, saved) = replayed(&home, &install);
    assert!(covers);
    assert_eq!(saved, json!({"macos:messages.people/v1": ["all"]}));
}

#[tokio::test]
async fn a_pending_record_saves_messages_rows_under_their_private_name() {
    let home = Home::new();
    let install = home.load();
    apply_card_version(&install, 1, "1.0.0", "inc", false).await;
    let mut row = grant_effects::row(&install, "agent").0;
    row.machine_uuid = Some("test-computer".into());
    row.reach.stores = vec![Token::Messages.as_str().into()];
    row.picks.stores = [(Token::Messages.as_str().into(), vec!["all".into()])].into();
    let applied = install.applied.get();
    let pending: Pending = serde_json::from_value(json!({
        "target": *applied, "effects": {"remove": [], "update": []},
        "committing": {"id": "commit", "rows": [{"Narrow": row}], "set_withdrawn": [],
            "delete_withdrawn": [], "notices": [], "reports": [], "retire": []}}))
    .unwrap();
    let records = Records::at_data_home(&home.path, Platform::MacOs);
    records.write_pending(&pending).unwrap();
    let written = fs::read_to_string(home.file(PENDING_FILE)).unwrap();
    assert!(
        written.contains(r#""macos:messages.people/v1":["all"]"#),
        "{written}"
    );
    assert!(!written.contains("cap/messages.read@1"), "{written}");
    assert_eq!(records.load().unwrap().1, Some(pending));

    // A private name this build doesn't know refuses the record.
    fs::write(
        home.file(PENDING_FILE),
        written.replace("messages.people/v1", "messages.people/v2"),
    )
    .unwrap();
    assert!(records.load().is_err());
}
