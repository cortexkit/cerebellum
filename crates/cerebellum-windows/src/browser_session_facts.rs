//! Windows session and shell folder readings for the current process.

use std::io;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr::null_mut;
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSActive, WTSConnectState, WTSFreeMemory, WTSQuerySessionInformationW,
    WTS_CONNECTSTATE_CLASS,
};
use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;

pub const SESSION_STATE_ACTIVE: WTS_CONNECTSTATE_CLASS = WTSActive;

#[derive(Debug)]
pub struct SessionConnection {
    pub session_id: u32,
    pub state: io::Result<WTS_CONNECTSTATE_CLASS>,
}

pub fn current_process_session_connection() -> io::Result<SessionConnection> {
    let mut session_id = 0;
    // The session id output is writable for the duration of the call.
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session_id) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(SessionConnection {
        session_id,
        state: session_connect_state(session_id),
    })
}

fn session_connect_state(session_id: u32) -> io::Result<WTS_CONNECTSTATE_CLASS> {
    let mut data = null_mut();
    let mut bytes = 0;
    // Null selects the local server. On success Windows owns the buffer
    // allocation and transfers it to the caller to free with WTSFreeMemory.
    if unsafe {
        WTSQuerySessionInformationW(
            null_mut(),
            session_id,
            WTSConnectState,
            &mut data,
            &mut bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if data.is_null() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let state = (bytes as usize == size_of::<WTS_CONNECTSTATE_CLASS>()).then(|| {
        // WTSConnectState returns one connection state, not a wide string.
        unsafe { data.cast::<WTS_CONNECTSTATE_CLASS>().read_unaligned() }
    });
    // The buffer is still owned by this call, even if its length was wrong.
    unsafe { WTSFreeMemory(data.cast()) };
    state.ok_or_else(|| io::ErrorKind::InvalidData.into())
}

pub fn current_local_app_data_path() -> io::Result<PathBuf> {
    crate::launch_facts::known_folder_path(&FOLDERID_LocalAppData)
}
