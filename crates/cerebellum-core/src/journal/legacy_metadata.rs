//! Serialized metadata still accepted by the audit-journal reader.
//!
//! Launches write null severity fields. The typed shapes let the reader
//! validate earlier records and preserve their metadata on the next save.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EffectClass {
    Read,
    Mutate,
    Authorize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum IsolationClass {
    ResourceScoped,
    OwnerScoped,
    Uncontained,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ObservabilityClass {
    HumanObserved,
    HumanUnobserved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SeverityInputs {
    effect_class: EffectClass,
    isolation_class: IsolationClass,
    observability_class: ObservabilityClass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SeverityRecord {
    tier: u8,
    credential: bool,
    financial: bool,
}
