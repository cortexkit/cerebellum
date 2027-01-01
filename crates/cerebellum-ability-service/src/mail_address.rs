//! The checked Apple Mail reader and its dedicated blocking worker.

#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
mod apple;
#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
mod assigned;
#[cfg(any(test, ability_fixtures, mail_source_reviewed))]
mod assigned_fields;
#[cfg(any(test, ability_fixtures, mail_source_reviewed))]
mod assigned_notice;
#[cfg(any(test, ability_fixtures, mail_source_reviewed))]
mod assigned_rules;
#[cfg(any(test, ability_fixtures, mail_source_reviewed))]
pub mod assigned_tool;
#[cfg(any(
    mail_source_reviewed,
    mail_command_worker,
    all(any(test, ability_fixtures), mail_reviewed),
    all(target_os = "macos", notes_reviewed)
))]
pub mod automation;
#[cfg(any(test, ability_fixtures))]
pub(crate) mod for_tests;
// `ck doctor` checks the saved progress in every build that has a doctor.
#[cfg(any(
    test,
    ability_fixtures,
    unix,
    all(windows, windows_agent_browser_reviewed)
))]
mod batches;
#[cfg(any(
    test,
    ability_fixtures,
    unix,
    all(windows, windows_agent_browser_reviewed)
))]
mod progress_check;
#[cfg(any(
    test,
    ability_fixtures,
    unix,
    all(windows, windows_agent_browser_reviewed)
))]
#[path = "mail_address/source/progress/directory.rs"]
mod progress_directory;
#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
pub use progress_check::{inspect_progress, ProgressDiagnosis};
#[cfg(any(all(feature = "desk-probe", target_os = "macos"), test))]
pub mod desk;
#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
mod page;
#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    notes_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
pub mod pause;
#[cfg(all(target_os = "macos", notes_reviewed))]
pub mod permission;
#[cfg(any(test, ability_fixtures, mail_source_reviewed))]
pub mod source;
#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
mod worker;

#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
use std::time::Instant;
#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
pub use worker::MailWorker;

pub const ASSIGNED_READ: &str = "mail.read/v1";

/// Last UTC millisecond that both the notice reader and the message reader accept.
#[cfg(any(
    test,
    ability_fixtures,
    unix,
    all(windows, windows_agent_browser_reviewed)
))]
const LAST_MAIL_MS: u64 = 253_402_300_799_999;
/// Mail needs about 2.5 seconds for the facts of this many mails.
#[cfg(any(
    test,
    ability_fixtures,
    unix,
    all(windows, windows_agent_browser_reviewed)
))]
pub(crate) const PAGE_SIZE: usize = 25;
/// In practice a call mostly runs out of time first.
#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
pub(crate) const SCAN_LIMIT: usize = 1_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(target_os = "macos", any(notes_reviewed, feature = "desk-probe"))
))]
pub enum State {
    Ready,
    NotRunning,
    Refused,
    NotAskedYet,
    #[cfg(mail_source_reviewed)]
    Asking,
    Unknown,
}

/// A whole question failed. A missing or unreadable item isn't a source error.
/// No error can carry text supplied by Mail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
pub enum SourceError {
    NotRunning,
    Deadline,
    Restarted,
    /// Mail answers no program any more until it is restarted.
    RestartNeeded,
    Internal,
}

/// The blocking questions the worker can ask. None may launch Mail or
/// change read state, flags, selection, windows, or sync. Respect the deadline
/// across the entire question, including when it spans several accounts.
#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
pub(crate) trait MailSource: Send + 'static {
    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    fn assigned_read(
        &mut self,
        _query: source::tool::Question,
        _deadline: Instant,
    ) -> assigned::Result<source::tool::Reading> {
        Err(assigned::Failure::Inventory)
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    fn source_piece(
        &mut self,
        _query: source::checks::Question,
        _deadline: Instant,
    ) -> assigned::Result<source::checks::Piece> {
        Err(assigned::Failure::Inventory)
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    fn source_reread(
        &mut self,
        _query: source::checks::Reread,
        _deadline: Instant,
    ) -> assigned::Result<Vec<batches::Item>> {
        Err(assigned::Failure::Inventory)
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    fn source_inventory(
        &mut self,
        _open: source::checks::Gate,
        _deadline: Instant,
    ) -> assigned::Result<assigned::accounts::Inventory> {
        Err(assigned::Failure::Inventory)
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_picker(
        &mut self,
        loopback: assigned::accounts::Loopback,
        deadline: Instant,
    ) -> assigned::Result<assigned::accounts::Inventory>;

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_page(
        &mut self,
        scan: assigned::scan::Scan,
        loopback: assigned::accounts::Loopback,
        deadline: Instant,
    ) -> assigned::Result<assigned::scan::ScanPage>;

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_open(
        &mut self,
        open: assigned::open::Open,
        loopback: assigned::accounts::Loopback,
        deadline: Instant,
    ) -> assigned::open::OpenResult;

    #[cfg(test)]
    fn assigned_check(
        &mut self,
        check: assigned::Check,
        deadline: Instant,
    ) -> assigned::Result<usize>;

    /// Forgets everything it knows about Mail. Called after a question panicked,
    /// because that can have left anything half done.
    fn start_anew(&mut self);
}
