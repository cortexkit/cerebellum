use serde_json::{Map, Value};

use super::{raw::unique_all_levels, CommandError, CommandReason::*};

const MAX_NAME_BYTES: usize = 1024;
const DEFAULT_JPEG_QUALITY: u8 = 80;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhotoshopFormat {
    Png,
    Jpeg { quality: u8 },
}

impl PhotoshopFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg { .. } => "jpeg",
        }
    }
}

/// Checked export input. A PNG has no quality option.
#[derive(Eq, PartialEq)]
pub struct PhotoshopExport {
    document: i32,
    format: PhotoshopFormat,
    name: Option<String>,
}

impl PhotoshopExport {
    pub fn document(&self) -> i32 {
        self.document
    }

    pub fn format(&self) -> PhotoshopFormat {
        self.format
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
}

fn object(raw: &[u8], allowed: &[&str]) -> Result<Map<String, Value>, CommandError> {
    // The scan refuses repeated keys before serde_json can collapse them.
    unique_all_levels(raw)?;
    let value = serde_json::from_slice(raw).map_err(|_| CommandError::new("", NotJson))?;
    let Value::Object(object) = value else {
        return Err(CommandError::new("", WrongType));
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        // An unknown key can contain private text just like a value can.
        return Err(CommandError::new("", MemberUnknown));
    }
    Ok(object)
}

pub(super) fn decode_documents(raw: &[u8]) -> Result<(), CommandError> {
    object(raw, &[]).map(drop)
}

pub(super) fn decode_export(raw: &[u8]) -> Result<PhotoshopExport, CommandError> {
    let mut object = object(raw, &["document", "format", "quality", "name"])?;
    let document = integer(object.get("document"), "/document", i32::MAX)?;
    let format = match object.get("format") {
        None => return Err(CommandError::new("/format", MemberMissing)),
        Some(Value::String(format)) => match format.as_str() {
            "png" => {
                if object.contains_key("quality") {
                    return Err(CommandError::new("/quality", ValueNotAllowed));
                }
                PhotoshopFormat::Png
            }
            "jpeg" => {
                let quality = match object.get("quality") {
                    Some(value) => integer(Some(value), "/quality", 100)? as u8,
                    None => DEFAULT_JPEG_QUALITY,
                };
                PhotoshopFormat::Jpeg { quality }
            }
            _ => return Err(CommandError::new("/format", ValueNotAllowed)),
        },
        Some(_) => return Err(CommandError::new("/format", WrongType)),
    };
    let name = object.remove("name").map(checked_name).transpose()?;
    Ok(PhotoshopExport {
        document,
        format,
        name,
    })
}

fn integer(value: Option<&Value>, field: &str, max: i32) -> Result<i32, CommandError> {
    let value = value.ok_or_else(|| CommandError::new(field, MemberMissing))?;
    if !value.is_i64() && !value.is_u64() {
        return Err(CommandError::new(field, WrongType));
    }
    value
        .as_i64()
        .and_then(|value| i32::try_from(value).ok())
        .filter(|value| (1..=max).contains(value))
        .ok_or_else(|| CommandError::new(field, NumberOutOfRange))
}

fn checked_name(value: Value) -> Result<String, CommandError> {
    let Value::String(name) = value else {
        return Err(CommandError::new("/name", WrongType));
    };
    if name.len() > MAX_NAME_BYTES {
        return Err(CommandError::new("/name", LengthOutOfRange));
    }
    let has_image_extension = name.rsplit_once('.').is_some_and(|(_, ext)| {
        ["png", "jpg", "jpeg"]
            .iter()
            .any(|image_ext| ext.eq_ignore_ascii_case(image_ext))
    });
    if name.contains(['/', '\\']) || matches!(name.as_str(), "." | "..") || has_image_extension {
        return Err(CommandError::new("/name", NameInvalid));
    }
    Ok(name)
}

#[cfg(test)]
mod tests;
