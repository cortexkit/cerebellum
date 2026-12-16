//! Windows readings and handle operations on a pair borrowed from the launch SDK.

use crate::{
    process, windows::creation_time, ProcessStartTime, RetainedProcessHandle, SuspendedApp,
};
use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use windows_sys::Win32::{
    Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT},
    System::Threading::{GetProcessId, GetProcessIdOfThread, ResumeThread},
};

pub struct DaemonAppHandleFacts {
    pub pid: u32,
    pub creation_time: u64,
    pub thread_pid: u32,
    pub process_inheritable: bool,
    pub thread_inheritable: bool,
}

pub fn daemon_app_handle_facts(app: &SuspendedApp) -> io::Result<DaemonAppHandleFacts> {
    let process = app.process_handle();
    let thread = app.thread_handle();
    // SAFETY: The SDK owns the process and thread handles throughout the reads.
    let pid = unsafe { GetProcessId(process.as_raw_handle()) };
    if pid == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The SDK still owns the live thread handle borrowed above.
    let thread_pid = unsafe { GetProcessIdOfThread(thread.as_raw_handle()) };
    if thread_pid == 0 {
        return Err(io::Error::last_os_error());
    }
    let ProcessStartTime::Started(creation_time) = creation_time(process.as_raw_handle()) else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    Ok(DaemonAppHandleFacts {
        pid,
        creation_time,
        thread_pid,
        process_inheritable: inheritable(process)?,
        thread_inheritable: inheritable(thread)?,
    })
}

fn inheritable(handle: BorrowedHandle<'_>) -> io::Result<bool> {
    let mut flags = 0;
    // SAFETY: The handle is borrowed and flags is writable through the call.
    if unsafe { GetHandleInformation(handle.as_raw_handle(), &mut flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(flags & HANDLE_FLAG_INHERIT != 0)
}

/// Duplicate the SDK's process reference without reopening its numeric PID.
pub fn clone_daemon_process(app: &SuspendedApp) -> io::Result<RetainedProcessHandle> {
    app.process_handle()
        .try_clone_to_owned()
        .map(RetainedProcessHandle::from_owned)
}

pub fn terminate_daemon_process(app: &SuspendedApp) -> io::Result<()> {
    process::terminate(app.process_handle())
}

pub fn wait_for_daemon_process_exit(app: &SuspendedApp, timeout_ms: u32) -> io::Result<bool> {
    process::wait_for_exit_signal(app.process_handle(), timeout_ms)
}

/// Return the previous suspend count from the thread held by the SDK.
pub fn resume_daemon_thread(app: &SuspendedApp) -> u32 {
    // SAFETY: The SDK owns the thread handle for the duration of the call.
    unsafe { ResumeThread(app.thread_handle().as_raw_handle()) }
}
