//! Bounded, digest-verified blob reads from the catalog.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{future::Future, pin::Pin, time::Duration};
use subc_protocol::ErrorBody;
use tokio::time::{timeout_at, Instant};

const CHUNK_BYTES: usize = 1_048_576;
pub(super) const MAX_BYTES: u64 = 10_485_760;
pub(crate) const CHECK_READ_BUDGET: Duration = Duration::from_secs(19);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CallError {
    Refused(String, Option<Value>),
    Transport,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    Mismatch,
    TooLarge,
    Call(CallError),
    Deadline,
}

pub(crate) type CatalogReadReply<'a> =
    Pin<Box<dyn Future<Output = Result<Value, CallError>> + Send + 'a>>;

pub(crate) trait CatalogReadRoute: Send {
    /// Send a call to Entorhinal and return the unwrapped RPC result.
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_>;
}

pub(crate) type OpenedRoute<'a> =
    Pin<Box<dyn Future<Output = Result<Box<dyn CatalogReadRoute>, CallError>> + Send + 'a>>;

pub(crate) trait CatalogOpener: Send + Sync {
    fn open(&self) -> OpenedRoute<'_>;
}

pub(super) async fn open_route(
    opener: Option<&dyn CatalogOpener>,
    deadline: Instant,
) -> Result<Box<dyn CatalogReadRoute>, ErrorBody> {
    remaining(deadline)?;
    timeout_at(deadline, opener.ok_or_else(unavailable)?.open())
        .await
        .map_err(|_| deadline_exceeded())?
        .map_err(|_| unavailable())
}

pub(super) fn remaining(deadline: Instant) -> Result<(), ErrorBody> {
    if Instant::now() >= deadline {
        return Err(deadline_exceeded());
    }
    Ok(())
}

pub(super) fn unavailable() -> ErrorBody {
    ErrorBody::new(
        "unavailable",
        "could not read the ability package from Entorhinal",
    )
}

pub(super) fn deadline_exceeded() -> ErrorBody {
    ErrorBody::new(
        "action_deadline_exceeded",
        "catalog consumer deadline exceeded",
    )
}

/// A check shares one reader and absolute deadline across all of its packages.
pub(crate) struct CatalogReader<'a> {
    route: &'a mut dyn CatalogReadRoute,
    deadline: Instant,
}

impl<'a> CatalogReader<'a> {
    pub(crate) fn new(route: &'a mut dyn CatalogReadRoute, deadline: Instant) -> Self {
        Self { route, deadline }
    }

    pub(crate) async fn read_blob(&mut self, sha256: &str) -> Result<Vec<u8>, ReadError> {
        self.read_blob_with_limit(sha256, MAX_BYTES).await
    }

    pub(super) async fn read_blob_with_limit(
        &mut self,
        sha256: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ReadError> {
        self.check_deadline()?;
        let max_bytes = max_bytes.min(MAX_BYTES);
        let chunk_bytes = (CHUNK_BYTES as u64).min(max_bytes);
        let mut bytes = Vec::new();
        let mut first_total = None;
        loop {
            self.check_deadline()?;
            let offset = bytes.len() as u64;
            let params = json!({"sha256": sha256, "offset": offset, "length": chunk_bytes});
            let reply = timeout_at(self.deadline, self.route.call("catalog.read_blob", params))
                .await
                .map_err(|_| ReadError::Deadline)?;
            self.check_deadline()?;
            let reply = reply.map_err(|error| match &error {
                CallError::Refused(code, _) if code == "blob_corrupt" => ReadError::Mismatch,
                _ => ReadError::Call(error),
            })?;

            let total = reply["total"].as_u64().ok_or(ReadError::Mismatch)?;
            if reply["offset"].as_u64() != Some(offset) {
                return Err(ReadError::Mismatch);
            }
            if let Some(first) = first_total {
                if total != first {
                    return Err(ReadError::Mismatch);
                }
            } else {
                if total > max_bytes {
                    return Err(ReadError::TooLarge);
                }
                first_total = Some(total);
            }

            let remaining = total.checked_sub(offset).ok_or(ReadError::Mismatch)?;
            let limit = remaining.min(chunk_bytes) as usize;
            let encoded = reply["bytes"].as_str().ok_or(ReadError::Mismatch)?;
            let chunk = decode_chunk(encoded, limit).map_err(|_| ReadError::Mismatch)?;
            if chunk.is_empty() && remaining != 0 {
                return Err(ReadError::Mismatch);
            }
            self.check_deadline()?;
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 == total {
                break;
            }
        }

        let matches = format!("{:x}", Sha256::digest(&bytes)) == sha256;
        self.check_deadline()?;
        if !matches {
            return Err(ReadError::Mismatch);
        }
        Ok(bytes)
    }

    fn check_deadline(&self) -> Result<(), ReadError> {
        if Instant::now() >= self.deadline {
            return Err(ReadError::Deadline);
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ChunkError {
    EncodedOverrun,
    InvalidBase64,
    DecodedOverrun,
}

fn decode_chunk(encoded: &str, limit: usize) -> Result<Vec<u8>, ChunkError> {
    let encoded_limit = limit
        .checked_add(2)
        .and_then(|rounded| (rounded / 3).checked_mul(4))
        .ok_or(ChunkError::EncodedOverrun)?;
    if encoded.len() > encoded_limit {
        return Err(ChunkError::EncodedOverrun);
    }
    // STANDARD requires canonical padding and rejects nonzero unused bits.
    let chunk = STANDARD
        .decode(encoded)
        .map_err(|_| ChunkError::InvalidBase64)?;
    if chunk.len() > limit {
        return Err(ChunkError::DecodedOverrun);
    }
    Ok(chunk)
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
