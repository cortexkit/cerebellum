//! The few PE32+ header fields a Windows peer trailer depends on.
//!
//! The repository's other PE readers serve different questions. They also accept
//! 32-bit images, allocate buffers sized by the file, or stop after the machine
//! type, and they live in crates that need Windows. This reader has to run on
//! every platform and treat its input as hostile, so it reads three fixed-size
//! blocks and does all position arithmetic in `u64`, where the 32-bit and 16-bit
//! header fields can't overflow it.

use super::read_at;
use std::{
    io::{self, Read, Seek},
    ops::Range,
};

const DOS_HEADER_LEN: usize = 64;
/// The `PE\0\0` signature followed by the 20-byte COFF header.
const PE_AND_COFF_LEN: usize = 4 + 20;
const PE32_PLUS_MAGIC: u16 = 0x20b;
/// Where the fields start, counted from the start of the optional header.
const CHECKSUM: usize = 64;
const DIRECTORY_COUNT: usize = 108;
const SECURITY_ENTRY: usize = 144;
/// The security directory is the fifth data directory.
const MIN_DIRECTORIES: u32 = 5;
const SECTION_HEADER_LEN: usize = 40;
/// Windows maps section data in units of this many file bytes.
const SECTOR_LEN: u64 = 512;
/// The part of the optional header up to the end of the security entry.
const OPTIONAL_PREFIX_LEN: usize = SECURITY_ENTRY + 8;

pub(super) struct Headers {
    /// The end of the optional header, where the section table starts. No trailer
    /// may begin before it.
    pub end: u64,
    section_count: u16,
    /// The two fields that Authenticode signing rewrites, in file order.
    pub rewritten_by_signing: [Range<u64>; 2],
    /// `None` when the image has no certificate table.
    pub certificate_table: Option<CertificateTable>,
}

/// The location that the security directory claims. Nothing here has been
/// compared with the file length yet. Unlike every other data directory, this
/// one holds a file offset, not a virtual address.
pub(super) struct CertificateTable {
    pub offset: u64,
    pub size: u64,
}

/// Returns `None` for anything that isn't a usable PE32+ image. An `Err` is only
/// ever a failed read.
pub(super) fn read_headers(
    image: &mut (impl Read + Seek),
    file_len: u64,
) -> io::Result<Option<Headers>> {
    if file_len < DOS_HEADER_LEN as u64 {
        return Ok(None);
    }
    let dos: [u8; DOS_HEADER_LEN] = read_at(image, 0)?;
    if !dos.starts_with(b"MZ") {
        return Ok(None);
    }

    let pe_offset = u64::from(u32_at(&dos, 0x3c));
    let optional = pe_offset + PE_AND_COFF_LEN as u64;
    if optional > file_len {
        return Ok(None);
    }
    let pe: [u8; PE_AND_COFF_LEN] = read_at(image, pe_offset)?;
    let optional_len = u16::from_le_bytes([pe[20], pe[21]]);
    let end = optional + u64::from(optional_len);
    if !pe.starts_with(b"PE\0\0")
        || usize::from(optional_len) < OPTIONAL_PREFIX_LEN
        || end > file_len
    {
        return Ok(None);
    }

    let fields: [u8; OPTIONAL_PREFIX_LEN] = read_at(image, optional)?;
    if u16::from_le_bytes([fields[0], fields[1]]) != PE32_PLUS_MAGIC
        || u32_at(&fields, DIRECTORY_COUNT) < MIN_DIRECTORIES
    {
        return Ok(None);
    }
    let offset = u64::from(u32_at(&fields, SECURITY_ENTRY));
    let size = u64::from(u32_at(&fields, SECURITY_ENTRY + 4));
    let certificate_table = match (offset, size) {
        (0, 0) => None,
        // Half an entry says neither that there is a table nor that there is none.
        (0, _) | (_, 0) => return Ok(None),
        _ => Some(CertificateTable { offset, size }),
    };

    let checksum = optional + CHECKSUM as u64;
    let security_entry = optional + SECURITY_ENTRY as u64;
    Ok(Some(Headers {
        end,
        section_count: u16::from_le_bytes([pe[6], pe[7]]),
        rewritten_by_signing: [checksum..checksum + 4, security_entry..security_entry + 8],
        certificate_table,
    }))
}

impl Headers {
    /// Whether the section table and all section data lie before `file_len`.
    /// Otherwise Windows could map bytes that are added to the file later, such as
    /// the trailer or a certificate, into the running program.
    pub fn sections_fit(&self, image: &mut (impl Read + Seek), file_len: u64) -> io::Result<bool> {
        let table_len = u64::from(self.section_count) * SECTION_HEADER_LEN as u64;
        if self.end + table_len > file_len {
            return Ok(false);
        }
        for offset in (self.end..self.end + table_len).step_by(SECTION_HEADER_LEN) {
            let header: [u8; SECTION_HEADER_LEN] = read_at(image, offset)?;
            let size = u64::from(u32_at(&header, 16));
            let start = u64::from(u32_at(&header, 20));
            if size != 0 && (start + size).next_multiple_of(SECTOR_LEN) > file_len {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Every caller passes a fixed block and a constant offset inside it.
fn u32_at(block: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        block[offset],
        block[offset + 1],
        block[offset + 2],
        block[offset + 3],
    ])
}
