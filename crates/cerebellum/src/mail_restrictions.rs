//! Watch and route inputs for the private Apple Mail restrictions reader.

pub(crate) const RESTRICTIONS: &str = "mail.restrictions";
pub(crate) const ACCESS: &str = "mail.access";
pub(crate) const ACK: &str = "mail.restriction_ack";

mod reader;
pub(crate) mod watch;
#[cfg(test)]
pub(crate) use reader::for_tests;
pub(crate) mod wire;

pub(crate) use reader::start;
#[cfg(all(not(test), feature = "desk-probe", mail_source_reviewed))]
pub(crate) use reader::start_attended;
#[cfg(test)]
pub(crate) use reader::SourceRegistry;
#[cfg(any(test, mail_source_reviewed))]
pub(crate) use reader::{AssignmentUpdates, Task};
