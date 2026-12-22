//! Redirect a drive letter for the current logon session, as an ordinary
//! account can.
//!
//! Tests use a free letter and the desk probe, in a disposable machine, uses
//! `C:`, to show that the program checks don't follow the redirected letter.
//!
//! The letter is made directly as an object of the session. Windows refuses to
//! let an ordinary account redefine `C:` with `DefineDosDeviceW`, but it doesn't
//! stop the same account from creating this object (measured on build 26300).

use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, HANDLE, OBJ_CASE_INSENSITIVE, UNICODE_STRING,
};

/// From winnt.h.
const SYMBOLIC_LINK_ALL_ACCESS: u32 = 0x000F_0001;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateSymbolicLinkObject(
        link: *mut HANDLE,
        access: u32,
        attributes: *const OBJECT_ATTRIBUTES,
        target: *const UNICODE_STRING,
    ) -> i32;
}

/// A redirected drive letter. The redirection lasts as long as this handle, so
/// the letter comes back when the value is dropped or the program is ended.
#[derive(Debug)]
pub struct SessionDriveLetter(OwnedHandle);

fn unicode_string(text: &mut [u16]) -> io::Result<UNICODE_STRING> {
    let bytes = u16::try_from(size_of_val(text)).map_err(|_| io::ErrorKind::InvalidInput)?;
    Ok(UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: text.as_mut_ptr(),
    })
}

impl SessionDriveLetter {
    /// Make `letter:` name `target`, an NT path such as
    /// `\Device\HarddiskVolume3\folder` or `\??\C:\folder`.
    pub fn define(letter: char, target: &str) -> io::Result<Self> {
        if !letter.is_ascii_alphabetic() || !target.starts_with('\\') || target.contains('\0') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut name: Vec<u16> = format!(r"\??\{letter}:").encode_utf16().collect();
        let mut target: Vec<u16> = target.encode_utf16().collect();
        let name = unicode_string(&mut name)?;
        let target = unicode_string(&mut target)?;
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            ObjectName: &name,
            Attributes: OBJ_CASE_INSENSITIVE,
            ..Default::default()
        };
        let mut link = null_mut();
        // The strings and the attributes live through the call, and `link` is
        // written only on success.
        let status = unsafe {
            NtCreateSymbolicLinkObject(&mut link, SYMBOLIC_LINK_ALL_ACCESS, &attributes, &target)
        };
        if status < 0 {
            let code = unsafe { RtlNtStatusToDosError(status) };
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        // The call succeeded, so this process owns the new handle.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(link) }))
    }

    /// Put the letter back. Callers check the letter afterwards.
    pub fn restore(self) -> io::Result<()> {
        drop(self.0);
        Ok(())
    }
}
