//! Watch and route inputs for the private Apple Mail restrictions reader.

pub(crate) const RESTRICTIONS: &str = "mail.restrictions";
pub(crate) const ACCESS: &str = "mail.access";
pub(crate) const ACK: &str = "mail.restriction_ack";

mod reader;
pub(crate) mod watch;
pub(crate) mod wire;

pub(crate) use reader::start;
