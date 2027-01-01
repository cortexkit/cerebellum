//! The durable formats this module reads back from the operator's data home,
//! with the highest version of each that this build reads, and where their
//! floors live.
//!
//! Staging compares this list against the format floors on disk and refuses
//! a build that reads less than a floor says is there. Each live format uses
//! its reader's own constant, so the list cannot promise a version the reader
//! refuses. Legacy activity formats still count because an existing floor can
//! name them.

use std::collections::BTreeMap;
use std::path::PathBuf;

use cerebellum_core::format_floor::{floor_path, DurableFormat, FLOOR_TREES};

pub(crate) use cerebellum_permissions::ability_grants::ABILITY_CHANGES_FORMAT;

#[cfg(windows)]
pub(crate) use crate::profile::managed::WINDOWS_REBIND_PENDING_FORMAT;
#[cfg(all(test, not(windows)))]
pub(crate) use cerebellum_browser::for_tests::WINDOWS_REBIND_PENDING_FORMAT;

/// Every format whose reader refuses a newer version, as that reader sees it.
pub fn readable_formats() -> Vec<DurableFormat> {
    vec![
        // Under `journal/`.
        cerebellum_core::journal::AUDIT_JOURNAL_FORMAT,
        crate::legacy_activity_files::REFUSAL_RING_READ_FORMAT,
        crate::computer_grants::GRANT_STORE_FORMAT,
        crate::agent_grants::AGENT_GRANT_STORE_FORMAT,
        crate::agent_grants::APP_APPROVAL_EXCEPTIONS_FORMAT,
        // It raises no floor: an older build can do without the file.
        crate::agent_grants::REMOVALS_FORMAT,
        crate::ability_grants::ABILITY_GRANTS_FORMAT,
        crate::email_rules::FORMAT,
        // These two raise no floor: an older build can do without the files. What it
        // would do wrong without the second one, the version of the email rules stops.
        crate::deleted_fonso::ENDED_FORMAT,
        crate::fleet_permissions::FORMAT,
        // It raises no floor: an older build finds the removal in the queue itself.
        crate::grant_revokes::UNREAD_FORMAT,
        crate::mail_leftovers::FORMAT,
        crate::mail_replies::FORMAT,
        crate::mail_restart::FORMAT,
        crate::open_app_history::LAUNCH_HISTORY_FORMAT,
        crate::browser_standing_grants::STANDING_GRANT_STORE_FORMAT,
        crate::browser_launch::LAUNCH_ENTRY_FORMAT,
        crate::browser_launch::LAUNCH_RECOVERY_CLEAR_FORMAT,
        crate::legacy_activity_files::BROWSER_ENTRY_READ_FORMAT,
        crate::legacy_activity_files::COMPUTER_ENTRY_READ_FORMAT,
        crate::cingulate_client::desk::CINGULATE_RAISED_FORMAT,
        #[cfg(windows)]
        WINDOWS_REBIND_PENDING_FORMAT,
        // Under `browser/`.
        crate::profile::REGISTRY_FORMAT,
        crate::browser_signed_in::SIGNED_IN_FORMAT,
        crate::profile_custody::CUSTODY_LOCK_FORMAT,
        // Additive records under `abilities/`, ignored by builds predating catalog installs.
        crate::ability_catalog::reconcile::APPLIED_FORMAT,
        crate::ability_catalog::reconcile::PENDING_FORMAT,
        crate::ability_catalog::reconcile::WITHDRAWN_FORMAT,
        crate::ability_catalog::reconcile::USE_LEDGER_FORMAT,
        // A separate tree keeps rollback to builds predating this optional
        // store a plain swap: their staging gate ignores this tree's floor.
        cerebellum_agent_data::private_content::PRIVATE_CONTENT_FORMAT,
        cerebellum_agent_data::agent_data::CHECKPOINT_READ_FORMAT,
        cerebellum_computer::dispatch::RESTORE_LATENCY_FORMAT,
        // Under `calls/`, outside the backup.
        crate::journal::call_records::CALL_RECORD_FORMAT,
        // Under `mail-restrictions/`, which never comes back from a backup.
        cerebellum_core::format_floor::MAIL_RESTRICTION_FORMAT,
        // Doctor reads notice progress even when the source cannot run.
        cerebellum_core::format_floor::MAIL_SOURCE_FORMAT,
        // In a folder of its own. It raises no floor: an older build can do without it.
        crate::permission_setup::RESTART_FORMAT,
        ABILITY_CHANGES_FORMAT,
    ]
}

