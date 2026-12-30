//! Watch and route inputs for the private Apple Mail restrictions reader.

pub(crate) const RESTRICTIONS: &str = "mail.restrictions";
pub(crate) const ACCESS: &str = "mail.access";
pub(crate) const ACK: &str = "mail.restriction_ack";

mod reader;
pub(crate) mod watch;
pub(crate) mod wire;

#[allow(
    unused_imports,
    reason = "the module startup will start the Mail reader"
)]
pub(crate) use reader::run;
