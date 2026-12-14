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
            CreateProcessW, GetCurrentProcess, GetProcessTimes, ResumeThread, WaitForSingleObject,
            CREATE_SUSPENDED, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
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

    /// ResumeThread returns the previous suspend count, or u32::MAX on failure.
    /// Leave the creation handle owned by this object unless the count was one.
    pub fn resume(&mut self) -> Result<RetainedProcessHandle, u32> {
        use std::os::windows::io::AsRawHandle;
        let previous = unsafe { ResumeThread(self.thread.as_raw_handle()) };
        if previous != 1 {
            return Err(previous);
        }
        Ok(self.process.take().expect("owned suspended process"))
    }

    pub fn wait_for_exit(&mut self, timeout_ms: u32) -> io::Result<bool> {
        if self.process().wait_for_exit_signal(timeout_ms)? {
            self.process.take();
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

impl Drop for SuspendedProcess {
    fn drop(&mut self) {
        if let Some(process) = &self.process {
            // Fallback for unwinding and final teardown. Never reopen by PID.
            let _ = process.terminate();
            let _ = process.wait_for_exit_signal(0);
        }
    }
}

pub fn current_process_in_job() -> io::Result<bool> {
    process_in_job(unsafe { GetCurrentProcess() })
}

pub fn suspended_process(image: &Path, child: &mut Option<SuspendedProcess>) -> io::Result<()> {
    assert!(child.is_none(), "creation handle slot must be empty");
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
            // Capture GetLastError on failure. On success, put both handles in
            // the caller's cleanup owner before completing the trace.
            crate::spawn::bool_result(created)?;
            *child = Some(SuspendedProcess {
                process: Some(RetainedProcessHandle::from_owned(unsafe {
                    OwnedHandle::from_raw_handle(result.hProcess)
                })),
                thread: unsafe { OwnedHandle::from_raw_handle(result.hThread) },
            });
            Ok(())
        })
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
