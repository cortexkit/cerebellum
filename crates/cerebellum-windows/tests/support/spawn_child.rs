#![cfg_attr(windows, windows_subsystem = "windows")]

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
    if !args.contains(&OsString::from("inspect-child")) {
        // Stay alive without depending on the parent or either pipe.
        std::thread::sleep(Duration::from_secs(60));
        return;
    }

    let directory = std::env::current_dir().unwrap();
    let expected = "s6a-child-marker";
    assert_eq!(directory.file_name().unwrap(), expected);
    assert!(std::env::var_os("CK_SPAWN_TEST_SECRET").is_none());
    assert!(std::env::var_os("CK_UNLISTED_TEST_VARIABLE").is_none());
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
    response.write_all(expected.as_bytes()).unwrap();
}
