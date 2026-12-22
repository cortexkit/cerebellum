//! Redirect a drive letter for the current logon session, as an ordinary
//! account can.
//!
//! Tests use a free letter and the desk probe, in a disposable machine, uses
//! `C:`, to show that the program checks don't follow the redirected letter.

use std::io;
use windows_sys::Win32::Storage::FileSystem::{
    DefineDosDeviceW, DDD_EXACT_MATCH_ON_REMOVE, DDD_NO_BROADCAST_SYSTEM, DDD_RAW_TARGET_PATH,
    DDD_REMOVE_DEFINITION,
};

/// A redirected drive letter. Dropping it puts the letter back.
#[derive(Debug)]
pub struct SessionDriveLetter {
    device: [u16; 3],
    target: Vec<u16>,
    defined: bool,
}

impl SessionDriveLetter {
    /// Make `letter:` name `target`, an NT path such as
    /// `\Device\HarddiskVolume3\folder` or `\??\C:\folder`.
    pub fn define(letter: char, target: &str) -> io::Result<Self> {
        if !letter.is_ascii_alphabetic() || !target.starts_with('\\') || target.contains('\0') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut drive = Self {
            device: [letter as u16, u16::from(b':'), 0],
            target: target.encode_utf16().chain([0]).collect(),
            defined: false,
        };
        drive.change(0)?;
        drive.defined = true;
        Ok(drive)
    }

    fn change(&self, action: u32) -> io::Result<()> {
        // Both strings are NUL-terminated and live through the call.
        let ok = unsafe {
            DefineDosDeviceW(
                action | DDD_RAW_TARGET_PATH | DDD_NO_BROADCAST_SYSTEM,
                self.device.as_ptr(),
                self.target.as_ptr(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Remove exactly the definition this value made and report a failure.
    pub fn restore(mut self) -> io::Result<()> {
        self.remove()
    }

    fn remove(&mut self) -> io::Result<()> {
        if self.defined {
            self.change(DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE)?;
            self.defined = false;
        }
        Ok(())
    }
}

impl Drop for SessionDriveLetter {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}
