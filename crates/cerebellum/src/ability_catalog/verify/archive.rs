//! Read uncompressed POSIX ustar without extracting anything to disk.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, str,
};

use super::{MANIFEST, MAX_FILES};

const BLOCK: usize = 512;
const NAME: usize = 100;
const PREFIX: usize = 155;
const TYPEFLAG: usize = 156;

#[derive(Debug)]
pub(in crate::ability_catalog) struct Error {
    pub(super) rule: &'static str,
    pub(super) offset: Option<usize>,
    pub(super) member: Option<String>,
    pub(super) typeflag: Option<char>,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.rule)?;
        if let Some(offset) = self.offset {
            write!(f, " at byte {offset}")?;
        }
        if let Some(typeflag) = self.typeflag {
            write!(f, " (typeflag {typeflag:?})")?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Member<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) offset: usize,
}

pub(super) fn read(bytes: &[u8]) -> Result<BTreeMap<String, Member<'_>>, Error> {
    let mut members = BTreeMap::new();
    let mut folded = BTreeSet::new();
    let mut offset = 0;
    loop {
        let fail = |rule| Error {
            rule,
            offset: Some(offset),
            member: None,
            typeflag: None,
        };
        let header = bytes
            .get(offset..offset + BLOCK)
            .ok_or_else(|| fail("terminator_missing"))?;
        let start = offset + BLOCK;
        if zero(header) {
            check_end(bytes, offset)?;
            break;
        }
        let size = check_header(header).map_err(|rule| Error {
            member: header_path(header).ok(),
            typeflag: (rule == "member_type").then(|| char::from(header[TYPEFLAG])),
            ..fail(rule)
        })?;
        let path = header_path(header).map_err(fail)?;
        let fail_member = |rule| Error {
            member: Some(path.clone()),
            ..fail(rule)
        };
        if members.len() >= MAX_FILES {
            return Err(fail_member("too_many_members"));
        }
        if members.contains_key(&path) {
            return Err(fail_member("path_duplicate"));
        }
        if !folded.insert(path.to_ascii_lowercase()) {
            return Err(fail_member("path_collision"));
        }
        let data = usize::try_from(size)
            .ok()
            .and_then(|len| start.checked_add(len))
            .and_then(|end| bytes.get(start..end))
            .ok_or_else(|| fail_member("truncated"))?;
        members.insert(
            path,
            Member {
                bytes: data,
                offset,
            },
        );
        offset = start + data.len().next_multiple_of(BLOCK);
    }
    if !members.contains_key(MANIFEST) {
        return Err(Error {
            rule: "ck_json_missing",
            offset: None,
            member: Some(MANIFEST.into()),
            typeflag: None,
        });
    }
    Ok(members)
}

fn zero(bytes: &[u8]) -> bool {
    bytes.iter().all(|&byte| byte == 0)
}

fn check_end(bytes: &[u8], offset: usize) -> Result<(), Error> {
    let end = offset + 2 * BLOCK;
    if !bytes.get(offset + BLOCK..end).is_some_and(zero) {
        return Err(Error {
            rule: "terminator_missing",
            offset: Some(offset),
            member: None,
            typeflag: None,
        });
    }
    if let Some(non_zero) = bytes[end..].iter().position(|&byte| byte != 0) {
        return Err(Error {
            rule: "trailing_data",
            offset: Some(end + non_zero),
            member: None,
            typeflag: None,
        });
    }
    Ok(())
}

fn check_header(header: &[u8]) -> Result<u64, &'static str> {
    let checksum = header[..148]
        .iter()
        .chain(&header[TYPEFLAG..])
        .copied()
        .map(u64::from)
        .sum::<u64>()
        + 8 * u64::from(b' ');
    if octal(&header[148..156]) != Some(checksum) {
        return Err("header_checksum");
    }
    if &header[257..265] != b"ustar\x0000" {
        return Err("magic");
    }
    if !matches!(header[TYPEFLAG], b'0' | 0) {
        return Err("member_type");
    }
    octal(&header[124..136]).ok_or("size_encoding")
}

fn octal(field: &[u8]) -> Option<u64> {
    let end = field
        .iter()
        .position(|byte| !matches!(byte, b'0'..=b'7'))
        .unwrap_or(field.len());
    if end == 0 || !field[end..].iter().all(|byte| matches!(byte, 0 | b' ')) {
        return None;
    }
    field[..end].iter().try_fold(0_u64, |value, &byte| {
        value.checked_mul(8)?.checked_add(u64::from(byte - b'0'))
    })
}

fn header_path(header: &[u8]) -> Result<String, &'static str> {
    let name = text_field(&header[..NAME])?;
    let prefix = text_field(&header[345..345 + PREFIX])?;
    let path = if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    };
    check_path(&path)?;
    Ok(path)
}

fn text_field(field: &[u8]) -> Result<&str, &'static str> {
    let end = field
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(field.len());
    str::from_utf8(&field[..end]).map_err(|_| "path_invalid")
}

fn check_path(path: &str) -> Result<(), &'static str> {
    if !path.split('/').all(|part| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }) {
        return Err("path_invalid");
    }
    if path.len() > 255 {
        return Err("path_too_long");
    }
    Ok(())
}

pub(super) fn path_split(path: &str) -> Result<(&str, &str), &'static str> {
    check_path(path)?;
    if path.len() <= NAME {
        return Ok(("", path));
    }
    path.match_indices('/')
        .find(|(split, _)| *split <= PREFIX && path.len() - split - 1 <= NAME)
        .map(|(split, _)| (&path[..split], &path[split + 1..]))
        .ok_or("path_not_ustar")
}

#[cfg(test)]
mod tests;
