//! Budgets for talking to Connected Devices and persisting permission changes.

pub const EXCLUSION_COMMAND_MS: u64 = 10_000;

// One store operation reserves a write, possible compaction, and sync_all.
pub const RECORD_WRITE_MS: u64 = 2_000;
pub const RECORD_COMPACT_MS: u64 = 2_000;
pub const RECORD_SYNC_MS: u64 = 2_000;
pub const STORE_MS: u64 = RECORD_WRITE_MS + RECORD_COMPACT_MS + RECORD_SYNC_MS;
/// Admission includes waiting for a record worker and its begin write under one deadline.
pub const CALL_RECORD_BEGIN_MS: u64 = RECORD_WRITE_MS + RECORD_COMPACT_MS + RECORD_SYNC_MS;
/// One call to Connected Devices about the permissions that computers share.
pub const SHARED_CALL_MS: u64 = 5_000;
/// The question to Approvals whether a tap may give such a permission. A delivery waits
/// for it, and it comes again when there was no answer.
pub const SHARED_TAP_SETTING_MS: u64 = 1_000;
/// Asking Connected Devices which computers a new permission is for, before showing the card.
pub const SHARED_COMPUTERS_MS: u64 = 2_000;
/// Saving a change to those permissions. The first change after a start also asks
/// macOS up to three times whether the folder that records shared permissions is kept
/// out of backups. Later changes ask again while the folder is not excluded.
pub const SHARED_STORE_MS: u64 = STORE_MS + 3 * EXCLUSION_COMMAND_MS;
