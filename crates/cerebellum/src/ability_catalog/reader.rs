//! Bounded, verified reads of blobs and inventory members from the catalog.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{future::Future, pin::Pin, time::Duration};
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
        self.read(
            "catalog.read_blob",
            json!({"sha256": sha256}),
            sha256,
            None,
            max_bytes,
        )
        .await
    }

    pub(crate) async fn read_member(
        &mut self,
        archive_sha256: &str,
        path: &str,
        bytes: u64,
        sha256: &str,
    ) -> Result<Vec<u8>, ReadError> {
        self.read(
            "catalog.read_member",
            json!({"archive_sha256": archive_sha256, "path": path}),
            sha256,
            Some(bytes),
            MAX_BYTES,
        )
        .await
    }

    async fn read(
        &mut self,
        method: &'static str,
        mut params: Value,
        sha256: &str,
        expected_size: Option<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ReadError> {
        self.check_deadline()?;
        let max_bytes = max_bytes.min(MAX_BYTES);
        let bound = expected_size.unwrap_or(max_bytes).min(max_bytes);
        if expected_size.is_some_and(|size| size > max_bytes) {
            return Err(ReadError::TooLarge);
        }
        let chunk_bytes = (CHUNK_BYTES as u64).min(max_bytes);
        params["length"] = json!(chunk_bytes);
        let mut bytes = Vec::new();
        let mut first_total = None;
        loop {
            self.check_deadline()?;
            let offset = bytes.len() as u64;
            params["offset"] = json!(offset);
            let reply = timeout_at(self.deadline, self.route.call(method, params.clone()))
                .await
                .map_err(|_| ReadError::Deadline)?;
            self.check_deadline()?;
            let reply = reply.map_err(|error| match &error {
                CallError::Refused(code, _)
                    if code == "blob_corrupt"
                        || (expected_size.is_some() && code == "member_not_found") =>
                {
                    ReadError::Mismatch
                }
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
                if total > bound {
                    return Err(ReadError::Mismatch);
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

        let size = bytes.len() as u64;
        let matches = expected_size.is_none_or(|expected| size == expected)
            && format!("{:x}", Sha256::digest(&bytes)) == sha256;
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
