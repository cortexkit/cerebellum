use serde::{Deserialize, Serialize};

/// Closed reason codes for browser replies without native error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FailureCode {
    #[serde(rename = "profile_storage_unavailable")]
    ProfileStorageUnavailable,
    #[serde(rename = "result_serialization_limit")]
    ResultSerializationLimit,
    #[serde(rename = "connector_failure")]
    ConnectorFailure,
    #[serde(rename = "cdp_failure")]
    CdpFailure,
    #[serde(rename = "internal_failure")]
    InternalFailure,
}

impl FailureCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProfileStorageUnavailable => "profile_storage_unavailable",
            Self::ResultSerializationLimit => "result_serialization_limit",
            Self::ConnectorFailure => "connector_failure",
            Self::CdpFailure => "cdp_failure",
            Self::InternalFailure => "internal_failure",
        }
    }
}
