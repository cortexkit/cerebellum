//! Raw macOS store access. Construct and use the store handles on
//! the helper's store worker; only owned Rust readings leave that thread.
//! The caller owns authorization, scope, and time/record interpretation.

#[cfg(feature = "ability-fda")]
mod fda;
#[cfg(feature = "ability-fda")]
pub use fda::{
    initialize_fda_sqlite, SqliteError, SqliteErrorCode, SqlitePreflight, SqlitePreflightError,
    SqliteReader, SqliteResult, SqliteRow, SqliteValue, StoreDirectory,
};
#[cfg(all(feature = "ability-fda", any(test, feature = "test-support")))]
pub use fda::{ShmBarrier, SqliteOpenResult, SqliteOpenTest, SqliteVnodeOpen};

#[cfg(feature = "ability-pim")]
mod contacts;
#[cfg(feature = "ability-pim")]
mod event_kit;

#[cfg(all(feature = "organizer-readings", organizer_changes_reviewed))]
pub use contacts::{
    ContactDetails, ContactItem, ContactNameDetails, MembershipPlace, PostalAddressReading,
};
#[cfg(feature = "ability-pim")]
pub use contacts::{ContactReading, ContactsStore, ContainerReading, GroupReading, LabeledValue};
#[cfg(feature = "ability-pim")]
pub use event_kit::{
    event_date_bounds, CalendarReading, DueDateComponents, EventCalendar, EventReading, EventStore,
    ReminderList, ReminderReading,
};
#[cfg(all(feature = "organizer-readings", organizer_changes_reviewed))]
pub use event_kit::{
    AlertReading, CalendarDetails, EventDetails, EventOccurrence, ParticipantReading,
    ReminderDetails, ReminderItem, StructuredLocationReading,
};

#[cfg(all(feature = "organizer-changes", organizer_changes_reviewed))]
pub use contacts::{ContactGroup, ContactWrite};
#[cfg(all(feature = "organizer-changes", organizer_changes_reviewed))]
pub use event_kit::{EventSpanWrite, EventWrite, ReminderWrite};

#[cfg(feature = "ability-pim")]
use std::sync::mpsc;

#[cfg(feature = "ability-pim")]
use block2::RcBlock;
#[cfg(feature = "ability-pim")]
use objc2::{rc::autoreleasepool, runtime::Bool};
#[cfg(feature = "ability-pim")]
use objc2_foundation::NSError;

/// The domain and code returned by a framework, without an interpretation.
#[derive(Debug, PartialEq, Eq)]
#[cfg(feature = "ability-pim")]
pub struct FrameworkError {
    pub domain: String,
    pub code: isize,
}

#[cfg(feature = "ability-pim")]
impl FrameworkError {
    fn read(error: &NSError) -> Self {
        Self {
            domain: error.domain().to_string(),
            code: error.code(),
        }
    }
}

/// Why a save returned without success.
#[derive(Debug, PartialEq, Eq)]
#[cfg(all(feature = "organizer-changes", organizer_changes_reviewed))]
pub enum SaveError {
    /// A value could not be built, so the framework save was never called.
    NotStarted,
    /// The framework save was called and reported this error.
    Reported(FrameworkError),
}

#[derive(Debug, PartialEq, Eq)]
#[cfg(feature = "ability-pim")]
pub struct AccessCompletion {
    /// The BOOL from the completion callback, not a fresh authorization status.
    pub access: bool,
    pub error: Option<FrameworkError>,
}

#[derive(Debug, PartialEq, Eq)]
#[cfg(feature = "ability-pim")]
pub enum AccessRequestError {
    SelectorUnavailable,
    CompletionDropped,
}

#[cfg(feature = "ability-pim")]
type AccessBlock = RcBlock<dyn Fn(Bool, *mut NSError)>;

#[cfg(feature = "ability-pim")]
fn wait_for_access_request(
    invoke: impl FnOnce(&AccessBlock),
) -> Result<AccessCompletion, AccessRequestError> {
    let (sender, receiver) = mpsc::channel();
    autoreleasepool(|_| {
        let block = RcBlock::new(move |access: Bool, error: *mut NSError| {
            autoreleasepool(|_| {
                // SAFETY: the completion supplies nil or a live NSError for
                // this invocation. Only the copied domain and code escape it.
                let error = unsafe { error.as_ref() }.map(FrameworkError::read);
                let _ = sender.send(AccessCompletion {
                    access: access.as_bool(),
                    error,
                });
            });
        });
        invoke(&block);
    });
    receiver
        .recv()
        .map_err(|_| AccessRequestError::CompletionDropped)
}

#[cfg(all(test, feature = "ability-pim"))]
mod tests {
    use super::*;

    #[test]
    fn status_reads_do_not_need_a_store_or_a_prompt() {
        // Read system authorization status without opening or querying a store.
        assert!(matches!(EventStore::event_authorization_status(), 0..=4));
        assert!(matches!(EventStore::reminder_authorization_status(), 0..=4));
        assert!(matches!(ContactsStore::authorization_status(), 0..=4));
    }

    #[test]
    fn a_dropped_completion_block_does_not_report_access() {
        assert_eq!(
            wait_for_access_request(|_| {}),
            Err(AccessRequestError::CompletionDropped)
        );
    }
}
