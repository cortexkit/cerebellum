use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cerebellum_core::identity::SessionKind;
use cerebellum_core::journal::{
    EncodedJournalState, FilesystemJournalStorage, InMemoryJournalStorage, JournalBinding,
    JournalCodecError, JournalConfig, JournalError, JournalIdentity, PlaneJournalCodec,
};

#[derive(Debug, Clone, Copy)]
struct AccountingCodec;

impl PlaneJournalCodec for AccountingCodec {
    fn encode(&self, bytes: &[u8]) -> Result<EncodedJournalState, JournalCodecError> {
        Ok(EncodedJournalState {
            accounted_serialized_size: bytes.len() as u64,
            durable_bytes: bytes.to_vec(),
            codec_version: "accounting-test-v1".to_string(),
        })
    }

    fn entry_format(&self) -> Option<cerebellum_core::format_floor::DurableFormat> {
        None
    }
}

fn identity() -> JournalIdentity {
    JournalIdentity {
        witness: cerebellum_core::dispatch_witness::DispatchWitness::armed(),
        principal: "principal-1".to_string(),
        conversation_key: "conversation-1".to_string(),
        agent_project_id: "project-1".to_string(),
        session_kind: SessionKind::Primary,
        origin: Default::default(),
        computer_order: None,
    }
}

fn config(retention_bytes: u64) -> JournalConfig {
    JournalConfig {
        journal_retention_bytes: retention_bytes,
        journal_finished_history_bytes: retention_bytes,
        journal_max_entry_bytes: retention_bytes,
    }
}

fn store(retention_bytes: u64) -> JournalBinding<AccountingCodec> {
    JournalBinding::new(
        AccountingCodec,
        config(retention_bytes),
        InMemoryJournalStorage::new(),
    )
    .unwrap()
}

static DIRECTORY_SEQUENCE: AtomicU64 = AtomicU64::new(1);

struct TemporaryDirectory(PathBuf);

impl TemporaryDirectory {
    fn new(test_name: &str) -> Self {
        let sequence = DIRECTORY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "cerebellum-accounting-{test_name}-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("temporary accounting directory");
        Self(path)
    }

    fn journal_path(&self) -> PathBuf {
        self.0.join("journal.json")
    }
}

impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn filesystem_store(
    retention_bytes: u64,
    path: &Path,
) -> JournalBinding<AccountingCodec, FilesystemJournalStorage> {
    JournalBinding::new(
        AccountingCodec,
        config(retention_bytes),
        FilesystemJournalStorage::new(path),
    )
    .unwrap()
}

fn compact_record_size(path: &Path, collection: &str, sequence: u64) -> u64 {
    let stored: serde_json::Value =
        serde_json::from_slice(&fs::read(path).expect("read journal file"))
            .expect("parse journal file");
    serde_json::to_vec(&stored["state"][collection][sequence.to_string()])
        .expect("serialize stored record")
        .len() as u64
}

fn compact_transition_bytes(path: &Path) -> u64 {
    let stored: serde_json::Value =
        serde_json::from_slice(&fs::read(path).expect("read journal file"))
            .expect("parse journal file");
    stored["state"]["transitions"]
        .as_array()
        .expect("stored terminal transitions")
        .iter()
        .map(|transition| {
            serde_json::to_vec(transition)
                .expect("serialize stored transition")
                .len() as u64
        })
        .sum()
}

#[test]
fn active_reservation_charge_matches_the_full_serialized_record() {
    let directory = TemporaryDirectory::new("active");
    let path = directory.journal_path();
    let mut journal = filesystem_store(10_000, &path);
    let handle = journal.reserve(identity(), b"invoke-1".to_vec()).unwrap();

    let actual = compact_record_size(&path, "reservations", 1);
    assert_eq!(journal.active_reserved_bytes(), actual);
    assert_eq!(journal.retained_bytes(), actual);
    assert_eq!(handle.sequence(), 1);
}

