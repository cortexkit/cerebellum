//! Watch and route inputs for the private Apple Mail restrictions reader.

pub const RESTRICTIONS: &str = "mail.restrictions";
pub const ACCESS: &str = "mail.access";
pub const ACK: &str = "mail.restriction_ack";

mod reader;
#[cfg(all(test, not(mail_source_reviewed)))]
pub(crate) use reader::delivery_store;
pub mod watch;
pub mod wire;
#[cfg(any(test, ability_fixtures))]
pub(crate) use reader::for_tests;

#[cfg(any(test, ability_fixtures))]
pub(crate) use reader::for_tests::SourceRegistry;
pub use reader::start;
#[cfg(all(not(test), feature = "desk-probe", mail_source_reviewed))]
pub use reader::start_attended;
#[cfg(any(test, ability_fixtures, mail_source_reviewed))]
pub use reader::{AssignmentUpdates, Task};
