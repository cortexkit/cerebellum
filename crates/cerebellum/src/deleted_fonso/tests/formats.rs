//! What a deletion does to each saved format. Whoever adds a format decides it
//! here: does it have rows of one Fonso?

use std::collections::BTreeMap;

enum Then {
    /// Rows of a Fonso, removed by this function.
    Removed(&'static str),
    /// Kept, because.
    Kept(&'static str),
}
use Then::{Kept, Removed};

const JOURNAL: &str = "a journal says what was done";
const GRANTS: &str = "AgentGrants::remove_agent";

const FORMATS: &[(&str, Then)] = &[
    (
        "ability-changes",
        Removed("AbilityGrants::remove_changes_of"),
    ),
    ("ability-grants", Removed("AbilityGrants::remove_agent")),
    (
        "ability-install-applied",
        Kept("it names packages, not a Fonso"),
    ),
    (
        "ability-install-pending",
        Kept("it ends with the install that it belongs to, and changes only rows that exist"),
    ),
    (
        "ability-install-withdrawn",
        Removed("Reconciler::agent_removed"),
    ),
    (
        "ability-use-ledger",
        Kept("it says what Agents and Projects was told, and the next report clears it"),
    ),
    (
        "agent-data-cuts",
        Kept("it holds the steps of moves, which later steps are checked against"),
    ),
    ("agent-grants", Removed(GRANTS)),
    ("app-approval-exceptions", Removed(GRANTS)),
    ("audit-journal", Kept(JOURNAL)),
    ("browser-journal-entry", Kept(JOURNAL)),
    (
        "browser-signed-in-domains",
        Removed("SignedInDomains::remove_agent"),
    ),
    ("browser-standing-grants", Removed(GRANTS)),
    ("call-records", Kept(JOURNAL)),
    ("cingulate-raised", Removed("ConsentDesk::forget_agent")),
    ("computer-grants", Removed(GRANTS)),
    ("computer-journal-entry", Kept(JOURNAL)),
    ("email-rules", Removed("email_rules::Store::remove_agent")),
    (
        "ended-fonsos",
        Kept("it is what keeps the Fonso from getting anything again"),
    ),
    (
        "fleet-permissions",
        Removed(
            "AgentGrants::remove_agent, which refuses the signed records for good and keeps them",
        ),
    ),
    (
        "grant-revokes-unread",
        Kept("it says that a removal couldn't be read, so nobody knows whose it is"),
    ),
    ("launch-attestation", Kept(JOURNAL)),
    ("launch-recovery-clear", Kept(JOURNAL)),
    (
        "mail-replies",
        Kept("it says which emails were answered, as hashes and not by whom, and another Fonso's card needs that"),
    ),
    (
        "mail-restart",
        Kept("it says that Apple Mail has to be opened again, not for whom"),
    ),
    (
        "mail-restriction",
        Kept("the limit must outlive the Fonso"),
    ),
    (
        "mail-source",
        Removed("ProgressFile::prune, once Agents and Projects no longer lists the assignment"),
    ),
    (
        "mail-temporary-signature",
        Kept("it names a signature that Apple Mail may still have, not a Fonso"),
    ),
    (
        "open-app-launch-history",
        Kept("it says how fast apps start, not for whom"),
    ),
    ("permission-removals", Removed(GRANTS)),
    (
        "permission-restart",
        Kept("it names macOS permissions of this program, not a Fonso"),
    ),
    (
        "private-content-marks",
        Kept("old chats stay readable, and losing its mark makes one less careful"),
    ),
    (
        "profile-custody-lock",
        Removed("ProfileCustodyLocks::release_exact, right after the profile"),
    ),
    (
        "profile-registry",
        Removed("ProfileRegistry::delete_durable_for_good"),
    ),
    ("refusal-ring", Kept(JOURNAL)),
    (
        "restore-latency",
        Kept("it says how long windows take to come back, not for whom"),
    ),
    (
        "windows-profile-root-rebind-pending",
        Kept("it is about the folder of all profiles"),
    ),
];

#[test]
fn every_saved_format_says_what_a_deletion_does_to_it() {
    let release: BTreeMap<String, u64> = serde_json::from_str(include_str!(
        "../../../../../scripts/release/readable-formats.json"
    ))
    .unwrap();
    let saved: Vec<&str> = release.keys().map(String::as_str).collect();
    let decided: Vec<&str> = FORMATS.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        decided, saved,
        "a format was added or removed: decide what the deletion of a Fonso does to it"
    );
    for (name, then) in FORMATS {
        let (Removed(why) | Kept(why)) = then;
        assert!(!why.is_empty(), "{name}");
    }
}

#[tokio::test]
async fn deleting_a_fonso_keeps_its_mail_restriction_row() {
    use super::{sweep, Entorhinal, Home, GONE};
    use cerebellum_core::format_floor::{confirm_mail_restriction_floor, module_directory};
    use std::fs;

    let home = Home::new().await;
    confirm_mail_restriction_floor(&home.0).unwrap();
    let path = module_directory(&home.0)
        .join("mail-restrictions")
        .join("limits.json");
    let bytes = br#"{"version":1,"decisions":[{"agent_id":"agent_00000000000000aa","restriction_revision":"2","restricted":true}],"sha256":"309f5610268d4ac16fd627f42328619c80159e609c6d20fb0fc5ecfa42d658d7"}"#;
    fs::write(&path, bytes).unwrap();
    let planes = home.start();

    sweep(&planes, &Entorhinal::with_gone(false)).await;

    assert_eq!(home.files_naming(GONE), ["limits.json"]);
    assert_eq!(fs::read(path).unwrap(), bytes);
}
