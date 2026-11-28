#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod spawn_token_probe;

#[cfg(not(windows))]
fn main() {
    panic!("the spawn child fixture only runs on Windows");
}

#[cfg(windows)]
fn main() {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io::Write;
    use std::os::windows::io::FromRawHandle;
    use std::time::Duration;

    let args: Vec<_> = std::env::args_os().collect();
    let inspect = args.contains(&OsString::from("inspect-child"));
    let probe_token = args.contains(&OsString::from("probe-broker-token"));
    if !inspect && !probe_token {
        // Stay alive without depending on the parent or either pipe.
        std::thread::sleep(Duration::from_secs(60));
        return;
    }

    let response = args
        .iter()
        .filter_map(|arg| arg.to_str())
        .find_map(|arg| arg.strip_prefix("--remote-debugging-io-pipes="))
        .unwrap();
    let (_, output) = response.split_once(',').unwrap();
    let output = output.parse::<u32>().unwrap() as usize as *mut _;
    // SAFETY: The test creates and transfers the unique writable pipe handle
    // whose value is in the child command line.
    let mut response = unsafe { File::from_raw_handle(output) };
    if probe_token {
        let status = probe_broker_token();
        let user_sid = cerebellum_windows::current_process_token_user_sid();
        // SAFETY: This pseudo-handle always names the fixture itself.
        let process = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
        let details = user_sid.map(|sid| spawn_token_probe::describe(process, &sid));
        let result = format!("{status}\n{details:?}");
        response
            .write_all(&result.as_bytes()[..result.len().min(2000)])
            .unwrap();
        return;
    }
    let directory = std::env::current_dir().unwrap();
    let expected = "s6a-child-marker";
    assert_eq!(directory.file_name().unwrap(), expected);
    assert!(std::env::var_os("CK_SPAWN_TEST_SECRET").is_none());
    assert!(std::env::var_os("CK_UNLISTED_TEST_VARIABLE").is_none());
    response.write_all(expected.as_bytes()).unwrap();
}

#[cfg(windows)]
fn probe_broker_token() -> String {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::ptr::null_mut;
    use windows_sys::Win32::Security::TOKEN_ALL_ACCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut handle = null_mut();
    // SAFETY: The pseudo-handle identifies this process and the output is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut handle) } == 0 {
        return format!(
            "OpenProcessToken(TOKEN_ALL_ACCESS): {}",
            std::io::Error::last_os_error()
        );
    }
    // SAFETY: The successful call transferred ownership of the non-null handle.
    let _token = unsafe { OwnedHandle::from_raw_handle(handle) };
    "OpenProcessToken(TOKEN_ALL_ACCESS): ok".into()
}
