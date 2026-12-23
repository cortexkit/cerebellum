//! The extended attributes of a file. Windows notes some of its own findings
//! about a program there, such as the catalog that signs it, and that moves the
//! file's change time without a write to its contents.

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr::null;
use windows_sys::Wdk::Storage::FileSystem::NtQueryEaFile;
use windows_sys::Win32::Foundation::{RtlNtStatusToDosError, STATUS_NO_EAS_ON_FILE};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// Read each extended attribute's name and value.
pub fn extended_attributes(file: &File) -> io::Result<Vec<(String, Vec<u8>)>> {
    // NTFS keeps at most 64 KiB of extended attributes for a file.
    #[repr(C, align(4))]
    struct Buffer([u8; 128 * 1024]);
    let mut buffer = Box::new(Buffer([0; 128 * 1024]));
    let mut status = IO_STATUS_BLOCK::default();
    // The handle stays open, both outputs are writable for their whole length,
    // and the buffer has the alignment that the entries need.
    let result = unsafe {
        NtQueryEaFile(
            file.as_raw_handle(),
            &mut status,
            buffer.0.as_mut_ptr().cast(),
            buffer.0.len() as u32,
            false,
            null(),
            0,
            null(),
            true,
        )
    };
    if result == STATUS_NO_EAS_ON_FILE {
        return Ok(Vec::new());
    }
    if result < 0 {
        // The conversion only reads its argument.
        let code = unsafe { RtlNtStatusToDosError(result) };
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let length = buffer.0.len().min(status.Information);
    entries_in(&buffer.0[..length]).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// Each entry is Windows' `FILE_FULL_EA_INFORMATION`: the offset of the next
/// one, the flags, both lengths, the name with a zero byte, then the value.
fn entries_in(mut bytes: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let mut entries = Vec::new();
    loop {
        let next = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let name_len = usize::from(*bytes.get(5)?);
        let value_len = usize::from(u16::from_le_bytes(bytes.get(6..8)?.try_into().ok()?));
        let name = bytes.get(8..8 + name_len)?;
        let value = bytes.get(8 + name_len + 1..8 + name_len + 1 + value_len)?;
        entries.push((String::from_utf8_lossy(name).into_owned(), value.to_vec()));
        if next == 0 {
            return Some(entries);
        }
        bytes = bytes.get(next..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(next: u32, name: &str, value: &[u8]) -> Vec<u8> {
        let mut bytes = next.to_le_bytes().to_vec();
        bytes.extend([0, name.len() as u8]);
        bytes.extend((value.len() as u16).to_le_bytes());
        bytes.extend(name.as_bytes());
        bytes.push(0);
        bytes.extend(value);
        bytes
    }

    #[test]
    fn windows_extended_attribute_entries_keep_their_names_and_values() {
        let mut bytes = entry(20, "FIRST", &[1, 2]);
        bytes.resize(20, 0);
        bytes.extend(entry(0, "SECOND", &[3]));
        assert_eq!(
            entries_in(&bytes),
            Some(vec![
                ("FIRST".into(), vec![1, 2]),
                ("SECOND".into(), vec![3])
            ])
        );
        for length in 0..bytes.len() {
            assert_eq!(entries_in(&bytes[..length]), None, "cut to {length} bytes");
        }
    }

    #[test]
    fn windows_extended_attributes_of_a_system_program_and_a_new_file_are_read() {
        let program = crate::system_windows_directory()
            .unwrap()
            .join(r"System32\charmap.exe");
        let program = crate::lock_image_file(&program).unwrap();
        extended_attributes(program.read_only_handle()).unwrap();

        let path = std::env::temp_dir().join(format!("ck-no-attributes-{}", std::process::id()));
        std::fs::write(&path, b"none").unwrap();
        let read = File::open(&path).and_then(|file| extended_attributes(&file));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read.unwrap(), []);
    }
}