/// The floor file of each data tree, resolved through the same data-home
/// ladder the module's stores use, keyed by tree name. `None` when this
/// process has no absolute data home, in which case the module writes no
/// durable store either.
pub fn floor_paths() -> Option<BTreeMap<&'static str, PathBuf>> {
    let data_home = cerebellum_core::platform_dirs::data_home()?;
    Some(
        FLOOR_TREES
            .iter()
            .copied()
            .map(|tree| (tree, floor_path(&data_home, tree)))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use super::{readable_formats, DurableFormat, WINDOWS_REBIND_PENDING_FORMAT};

    fn release_formats_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/release/readable-formats.json")
    }

    fn release_formats_json(formats: impl IntoIterator<Item = DurableFormat>) -> String {
        let mut versions = BTreeMap::new();
        let is_letter_or_digit = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        for DurableFormat { name, version } in formats {
            assert!(
                (1..=64).contains(&name.len())
                    && is_letter_or_digit(name.as_bytes()[0])
                    && name
                        .bytes()
                        .all(|b| is_letter_or_digit(b) || matches!(b, b'.' | b'_' | b'-')),
                "invalid release format name: {name:?}"
            );
            assert!(
                (1..=i32::MAX as u64).contains(&version),
                "invalid release format version for {name}: {version}"
            );
            assert!(
                versions.insert(name, version).is_none(),
                "duplicate release format: {name}"
            );
        }
        assert!(!versions.is_empty(), "no release formats");
        serde_json::to_string_pretty(&versions).expect("serialize release formats") + "\n"
    }

    fn release_formats_pin() -> String {
        let formats = readable_formats().into_iter();
        // The manifest covers every platform. The report used to stage a binary only
        // lists the readers in that binary, so add the Windows reader on other hosts.
        #[cfg(not(windows))]
        let formats = formats.chain([WINDOWS_REBIND_PENDING_FORMAT]);
        release_formats_json(formats)
    }

    /// From the repository root, regenerate with:
    /// `cargo test --locked -p cerebellum --lib durable_formats::tests::write_release_formats_pin -- --ignored --exact`
    #[test]
    #[ignore = "generator: writes the release formats pin; opt in to regenerate it"]
    fn write_release_formats_pin() {
        std::fs::write(release_formats_path(), release_formats_pin())
            .expect("write scripts/release/readable-formats.json");
    }

    #[test]
    #[should_panic(expected = "duplicate release format: reader")]
    fn release_formats_reject_conflicting_reader_versions() {
        release_formats_json([
            DurableFormat::new("reader", 1),
            DurableFormat::new("reader", 2),
        ]);
    }

    #[test]
    fn mail_source_format_and_tree_exist_even_without_the_source_key() {
        use cerebellum_core::format_floor::{FLOOR_TREES, MAIL_SOURCE_TREE};

        assert_eq!(
            FLOOR_TREES
                .iter()
                .filter(|&&name| name == "mail-source")
                .count(),
            1
        );
        assert_eq!(MAIL_SOURCE_TREE, "mail-source");
        assert_eq!(
            readable_formats()
                .into_iter()
                .filter(|reader| reader.name == "mail-source")
                .collect::<Vec<_>>(),
            [DurableFormat::new("mail-source", 1)]
        );
    }

    #[test]
    fn release_formats_pin_matches_the_native_reader_union() {
        let pin = std::fs::read(release_formats_path()).expect("read release formats pin");
        assert_eq!(
            std::str::from_utf8(&pin).unwrap(),
            release_formats_pin(),
            "run the ignored write_release_formats_pin test to regenerate the pin"
        );

        let versions: BTreeMap<String, u64> = serde_json::from_slice(&pin).expect("formats object");
        assert!(!versions.is_empty());
        for (name, reader) in [
            (
                "ability-grants",
                crate::ability_grants::ABILITY_GRANTS_FORMAT,
            ),
            (
                "app-approval-exceptions",
                crate::agent_grants::APP_APPROVAL_EXCEPTIONS_FORMAT,
            ),
            (
                "browser-journal-entry",
                crate::legacy_activity_files::BROWSER_ENTRY_READ_FORMAT,
            ),
            (
                "computer-journal-entry",
                crate::legacy_activity_files::COMPUTER_ENTRY_READ_FORMAT,
            ),
            (
                "windows-profile-root-rebind-pending",
                WINDOWS_REBIND_PENDING_FORMAT,
            ),
        ] {
            assert_eq!(versions.get(name), Some(&reader.version), "{name}");
        }
        assert!(versions["browser-journal-entry"] > 8);
        assert_eq!(
            readable_formats().contains(&WINDOWS_REBIND_PENDING_FORMAT),
            cfg!(windows),
            "the staging report must include the rebind reader only on Windows"
        );
    }

    #[test]
    fn the_module_advertises_the_exact_agent_and_ability_grant_readers() {
        let reader_formats = readable_formats();
        assert!(reader_formats.contains(&crate::agent_grants::AGENT_GRANT_STORE_FORMAT));
        assert!(reader_formats.contains(&crate::ability_grants::ABILITY_GRANTS_FORMAT));
    }

    #[test]
    fn agent_data_staging_advertises_the_reader_ceiling_not_the_default_writer() {
        let formats = readable_formats();
        assert!(formats.contains(&DurableFormat::new("agent-data-cuts", 3)));
        assert!(!formats.contains(&DurableFormat::new("agent-data-cuts", 2)));
    }

    #[test]
    fn release_formats_include_grant_readers_and_the_browser_journal_ceiling() {
        let names: BTreeSet<_> = readable_formats()
            .iter()
            .map(|format| format.name)
            .collect();
        for name in ["ability-grants", "app-approval-exceptions"] {
            assert!(names.contains(name), "missing release reader: {name}");
        }
        assert!(
            readable_formats().contains(&crate::legacy_activity_files::BROWSER_ENTRY_READ_FORMAT)
        );
        assert!(!readable_formats().contains(&DurableFormat::new("browser-journal-entry", 8)));
    }

    #[test]
    fn every_format_is_listed_once_under_its_own_name() {
        let formats = readable_formats();
        let names: BTreeSet<_> = formats.iter().map(|format| format.name).collect();
        assert_eq!(names.len(), formats.len(), "a format is listed twice");
        assert!(formats.iter().all(|format| format.version > 0));
    }

    #[test]
    fn open_app_history_reader_is_listed_for_the_staging_floor_gate() {
        assert!(readable_formats().contains(&crate::open_app_history::LAUNCH_HISTORY_FORMAT));
    }

    #[test]
    fn the_raised_card_registry_reader_is_listed_for_the_staging_floor_gate() {
        assert!(
            readable_formats().contains(&cerebellum_core::format_floor::DurableFormat::new(
                "cingulate-raised",
                4,
            ))
        );
    }

    /// Staging must not take a build that reads only version 1 grants once a
    /// store holds a Browse approval, so the ceiling is pinned by number.
    #[test]
    fn the_grant_store_reader_is_listed_at_version_2() {
        assert!(readable_formats().contains(&DurableFormat::new("agent-grants", 2)));
    }

    /// The release before the first build that saves a permission for one mail
    /// address must already read it, so going back one version keeps the store.
    #[test]
    fn the_ability_grant_reader_is_listed_at_version_3() {
        assert!(readable_formats().contains(&DurableFormat::new("ability-grants", 3)));
        let pin = std::fs::read(release_formats_path()).unwrap();
        let pin: BTreeMap<String, u64> = serde_json::from_slice(&pin).unwrap();
        assert_eq!(pin["ability-grants"], 3);
    }

    /// Staging must not take a build that reads only version 1 rules once the person
    /// has given a "Don't allow" for several computers: it would send those emails.
    #[test]
    fn the_email_rule_reader_is_listed_at_version_2() {
        assert!(readable_formats().contains(&DurableFormat::new("email-rules", 2)));
        let pin = std::fs::read(release_formats_path()).unwrap();
        let pin: BTreeMap<String, u64> = serde_json::from_slice(&pin).unwrap();
        assert_eq!(pin["email-rules"], 2);
    }

    /// The release before the first build that appends steps to an audit journal
    /// must already read that form, so going back one version keeps the journal.
    #[test]
    fn the_audit_journal_reader_is_listed_at_version_5() {
        assert!(readable_formats().contains(&DurableFormat::new("audit-journal", 5)));
        let pin = std::fs::read(release_formats_path()).unwrap();
        let pin: BTreeMap<String, u64> = serde_json::from_slice(&pin).unwrap();
        assert_eq!(pin["audit-journal"], 5);
    }

    #[test]
    fn restore_latency_is_listed_for_the_staging_floor_gate() {
        assert!(readable_formats().contains(&cerebellum_computer::dispatch::RESTORE_LATENCY_FORMAT));
    }

    #[test]
    fn ability_install_withdrawn_and_use_ledger_readers_are_listed() {
        use cerebellum_core::format_floor::DurableFormat;

        let formats = readable_formats();
        assert!(formats.contains(&DurableFormat::new("ability-install-applied", 1)));
        assert!(formats.contains(&DurableFormat::new("ability-install-pending", 1)));
        assert!(formats.contains(&DurableFormat::new("ability-install-withdrawn", 1)));
        assert!(formats.contains(&DurableFormat::new("ability-use-ledger", 1)));
    }
}
