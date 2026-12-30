//! Shared, host-independent contracts for personal-data abilities.
//!
//! Source adapters supply data; this crate owns the wire shapes, validation,
//! ordering and caps. It never opens a store or chooses permissions.

pub mod address;
pub mod app_command;
pub mod canonical;
pub mod caps;
pub mod changes;
pub mod contacts;
pub mod cursor;
pub mod emlx;
pub mod events;
pub mod filter;
pub mod helper_server;
mod html_text;
pub mod ical;
pub mod ids;
pub mod items;
pub mod label;
pub mod mail_address;
pub mod mail_reply;
pub mod mailboxes;
pub mod mime;
pub mod notes;
pub mod order;
pub mod package;
pub mod page;
pub mod permission_sentence;
#[cfg(organizer_changes_reviewed)]
pub mod pim_revision;
pub mod recurrence;
pub mod schema;
pub mod scope;
pub mod time;
pub mod tokens;
pub mod typedstream;
pub mod vcard;

pub use items::{Item, ItemKind};
pub use schema::{validate_args, CheckedSchema, SchemaValidationError, ValidatedArgs};
pub use scope::{validate_scope, BoundScope};
pub use tokens::{Operation, Platform, Token, TOKENS};

/// A local validation failure, deliberately containing no supplied values.
/// The caller maps it to the refusal for the phase in which it occurred.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidationError {
    pub field: String,
    pub problem: &'static str,
}

impl ValidationError {
    pub(crate) fn new(field: impl Into<String>, problem: &'static str) -> Self {
        Self {
            field: field.into(),
            problem,
        }
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.problem)
    }
}

impl std::error::Error for ValidationError {}
