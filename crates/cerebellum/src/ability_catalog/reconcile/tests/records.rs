//! The optional namespace member of an applied record decodes both ways.

use serde_json::json;

use super::*;
use crate::ability_catalog::reconcile::records::InstalledPackage;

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
