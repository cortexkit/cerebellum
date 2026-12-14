mod com;
mod packages;
mod shell;
#[cfg(test)]
mod tests;

pub use packages::{
    machine_package_root, machine_package_volume_roots, package_applications, registered_packages,
    PackageApplication, RegisteredPackage,
};
pub(crate) use shell::known_folder_path;
pub use shell::{
    activate_application, program_files_and_local_app_data_directories, read_shortcut,
    start_menu_directories, ShortcutFields,
};

use crate::RetainedProcessHandle;
use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{
        ERROR_NO_MORE_FILES, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
        JobObjects::IsProcessInJob,
        Threading::{
            CreateProcessW, GetCurrentProcess, GetProcessTimes, ResumeThread, TerminateProcess,
            WaitForSingleObject, CREATE_SUSPENDED, PROCESS_INFORMATION, STARTF_USESHOWWINDOW,
            STARTUPINFOW,
        },
    },
    UI::{
        Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
        WindowsAndMessaging::SW_SHOWNOACTIVATE,
    },
};

const APP_CREATION_FLAGS: u32 = CREATE_SUSPENDED;

pub struct SuspendedProcess {
    process: Option<RetainedProcessHandle>,
    thread: OwnedHandle,
}

impl SuspendedProcess {
    pub fn process(&self) -> &RetainedProcessHandle {
        self.process.as_ref().expect("owned suspended process")
    }

    pub fn resume(mut self) -> io::Result<RetainedProcessHandle> {
        use std::os::windows::io::AsRawHandle;
        // Only a previous count of one confirms the initial thread is runnable.
        if unsafe { ResumeThread(self.thread.as_raw_handle()) } != 1 {
            return Err(io::Error::last_os_error());
        }
        Ok(self.process.take().expect("owned suspended process"))
    }

    /// Terminate and wait on the process object returned by CreateProcessW,
    /// never on a handle reopened by PID. Drop retries termination if the
    /// exit cannot be confirmed within the wait.
    pub fn terminate_and_wait(mut self, timeout_ms: u32) -> io::Result<()> {
        let process = self.process();
        let terminate = process.terminate();
        if process.wait_for_exit_signal(timeout_ms)? {
            self.process.take();
            return Ok(());
        }
        terminate?;
        Err(io::ErrorKind::TimedOut.into())
    }
}

impl Drop for SuspendedProcess {
    fn drop(&mut self) {
        if let Some(process) = &self.process {
            // The only handle this cleanup can use came from our own CreateProcessW.
            unsafe { TerminateProcess(process.raw_handle(), 1) };
        }
    }
}

pub fn current_process_in_job() -> io::Result<bool> {
    process_in_job(unsafe { GetCurrentProcess() })
}

pub fn suspended_process(image: &Path) -> io::Result<SuspendedProcess> {
    if !image.is_absolute() {
        crate::desk_note!("launch.pre_create", "image path is not absolute");
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = crate::desk_step!(
        "launch.pre_create.encode_image_path",
        com::wide(image.as_os_str())
    )?;
    let parent = crate::desk_step!(
        "launch.pre_create.image_parent_directory",
        image.parent().ok_or(io::ErrorKind::InvalidInput)
    )?;
    let directory = crate::desk_step!(
        "launch.pre_create.encode_working_directory",
        com::wide(parent.as_os_str())
    )?;
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: SW_SHOWNOACTIVATE as u16,
        ..Default::default()
    };
    let mut result = PROCESS_INFORMATION::default();
    // A null command line passes only argv[0]. The child inherits the user's
    // environment and the creating process's job, but not its handles.
    crate::desk_step!(
        "launch.with_spawn_lock",
        crate::spawn::with_spawn_lock(|| {
            crate::desk_step!("launch.CreateProcessW", {
                let created = unsafe {
                    CreateProcessW(
                        path.as_ptr(),
                        null_mut(),
                        null(),
                        null(),
                        0,
                        APP_CREATION_FLAGS,
                        null(),
                        directory.as_ptr(),
                        &startup,
                        &mut result,
                    )
                };
                // Capture GetLastError before a trace or another native call can replace it.
                crate::spawn::bool_result(created)
            })
        })
    )?;
    // Successful CreateProcessW transfers both handles to this caller.
    Ok(SuspendedProcess {
        process: Some(RetainedProcessHandle::from_owned(unsafe {
            OwnedHandle::from_raw_handle(result.hProcess)
        })),
        thread: unsafe { OwnedHandle::from_raw_handle(result.hThread) },
    })
}

fn process_in_job(process: HANDLE) -> io::Result<bool> {
    let mut member = 0;
    // Both callers supply a live process handle. A null job asks about any job.
    if unsafe { IsProcessInJob(process, null_mut(), &mut member) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(member != 0)
}

impl RetainedProcessHandle {
    pub fn in_job(&self) -> io::Result<bool> {
        process_in_job(self.raw_handle())
    }

    pub fn lifetime_ticks(&self) -> io::Result<(u64, Option<u64>)> {
        let exited = match unsafe { WaitForSingleObject(self.raw_handle(), 0) } {
            WAIT_OBJECT_0 => true,
            WAIT_TIMEOUT => false,
            _ => return Err(io::Error::last_os_error()),
        };
        let mut times = [FILETIME::default(); 4];
        let [start, exit, kernel, user] = &mut times;
        if unsafe { GetProcessTimes(self.raw_handle(), start, exit, kernel, user) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let ticks =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        // Windows leaves the exit field unspecified until the process exits.
        let exit = exited.then(|| ticks(*exit));
        if exit.is_some_and(|exit| exit < ticks(*start)) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((ticks(*start), exit))
    }
}

pub fn process_parents() -> io::Result<Vec<(u32, u32)>> {
    use std::os::windows::io::AsRawHandle;
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut result = Vec::new();
    let mut read = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while read != 0 {
        result.push((entry.th32ProcessID, entry.th32ParentProcessID));
        read = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
        Ok(result)
    } else {
        Err(error)
    }
}

pub fn last_input_tick() -> Option<u32> {
    let mut input = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    (unsafe { GetLastInputInfo(&mut input) } != 0).then_some(input.dwTime)
}
