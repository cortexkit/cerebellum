//! One thread for Notes, shared by reads and the folder picker.

#[cfg(all(target_os = "macos", any(notes_reviewed, feature = "desk-probe")))]
#[doc(hidden)]
pub mod desk;
#[cfg(notes_reviewed)]
mod native;
#[cfg(notes_reviewed)]
pub(crate) mod question;
#[cfg(any(notes_reviewed, test))]
mod read;
#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
pub mod turns;
#[cfg(any(notes_reviewed, test))]
mod worker;

#[cfg(all(notes_reviewed, organizer_changes_reviewed, feature = "desk-probe"))]
pub(crate) use native::change_for_probe;
#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
pub(crate) use native::change_turns;
#[cfg(all(notes_reviewed, feature = "desk-probe"))]
pub use native::{choices_for_probe, read_for_probe};
#[cfg(notes_reviewed)]
pub(crate) use native::{question_state, source};
