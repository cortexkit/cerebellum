//! Controls and diagnostics for validating a served result against its schema.

use std::fmt;

mod compiled;

pub use compiled::{validate_runtime_result_schema, CompiledResultSchema, ResultSchemaDialect};

/// What the serving boundary does after detecting a result-schema violation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResultSchemaEnforcement {
    /// Record the violation and preserve the reply while differences between
    /// the frozen result schemas and current serving behavior are identified and
    /// resolved.
    #[default]
    DetectOnly,
    /// Record the violation and withhold the reply. Enable this fail-closed mode
    /// only after all differences between the frozen result schemas and current
    /// serving behavior have been identified and resolved.
    Withhold,
}

/// Why a capability result could not be certified against its frozen schema.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum CapabilityResultValidationError {
    /// The capability id is absent from the frozen vocabulary.
    UnknownCapability(String),
    /// The embedded result-schema table cannot be interpreted safely.
    MalformedArtifact(String),
    /// The reply itself violates the named capability's result schema.
    ReplyViolations {
        capability_id: String,
        violations: Vec<CapabilityResultViolation>,
    },
}

impl fmt::Display for CapabilityResultValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}
impl std::error::Error for CapabilityResultValidationError {}

/// The precise result-schema rule a reply violated.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum CapabilityResultViolation {
    ExpectedType { path: String, expected: String },
    MissingRequiredProperty { path: String, property: String },
    UndeclaredProperty { path: String },
    EnumMismatch { path: String },
    AnyOfMismatch { path: String },
}

/// One distinct result-schema violation observed at the serving boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultSchemaFinding {
    pub error: CapabilityResultValidationError,
    pub occurrences: u64,
}
