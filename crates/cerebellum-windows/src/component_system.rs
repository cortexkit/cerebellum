//! Keeps Windows' component system (COM and WinRT) open.

use std::io;
use windows_sys::Win32::System::Com::{CoIncrementMTAUsage, CO_MTA_USAGE_COOKIE};

/// Keep the component system open until the program ends.
///
/// Each picture and each text recognition opens it on its own thread and closes
/// it afterwards. When the last one closes it, Windows may unload the libraries
/// behind it, while the `windows` crate keeps the class objects it got from them
/// for the life of the program. The next call would then run into nothing.
pub fn keep_component_system_open() -> io::Result<()> {
    let mut cookie: CO_MTA_USAGE_COOKIE = std::ptr::null_mut();
    // SAFETY: The output is a writable cookie. It is never given back, so the use
    // it stands for lasts as long as the program.
    let status = unsafe { CoIncrementMTAUsage(&mut cookie) };
    if status < 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    Ok(())
}
