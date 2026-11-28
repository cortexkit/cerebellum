use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use crate::spawn::bool_result;

use windows_sys::Win32::Foundation::{
    SetHandleInformation, ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, HANDLE, HANDLE_FLAG_INHERIT,
};
use windows_sys::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};

/// The read end of an anonymous pipe. There is only one protocol reader.
pub struct DevToolsPipeReader(File);

impl DevToolsPipeReader {
    /// Read buffered bytes, report `WouldBlock` when idle, or return zero on EOF.
    pub fn try_read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        if destination.is_empty() {
            return Ok(0);
        }

        let mut available = 0;
        // SAFETY: The file owns a live pipe handle; only `available` is an
        // output. No other local reader can consume the bytes we count here.
        let ok = unsafe {
            PeekNamedPipe(
                self.0.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            return match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
                _ => Err(error),
            };
        }
        if available == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let count = destination.len().min(available as usize);
        self.0.read(&mut destination[..count])
    }
}

/// Two anonymous pipes prepared without an inheritable end or a running child.
pub struct PreparedDevToolsPipe {
    child: ChildPipeEnds,
    command: File,
    response: DevToolsPipeReader,
}

pub(super) struct ChildPipeEnds(File, File);

impl PreparedDevToolsPipe {
    pub fn new() -> io::Result<Self> {
        let (child_command, command) = anonymous_pipe()?;
        let (response, child_response) = anonymous_pipe()?;
        Ok(Self {
            child: ChildPipeEnds(child_command, child_response),
            command,
            response: DevToolsPipeReader(response),
        })
    }

    /// Append this switch before recording the argument vector. The caller's
    /// vector must already contain `--remote-debugging-pipe`.
    pub fn handle_argument(&self) -> OsString {
        // Chromium adopts the two decimal uint32 handle values (input first).
        // The inherited handles keep those values in the child.
        let [input, output] = self.child.handles();
        format!(
            "--remote-debugging-io-pipes={},{}",
            input as u32, output as u32
        )
        .into()
    }

    pub(super) fn matches_arguments(&self, args: &[OsString]) -> bool {
        let expected = self.handle_argument();
        let mut pipe = 0;
        let mut pair = 0;
        for arg in args {
            if has_switch_name(arg, "remote-debugging-pipe") {
                if arg != "--remote-debugging-pipe" {
                    return false;
                }
                pipe += 1;
            } else if has_switch_name(arg, "remote-debugging-io-pipes") {
                if arg != &expected {
                    return false;
                }
                pair += 1;
            }
        }
        pipe == 1 && pair == 1
    }

    pub(super) fn into_parts(self) -> (ChildPipeEnds, File, DevToolsPipeReader) {
        (self.child, self.command, self.response)
    }
}

fn has_switch_name(arg: &OsStr, lowercase_name: &str) -> bool {
    // Chromium accepts '-', '--', and '/' on Windows. Inspect the name even
    // if the value is not valid Unicode, so aliases cannot add a second pair.
    let mut units = arg.encode_wide().peekable();
    match units.next() {
        Some(unit) if unit == b'-' as u16 => {
            if units.peek() == Some(&(b'-' as u16)) {
                units.next();
            }
        }
        Some(unit) if unit == b'/' as u16 => {}
        _ => return false,
    }
    units
        .take_while(|&unit| unit != b'=' as u16)
        .map(|unit| {
            u8::try_from(unit)
                .ok()
                .map(|byte| byte.to_ascii_lowercase())
        })
        .eq(lowercase_name.bytes().map(Some))
}

impl ChildPipeEnds {
    fn handles(&self) -> [HANDLE; 2] {
        [self.0.as_raw_handle(), self.1.as_raw_handle()]
    }

    /// The caller must take ownership under the spawn lock and close both
    /// ends before releasing it, even if only one update succeeds.
    pub(super) fn make_inheritable(&self) -> io::Result<[HANDLE; 2]> {
        let handles = self.handles();
        for handle in handles {
            // SAFETY: Both entries are live owned handles.
            unsafe {
                bool_result(SetHandleInformation(
                    handle,
                    HANDLE_FLAG_INHERIT,
                    HANDLE_FLAG_INHERIT,
                ))?;
            }
        }
        Ok(handles)
    }
}

fn anonymous_pipe() -> io::Result<(File, File)> {
    let (mut reader, mut writer) = (null_mut(), null_mut());
    // SAFETY: Both outputs are writable; null security attributes make both
    // pipe handles non-inheritable. Success transfers ownership of both ends.
    unsafe {
        bool_result(CreatePipe(&mut reader, &mut writer, null(), 0))?;
        Ok((
            File::from(OwnedHandle::from_raw_handle(reader)),
            File::from(OwnedHandle::from_raw_handle(writer)),
        ))
    }
}
