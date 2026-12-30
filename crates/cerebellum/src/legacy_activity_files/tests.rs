use super::*;
use crate::browser_signed_in::SignedInDomains;
use cerebellum_core::journal::JournalStorage;
use cortexkit_test_support::ScratchDir;

#[test]
fn retire_removes_only_the_two_legacy_records_and_their_own_side_files() {
    let home = ScratchDir::new("legacy-action-records");
    let journal = module_directory(home.path()).join("journal");
    fs::create_dir_all(&journal).unwrap();
    let old = [
        BROWSER,
        COMPUTER,
        ".browser.json.tmp.12.3",
        ".computer.json.probe.48.5",
    ];
    let kept = [
        "browser-launch.json",
        "call_records.jsonl",
        "format-floor.json",
        "agent-grants.json",
        "computer_grants.json",
        ".browser-launch.json.tmp.12.3",
        ".browser.json.tmp.memento",
        "browser.json.notes",
    ];
    for path in old.into_iter().chain(kept) {
        fs::write(journal.join(path), b"not a journal").unwrap();
    }
    retire(home.path());
    for path in old {
        assert!(!journal.join(path).exists(), "{path}");
    }
    for path in kept {
        assert_eq!(
            fs::read(journal.join(path)).unwrap(),
            b"not a journal",
            "{path}"
        );
    }
}

/// It holds the only word on which sites the browsers of older versions signed in to.
#[cfg(unix)]
#[test]
fn a_browser_record_that_cant_be_read_now_stays() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = ScratchDir::new("legacy-action-records-unread");
    let journal = module_directory(home.path()).join("journal");
    fs::create_dir_all(&journal).unwrap();
    let path = journal.join(BROWSER);
    fs::write(&path, b"not a journal").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&path).is_ok() {
        return; // root reads everything
    }
    retire(home.path());
    assert!(path.exists());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    retire(home.path());
    assert!(!path.exists(), "a damaged one never gets readable");
}

#[test]
fn release_readers_start_empty_when_their_old_action_records_are_missing() {
    let home = ScratchDir::new("legacy-action-records-rollback");
    let journal = module_directory(home.path()).join("journal");
    // Both earlier releases prepared these same paths and mapped a missing
    // snapshot to fresh state. Exercise the same prepare/load path still shared
    // by the launch records, without starting either release against real data.
    for name in [BROWSER, COMPUTER] {
        let path = journal.join(name);
        let reader = FilesystemJournalStorage::prepare(&path).unwrap();
        assert!(!path.exists());
        assert_eq!(
            serde_json::to_value(reader.load().unwrap()).unwrap(),
            serde_json::json!({
                "next_sequence": 1, "next_cursor": 1, "entries": {}, "reservations": {},
                "transitions": [], "oversize_flag": false,
            })
        );
    }
}

#[test]
fn legacy_login_evidence_is_saved_without_marking_an_old_profile_complete() {
    let home = ScratchDir::new("legacy-login-evidence");
    let signed_in = SignedInDomains::at_browser_root(
        home.path(),
        #[cfg(target_os = "macos")]
        |directory| crate::profile::managed::backup::protect_at(directory).is_ok(),
    );
    signed_in
        .initialize_profile("fresh", "default", "fresh-uuid", true)
        .unwrap();
    let records = [
        ("older", "older-uuid", "https://seen.example.com"),
        ("older", "older-uuid", "https://untrusted.example.edu/login"),
        ("older", "different-uuid", "https://ignored.example.net"),
        ("fresh", "fresh-uuid", "https://wrong.example.org"),
    ];
    let rows = records
        .map(|(agent, uuid, origin)| {
            serde_json::json!({
                "capability":"browser.present",
                "identity":{"agent_project_id":agent,"profile_name":"default","profile_uuid":uuid},
                "payload":{"outcome":"login_observed","origin":origin},
            })
            .to_string()
        })
        .join("\n");
    signed_in
        .migrate_legacy(
            &rows,
            vec![("older".into(), "default".into(), "older-uuid".into())],
        )
        .unwrap();
    let bytes = fs::read(home.path().join("signed-in-domains.json")).unwrap();
    let saved = String::from_utf8(bytes).unwrap();
    assert!(saved.contains("example.com"));
    assert!(!saved.contains("example.net"));
    assert!(!saved.contains("example.org"));
    assert!(!saved.contains("example.edu"));
    assert!(!saved.contains("/login"));
    let reopened = SignedInDomains::at_browser_root(
        home.path(),
        #[cfg(target_os = "macos")]
        |directory| crate::profile::managed::backup::protect_at(directory).is_ok(),
    );
    assert!(reopened.is_signed_in("older", "default", "https://not-recorded.example.edu"));
    assert!(!reopened.is_signed_in("fresh", "default", "https://not-recorded.example.edu"));
}
