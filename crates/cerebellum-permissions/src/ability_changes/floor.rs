use std::path::Path;

use cerebellum_ability::package::parse_json_with_unique_members;
use cerebellum_core::format_floor::{self, FloorError, FORMAT_FLOOR_FORMAT};

use super::{read_bytes, FORMAT};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReadFloorError {
    Inaccessible,
    Invalid,
    Newer,
}

pub(super) fn read(path: &Path) -> Result<bool, ReadFloorError> {
    let Some(bytes) = read_bytes(path).map_err(|_| ReadFloorError::Inaccessible)? else {
        return Ok(false);
    };
    let floor = format_floor::decode_floors(path, &bytes).map_err(|error| match error {
        FloorError::NewerWriter { .. } => ReadFloorError::Newer,
        _ => ReadFloorError::Invalid,
    })?;
    if floor
        .iter()
        .any(|(name, version)| name != FORMAT.name || *version > FORMAT.version)
    {
        return Err(ReadFloorError::Newer);
    }
    // The general decoder accepts maps, including duplicate members. An
    // ambiguous floor must not let an image authorize changes or be lowered.
    parse_json_with_unique_members(&bytes).map_err(|_| ReadFloorError::Inaccessible)?;
    match floor.get(FORMAT.name) {
        Some(0) => Err(ReadFloorError::Invalid),
        Some(_) => Ok(true),
        None => Ok(false),
    }
}

pub(super) fn current_bytes() -> Vec<u8> {
    let document = serde_json::json!({
        "version": FORMAT_FLOOR_FORMAT.version,
        "floors": { (FORMAT.name): FORMAT.version },
    });
    document.to_string().into_bytes()
}
