//! Encode opaque launch payloads for the durable journal.

use serde::{Deserialize, Serialize};

/// Exact bytes and accounting returned by a plane-owned journal codec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EncodedJournalState {
    #[serde(with = "crate::serde_base64::bytes")]
    pub durable_bytes: Vec<u8>,
    pub accounted_serialized_size: u64,
    pub codec_version: String,
}

/// A codec failure. The lifecycle never exposes codec implementation details.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalCodecError {
    Failed,
    DescriptorRefused,
    InvalidAccounting,
    VersionUnavailable,
}

/// The codec supplies the exact bytes and charge for a payload.
/// The binding rejects results that differ between two calls.
pub trait PlaneJournalCodec {
    fn encode(&self, bytes: &[u8]) -> Result<EncodedJournalState, JournalCodecError>;

    /// A format the binding must floor before writing encoded payloads.
    fn entry_format(&self) -> Option<crate::format_floor::DurableFormat>;
}
