//! The store types of EventKit and Contacts, and the only place that names
//! them. Everything else in this library takes them from here.
//!
//! The `test-support` feature replaces all of them with in-memory types that
//! have the same names and methods. The real ones are then no part of this
//! library, so nothing in it can open a real store, change one or ask macOS for
//! a permission. No other code depends on the feature.

#[cfg(not(feature = "test-support"))]
use cerebellum_macos::ability_store as stores;

#[cfg(feature = "test-support")]
use crate::synthetic as stores;

#[cfg(organizer_changes_reviewed)]
pub(crate) use stores::{ContactItem, EventCalendar, EventOccurrence, ReminderItem, ReminderList};
pub(crate) use stores::{ContactsStore, EventStore};
