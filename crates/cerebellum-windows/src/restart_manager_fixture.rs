//! Restart Manager readings for test fixtures that could not delete a file.

use std::{io, ptr};

use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::RestartManager::{
    RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY, RM_APP_TYPE,
    RM_PROCESS_INFO,
};

use crate::windows::file_time_ticks;

pub struct RestartManagerFileHolder {
    pub pid: u32,
    pub start_time: u64,
    pub app_name: String,
    pub service_name: String,
    pub app_type: RM_APP_TYPE,
}

/// Report applications Restart Manager associates with these full file paths.
/// Directories are not supported. An empty reading does not rule out a lock.
pub fn restart_manager_file_holders(files: &[String]) -> io::Result<Vec<RestartManagerFileHolder>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let wide_paths = files
        .iter()
        .map(|path| {
            if path.contains('\0') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "NUL in file path",
                ));
            }
            Ok(path.encode_utf16().chain([0]).collect::<Vec<_>>())
        })
        .collect::<io::Result<Vec<_>>>()?;
    let names: Vec<_> = wide_paths.iter().map(|name| name.as_ptr()).collect();
    let count = u32::try_from(names.len()).map_err(io::Error::other)?;
    let session = Session::start()?;
    // SAFETY: Each file name is a live NUL-terminated buffer. The zero
    // counts mean Restart Manager does not read process or service arrays.
    let status = unsafe {
        RmRegisterResources(
            session.0,
            count,
            names.as_ptr(),
            0,
            ptr::null(),
            0,
            ptr::null(),
        )
    };
    check_status("RmRegisterResources", status)?;

    let mut processes = vec![RM_PROCESS_INFO::default(); 16];
    let (status, count, needed) = session.read_holders(&mut processes);
    let (status, count) = if status == ERROR_MORE_DATA {
        processes.resize(needed as usize, RM_PROCESS_INFO::default());
        let (status, count, _) = session.read_holders(&mut processes);
        (status, count)
    } else {
        (status, count)
    };
    check_status("RmGetList", status)?;
    processes.truncate(count as usize);
    Ok(processes
        .into_iter()
        .map(|process| RestartManagerFileHolder {
            pid: process.Process.dwProcessId,
            start_time: file_time_ticks(process.Process.ProcessStartTime),
            app_name: wide_text(&process.strAppName),
            service_name: wide_text(&process.strServiceShortName),
            app_type: process.ApplicationType,
        })
        .collect())
}

fn wide_text(field: &[u16]) -> String {
    let end = field
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(field.len());
    String::from_utf16_lossy(&field[..end])
}

struct Session(u32);

impl Session {
    fn start() -> io::Result<Self> {
        let mut handle = 0;
        let mut key = [0; CCH_RM_SESSION_KEY as usize + 1];
        // SAFETY: Both outputs are writable and the key has the documented length.
        let status = unsafe { RmStartSession(&mut handle, 0, key.as_mut_ptr()) };
        check_status("RmStartSession", status)?;
        Ok(Self(handle))
    }

    fn read_holders(&self, buffer: &mut [RM_PROCESS_INFO]) -> (u32, u32, u32) {
        let mut count = buffer.len() as u32;
        let mut needed = 0;
        let mut reasons = 0;
        // SAFETY: All outputs are writable and the count matches the buffer size.
        let status = unsafe {
            RmGetList(
                self.0,
                &mut needed,
                &mut count,
                buffer.as_mut_ptr(),
                &mut reasons,
            )
        };
        (status, count, needed)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: The handle came from a successful start and is owned by this guard.
        let _ = unsafe { RmEndSession(self.0) };
    }
}

fn check_status(call: &str, status: u32) -> io::Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{call}: {}",
            io::Error::from_raw_os_error(status as i32),
        )))
    }
}
