//! The launch journal's record of which capture profiles this module made.
//!
//! The capture directory's checked cleanup must not take a directory's name,
//! or a path a record once named, as proof that this module made it. What
//! it can rely on is the launch intent every stamped capture writes before
//! its browser starts: launch attempt and holder `capture-<id>`, the capture
//! disposition, the profile directory's canonical path, and as profile uuid
//! a stamp over the stable identities the root and the directory had when
//! the directory was created (see `login_capture::capture_stamp`). Terminal
//! and active records keep that intent until retention drops them. The
//! capture launcher, and so this lookup, is built only on macOS and Linux.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::collections::{BTreeMap, BTreeSet};

use cerebellum_core::journal::JournalStorage;

use super::{
    windows_launch_descriptor, AuthorizedLaunchIntent, DurableLaunchJournal, LaunchProfile,
    LAUNCH_CODEC_VERSION, V5_LAUNCH_CODEC_VERSION,
};

impl<S: JournalStorage> DurableLaunchJournal<S> {
    /// The launch attempt ids, among `candidates`, that a retained capture
    /// intent names exactly. `candidates` maps each expected attempt id
    /// (`capture-<id>`) to the canonical bytes of the profile directory it
    /// must name and the stamp its profile uuid must equal; the intent's
    /// holder must be the same id. An intent whose profile uuid is not that
    /// stamp, such as one written before stamps existed, matches nothing.
    ///
    /// One pass over the descriptors retention kept, read from memory. A
    /// pruned or undecodable record matches nothing, so its directory has no
    /// evidence of ownership.
    pub(crate) fn recorded_capture_attempts(
        &self,
        candidates: &BTreeMap<String, (Vec<u8>, String)>,
    ) -> BTreeSet<String> {
        let mut recorded = BTreeSet::new();
        if candidates.is_empty() {
            return recorded;
        }
        for (_, descriptor) in self.core.retained_descriptors() {
            if windows_launch_descriptor(descriptor) {
                continue;
            }
            let Ok(intent) = serde_json::from_slice::<AuthorizedLaunchIntent>(descriptor) else {
                continue;
            };
            // Only these formats could record a capture; recovery reads them
            // the same way.
            if !matches!(
                intent.format_version.as_str(),
                LAUNCH_CODEC_VERSION | V5_LAUNCH_CODEC_VERSION
            ) || intent.profile.disposition != LaunchProfile::Capture
            {
                continue;
            }
            let Some((path, stamp)) = candidates.get(&intent.launch_attempt_id) else {
                continue;
            };
            if intent.holder_id == intent.launch_attempt_id
                && intent.profile.profile_uuid == *stamp
                && intent.profile.canonical_profile_path == *path
            {
                recorded.insert(intent.launch_attempt_id);
            }
        }
        recorded
    }
}

