//! Raw EventKit and Contacts access. Construct and use the store handles on
//! the helper's store worker; only owned Rust readings leave that thread.
//! The caller owns authorization, scope, and time/record interpretation.

mod contacts;
mod event_kit;

pub use contacts::{ContactReading, ContactsStore, ContainerReading, GroupReading, LabeledValue};
pub use event_kit::{
    event_date_bounds, CalendarReading, DueDateComponents, EventCalendar, EventReading, EventStore,
    ReminderList, ReminderReading,
};

use std::sync::mpsc;

use block2::RcBlock;
use objc2::{rc::autoreleasepool, runtime::Bool};
use objc2_foundation::NSError;

/// The domain and code returned by a framework, without an interpretation.
#[derive(Debug, PartialEq, Eq)]
pub struct FrameworkError {
    pub domain: String,
    pub code: isize,
}

impl FrameworkError {
    fn read(error: &NSError) -> Self {
        Self {
            domain: error.domain().to_string(),
            code: error.code(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct AccessCompletion {
    /// The BOOL from the completion callback, not a fresh authorization status.
    pub access: bool,
    pub error: Option<FrameworkError>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AccessRequestError {
    SelectorUnavailable,
    CompletionDropped,
}

type AccessBlock = RcBlock<dyn Fn(Bool, *mut NSError)>;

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

#[cfg(test)]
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
