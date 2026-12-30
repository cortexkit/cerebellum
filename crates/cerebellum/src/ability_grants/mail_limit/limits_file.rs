//! Encoding and reading applied decisions. The checksum detects damage; it
//! never makes a stored false authoritative.

#[cfg(test)]
use std::path::Path;
use std::{io, num::NonZeroU64};

#[cfg(test)]
use cerebellum_core::format_floor::{
    module_directory, read_mail_restrictions_file, MAIL_RESTRICTIONS_TREE,
};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

pub(crate) use cerebellum_core::format_floor::MAIL_RESTRICTION_FORMAT as FORMAT;

#[cfg(test)]
mod tests;

pub(super) const FILE: &str = "limits.json";

/// A row of data, not proof that the registry or disk is current.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    pub(crate) agent_id: String,
    #[serde(serialize_with = "write_revision", deserialize_with = "read_revision")]
    pub(crate) restriction_revision: NonZeroU64,
    pub(crate) restricted: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FileState {
    Absent,
    Damaged,
    Newer,
    Valid(Vec<Decision>),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u64,
    decisions: Vec<Decision>,
    sha256: String,
}

#[derive(Serialize)]
struct Payload<'a> {
    version: u64,
    decisions: &'a [Decision],
}

fn write_revision<S: Serializer>(revision: &NonZeroU64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(revision)
}

fn read_revision<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NonZeroU64, D::Error> {
    let text = String::deserialize(deserializer)?;
    if !matches!(text.as_bytes().first(), Some(b'1'..=b'9'))
        || !text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(de::Error::custom(
            "a revision must be positive canonical decimal text",
        ));
    }
    text.parse().map_err(de::Error::custom)
}

fn ordered(decisions: &[Decision]) -> bool {
    decisions
        .first()
        .is_none_or(|first| !first.agent_id.is_empty())
        && decisions
            .windows(2)
            .all(|pair| pair[0].agent_id < pair[1].agent_id)
}

fn checksum(decisions: &[Decision]) -> String {
    let canonical = serde_json::to_vec(&Payload {
        version: FORMAT.version,
        decisions,
    })
    .expect("the Mail limits payload is serializable");
    format!("{:x}", Sha256::digest(canonical))
}

pub(super) fn encode(decisions: Vec<Decision>) -> io::Result<Vec<u8>> {
    if !ordered(&decisions) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unordered Mail limits",
        ));
    }
    Ok(serde_json::to_vec(&Document {
        version: FORMAT.version,
        sha256: checksum(&decisions),
        decisions,
    })?)
}

pub(super) fn decode(bytes: &[u8]) -> FileState {
    if bytes.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{')
        || cerebellum_ability::app_command::raw::unique_all_levels(bytes).is_err()
    {
        return FileState::Damaged;
    }
    // Keep the number's spelling for version detection. A positive integer
    // beyond u64 still belongs to a newer writer, not to the current schema.
    #[derive(Deserialize)]
    struct Version<'a> {
        #[serde(borrow)]
        version: &'a serde_json::value::RawValue,
    }
    let Ok(version) = serde_json::from_slice::<Version<'_>>(bytes) else {
        return FileState::Damaged;
    };
    let version = version.version.get();
    if !matches!(version.as_bytes().first(), Some(b'1'..=b'9'))
        || !version.bytes().all(|byte| byte.is_ascii_digit())
    {
        return FileState::Damaged;
    }
    if version.parse::<u64>().map_or(true, |v| v > FORMAT.version) {
        return FileState::Newer;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return FileState::Damaged;
    };
    if !value
        .get("decisions")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|rows| rows.iter().all(serde_json::Value::is_object))
    {
        return FileState::Damaged;
    }
    let Ok(document) = serde_json::from_value::<Document>(value) else {
        return FileState::Damaged;
    };
    if document.version != FORMAT.version
        || !ordered(&document.decisions)
        || document.sha256 != checksum(&document.decisions)
    {
        return FileState::Damaged;
    }
    FileState::Valid(document.decisions)
}

#[cfg(test)]
pub(super) fn read(data_home: &Path) -> FileState {
    let path = module_directory(data_home)
        .join(MAIL_RESTRICTIONS_TREE)
        .join(FILE);
    match read_mail_restrictions_file(&path) {
        Ok(None) => FileState::Absent,
        Ok(Some(bytes)) => decode(&bytes),
        Err(_) => FileState::Damaged,
    }
}