/// Record `intent` as a launch whose browser started and was attested, as a
/// capture's launch records it, and return its sequence.
#[cfg(test)]
pub(crate) fn record_dispatched_for_test<S: JournalStorage>(
    journal: &mut DurableLaunchJournal<S>,
    intent: &AuthorizedLaunchIntent,
) -> u64 {
    use super::{
        BrowserProcessGeneration, ExecutableIdentityChain, ExecutableIdentityCheckpoints,
        ExecutableIdentityClaim, ExecutableIdentityRecord, LaunchAttestationRecord,
        LaunchGenerationRecord, LaunchJournalPort,
    };
    let mut handle = journal.record_intent(intent).unwrap();
    let generation = LaunchGenerationRecord {
        intent: intent.clone(),
        process_generation: BrowserProcessGeneration {
            pid: 42,
            start_time_micros: handle.sequence(),
            boot_id: None,
        },
    };
    journal.record_generation(&mut handle, &generation).unwrap();
    let claim = ExecutableIdentityClaim::ImageDigest {
        sha256: "a1b2".into(),
    };
    let attestation = LaunchAttestationRecord {
        generation,
        observed_executable_identity: claim.clone(),
        executable_identity_chain: ExecutableIdentityChain::NoWalkPerformed {
            attestation: ExecutableIdentityRecord { claim, path: None },
        },
        executable_identity_checkpoints: ExecutableIdentityCheckpoints::BeforeSpawnAndAfterExec,
    };
    journal
        .commit_attestation(&mut handle, &attestation)
        .unwrap();
    handle.sequence()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use cerebellum_core::journal::{InMemoryJournalStorage, JournalConfig};

    use super::super::{
        AttestedLaunchRequest, LaunchProfileIdentity, LaunchRouteIdentity,
        PreSpawnIdentityVerification, VerifiedExecutableIdentity,
    };
    use super::*;

    const ID: &str = "capture-18f3a2b4c5d6e7f8-1a2b-3";
    const PATH: &[u8] = b"/synthetic/ck-cerebellum-capture/profile-18f3a2b4c5d6e7f8-1a2b-3";
    /// A stamp as the capture module writes one; its value is synthetic.
    const STAMP: &str =
        "ck-capture-profile-v1-0000000000000000000000000000000000000000000000000000000000000001";

    fn journal(storage: InMemoryJournalStorage) -> DurableLaunchJournal<InMemoryJournalStorage> {
        DurableLaunchJournal::open(
            JournalConfig {
                journal_retention_bytes: 64 * 1024,
                journal_finished_history_bytes: 64 * 1024,
                journal_max_entry_bytes: 32 * 1024,
            },
            storage,
        )
        .unwrap()
    }

    /// A capture intent as `launch_capture_browser` writes one, changed by
    /// `edit`.
    fn intent(edit: impl FnOnce(&mut AttestedLaunchRequest)) -> AuthorizedLaunchIntent {
        let mut request = AttestedLaunchRequest {
            launch_attempt_id: ID.into(),
            holder_id: ID.into(),
            route: LaunchRouteIdentity {
                principal: "direct:agent".into(),
                conversation_key: "conversation-1".into(),
                agent_project_id: "project-1".into(),
                session_kind: cerebellum_core::identity::SessionKind::Primary,
            },
            profile: LaunchProfileIdentity {
                profile_uuid: STAMP.into(),
                canonical_profile_path: PATH.to_vec(),
                disposition: LaunchProfile::Capture,
            },
            executable: PathBuf::from("/synthetic/Browser"),
            arguments: vec![OsString::from("--remote-debugging-pipe")],
            environment: vec![],
            verified_executable_identity: VerifiedExecutableIdentity::ImageDigest {
                sha256: "a1b2".into(),
            },
            pre_spawn_identity_verification: PreSpawnIdentityVerification::Established,
            #[cfg(windows)]
            windows_journal: None,
        };
        edit(&mut request);
        request.durable_intent()
    }

    fn candidates() -> BTreeMap<String, (Vec<u8>, String)> {
        BTreeMap::from([(ID.to_string(), (PATH.to_vec(), STAMP.to_string()))])
    }

    /// An intent recorded before a restart, which startup recovery then
    /// consumed, still proves the directory after the journal is reopened.
    #[test]
    fn a_capture_intent_recovered_at_startup_still_proves_its_directory() {
        let storage = InMemoryJournalStorage::new();
        let mut before = journal(storage.clone());
        let sequence = record_dispatched_for_test(&mut before, &intent(|_| {}));
        assert_eq!(
            before.recorded_capture_attempts(&candidates()),
            BTreeSet::from([ID.to_string()]),
            "an active record proves its directory"
        );
        drop(before);
        let mut restarted = journal(storage.clone());
        assert!(restarted.terminalize_recovered(sequence).is_some());
        drop(restarted);
        let reopened = journal(storage);
        assert_eq!(
            reopened.recorded_capture_attempts(&candidates()),
            BTreeSet::from([ID.to_string()])
        );
    }

    /// Any field that differs from what a capture writes for that directory,
    /// or no record at all, proves nothing.
    #[test]
    fn only_an_exactly_matching_capture_intent_proves_a_directory() {
        let edits: [fn(&mut AttestedLaunchRequest); 6] = [
            |request| request.holder_id = "holder-1".into(),
            |request| request.profile.profile_uuid = "profile-1".into(),
            // An intent written before stamps existed: the attempt id as
            // profile uuid. Its path alone vouches for nothing.
            |request| request.profile.profile_uuid = ID.into(),
            |request| {
                request.profile.canonical_profile_path =
                    b"/synthetic/elsewhere/profile-18f3a2b4c5d6e7f8-1a2b-3".to_vec();
            },
            |request| {
                request.profile.disposition =
                    LaunchProfile::Registry(cerebellum_core::identity::ProfileDisposition::Durable);
            },
            |request| {
                request.launch_attempt_id = "capture-18f3a2b4c5d6e7f8-1a2b-4".into();
                request.holder_id = request.launch_attempt_id.clone();
            },
        ];
        for (index, edit) in edits.into_iter().enumerate() {
            let mut journal = journal(InMemoryJournalStorage::new());
            record_dispatched_for_test(&mut journal, &intent(edit));
            assert_eq!(
                journal.recorded_capture_attempts(&candidates()),
                BTreeSet::new(),
                "edit {index}"
            );
        }
        let empty = journal(InMemoryJournalStorage::new());
        assert_eq!(
            empty.recorded_capture_attempts(&candidates()),
            BTreeSet::new()
        );
    }
}
