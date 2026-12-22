//! Inspect original tool request bytes without collapsing repeated JSON members.

use serde_json::Value;

use crate::package::{
    scan::{self, Mode, Segment::Key},
    PackageReason,
};

use super::{DraftError, DraftReason};

/// Return every top-level `name` value in wire order, including repeated names.
pub fn top_level_names(bytes: &[u8]) -> Result<Vec<Value>, DraftError> {
    let mut spans = Vec::new();
    scan::inspect(bytes, |path, span| {
        if matches!(path, [Key(name)] if name == "name") {
            spans.push(span);
        }
    })
    .map_err(refusal)?;
    spans
        .into_iter()
        .map(|span| {
            serde_json::from_slice(&bytes[span])
                .map_err(|_| refusal(PackageReason::ManifestNotJson))
        })
        .collect()
}

/// Refuse duplicate members at the request root, but allow nested duplicates.
pub fn unique_top_level(bytes: &[u8]) -> Result<(), DraftError> {
    unique(bytes, Mode::UniqueTopLevel)
}

/// Refuse duplicate members at any object level, including objects inside arrays.
pub fn unique_all_levels(bytes: &[u8]) -> Result<(), DraftError> {
    unique(bytes, Mode::UniqueMembers)
}

/// Borrow the original `arguments.input` JSON token, preserving internal whitespace
/// and escapes. Refuse an ambiguous `arguments` or `input` member.
pub fn input_span(bytes: &[u8]) -> Result<Option<&[u8]>, DraftError> {
    let mut arguments_seen = false;
    let mut input = None;
    let mut duplicate = false;
    scan::inspect(bytes, |path, span| match path {
        [Key(arguments)] if arguments == "arguments" => {
            duplicate |= arguments_seen;
            arguments_seen = true;
        }
        [Key(arguments), Key(member)] if arguments == "arguments" && member == "input" => {
            duplicate |= input.replace(span).is_some();
        }
        _ => {}
    })
    .map_err(refusal)?;
    if duplicate {
        return Err(refusal(PackageReason::DuplicateMember));
    }
    Ok(input.map(|span| &bytes[span]))
}

fn unique(bytes: &[u8], mode: Mode) -> Result<(), DraftError> {
    scan::check_with_path(bytes, mode).map_err(|(reason, _)| refusal(reason))
}

fn refusal(reason: PackageReason) -> DraftError {
    DraftError {
        field: String::new(),
        reason: match reason {
            PackageReason::DuplicateMember => DraftReason::DuplicateMember,
            _ => DraftReason::NotJson,
        },
    }
}

#[cfg(test)]
mod tests;
