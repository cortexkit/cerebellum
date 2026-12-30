//! Controls and diagnostics for validating a served result against its schema.

use cerebellum_computer::platform::vocabulary::CapabilityResultValidationError;

pub use cerebellum_core::runtime::result_schema::ResultSchemaEnforcement;

/// One distinct result-schema violation observed at the serving boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultSchemaFinding {
    pub error: CapabilityResultValidationError,
    pub occurrences: u64,
}
