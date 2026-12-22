//! Canonical digest envelope shared by organizer reads and change inspection.

use crate::Token;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub(crate) const WIRE_BYTES: usize = ",\"revision\":\"\"".len() + 64;

/// Hash native content before applying reply size limits. Places are in a stable
/// order; field values must use fixed positions and sort unordered collections.
pub fn digest(
    ability: Token,
    id: &str,
    places: &BTreeSet<String>,
    modified: Option<f64>,
    fields: Value,
) -> String {
    let envelope = json!([
        "cerebellum-organizer-item-revision/v1",
        ability.as_str(),
        id,
        places,
        modified.map(f64::to_bits),
        fields
    ]);
    format!("{:x}", Sha256::digest(envelope.to_string().as_bytes()))
}