#[test]
fn retention_counts_active_reservation_records_absolutely() {
    let mut probe = store(10_000);
    probe.reserve(identity(), b"invoke-1".to_vec()).unwrap();
    let one_record = probe.active_reserved_bytes();

    let mut journal = store(one_record * 2 - 1);
    journal.reserve(identity(), b"invoke-1".to_vec()).unwrap();
    assert_eq!(journal.active_reserved_bytes(), one_record);
    assert_eq!(journal.retained_bytes(), one_record);
    assert_eq!(
        journal.reserve(identity(), b"invoke-2".to_vec()),
        Err(JournalError::ReservationFailed)
    );
}

#[test]
fn dispatch_and_finalization_reaccount_each_full_record() {
    let directory = TemporaryDirectory::new("lifecycle");
    let path = directory.journal_path();
    let mut journal = filesystem_store(10_000, &path);
    let handle = journal.reserve(identity(), b"invoke-1".to_vec()).unwrap();
    assert_eq!(
        journal.active_reserved_bytes(),
        compact_record_size(&path, "reservations", 1)
    );

    let token = journal
        .commit_dispatched(handle, b"dispatch-material".to_vec(), b"allowed".to_vec())
        .unwrap();
    assert_eq!(
        journal.active_reserved_bytes(),
        compact_record_size(&path, "reservations", 1)
    );
    assert_eq!(journal.retained_bytes(), journal.active_reserved_bytes());

    journal
        .finalize_dispatched(token, b"result".to_vec())
        .unwrap();
    assert_eq!(journal.active_reserved_bytes(), 0);
    assert_eq!(
        journal.retained_bytes(),
        compact_record_size(&path, "entries", 1) + compact_transition_bytes(&path)
    );
    assert_eq!(journal.retained_descriptors().count(), 1);
}

#[test]
fn terminal_accounting_matches_serialized_record_not_payload() {
    let directory = TemporaryDirectory::new("terminal");
    let path = directory.journal_path();
    let mut journal = filesystem_store(10_000, &path);
    let handle = journal.reserve(identity(), b"invoke-1".to_vec()).unwrap();

    journal
        .finalize_rejected(handle, b"denied".to_vec())
        .unwrap();

    let entry_bytes = compact_record_size(&path, "entries", 1);
    let transition_bytes = compact_transition_bytes(&path);
    assert_eq!(journal.active_reserved_bytes(), 0);
    assert_eq!(journal.retained_bytes(), entry_bytes + transition_bytes);
}

/// Finalize one small record, then hold a large reservation. Returns the bytes
/// the finalized record retains and the held reservation's charge.
fn finalized_record_then_held_reservation<S: cerebellum_core::journal::JournalStorage>(
    journal: &mut JournalBinding<AccountingCodec, S>,
) -> (u64, u64) {
    let handle = journal.reserve(identity(), b"invoke-1".to_vec()).unwrap();
    journal
        .finalize_rejected(handle, b"denied".to_vec())
        .unwrap();
    let finalized = journal.retained_bytes();
    journal.reserve(identity(), vec![0; 2_000]).unwrap();
    (finalized, journal.active_reserved_bytes())
}

/// A reservation that could not fit even with every finalized record evicted
/// is refused without evicting any of them: a refused action must not erase
/// retained history.
#[test]
fn an_impossible_reservation_keeps_retained_history() {
    let (finalized, held) = finalized_record_then_held_reservation(&mut store(1_000_000));
    assert!(
        held > finalized,
        "the scenario needs a held charge above the finalized record"
    );
    let directory = TemporaryDirectory::new("impossible");
    let path = directory.journal_path();
    let budget = finalized + held;
    let mut journal = filesystem_store(budget, &path);
    assert_eq!(
        finalized_record_then_held_reservation(&mut journal),
        (finalized, held)
    );
    // Another reservation of the held one's size needs 2 * held > budget even
    // with the finalized record gone.
    assert_eq!(
        journal.reserve(identity(), vec![0; 2_000]),
        Err(JournalError::ReservationFailed)
    );
    assert!(journal.read_obligation_audit(1).is_ok());
    drop(journal);
    let reopened = filesystem_store(budget, &path);
    assert!(reopened.read_obligation_audit(1).is_ok());
    assert_eq!(reopened.retained_bytes(), finalized + held);
}
