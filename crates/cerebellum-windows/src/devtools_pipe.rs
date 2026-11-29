use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use crate::named_pipe::{named_pipe_client_pid, OverlappedPipe};
use crate::named_pipe_server::PipeDescriptor;
use crate::spawn::bool_result;

use windows_sys::Win32::Foundation::{
    SetHandleInformation, GENERIC_READ, GENERIC_WRITE, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};

mod reader;
pub use reader::{DevToolsMailboxWake, DevToolsPipeReader, DevToolsReadiness};

#[cfg(test)]
mod tests;

/// Two private local pipes prepared without an inheritable end or a child.
/// Only the parent handles are overlapped; Chromium uses synchronous I/O.
pub struct PreparedDevToolsPipe {
    child: ChildPipeEnds,
    command: OverlappedPipe,
    response: DevToolsPipeReader,
}

pub(super) struct ChildPipeEnds(OwnedHandle, OwnedHandle);

impl PreparedDevToolsPipe {
    pub fn new() -> io::Result<Self> {
        let user = crate::current_process_token_user_sid()?;
        let descriptor = PipeDescriptor::new(&[&user, "S-1-5-18"])?;
        let (command, child_command) = pipe_pair(&descriptor, Direction::Command)?;
        let (response, child_response) = pipe_pair(&descriptor, Direction::Response)?;
        Ok(Self {
            child: ChildPipeEnds(child_command, child_response),
            command: OverlappedPipe::new(command),
            response: DevToolsPipeReader::new(response)?,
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

    pub(super) fn into_parts(self) -> (ChildPipeEnds, OverlappedPipe, DevToolsPipeReader) {
        (self.child, self.command, self.response)
    }

    /// Exercise the pipe with a synchronous peer in the test process.
    #[cfg(feature = "spawn-test-fixtures")]
    #[doc(hidden)]
    pub fn into_local_test_ends(
        self,
    ) -> (
        OverlappedPipe,
        DevToolsPipeReader,
        std::fs::File,
        std::fs::File,
    ) {
        let ChildPipeEnds(input, output) = self.child;
        (self.command, self.response, input.into(), output.into())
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

#[derive(Clone, Copy)]
enum Direction {
    Command,
    Response,
}

fn fresh_name() -> io::Result<Vec<u16>> {
    let mut nonce = [0; 16];
    // SAFETY: The system-preferred RNG needs no provider handle. The output
    // points to exactly 16 writable bytes.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            nonce.as_mut_ptr(),
            16,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other(format!("pipe name RNG: {status:#x}")));
    }
    Ok(
        format!(r"\\.\pipe\ck-devtools-{:032x}", u128::from_ne_bytes(nonce))
            .encode_utf16()
            .chain([0])
            .collect(),
    )
}

fn pipe_pair(
    descriptor: &PipeDescriptor,
    direction: Direction,
) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let name = fresh_name()?;
    let server = create_server(&name, descriptor, direction, 1)?;
    // CreateFile connects the client to the listening instance directly.
    // If someone reached it first, opening our end fails. Never disconnect
    // and retry a name: that would give a different peer a second chance.
    let child = open_client(&name, direction)?;
    require_client_process(&server, std::process::id())?;
    Ok((server, child))
}

fn create_server(
    name: &[u16],
    descriptor: &PipeDescriptor,
    direction: Direction,
    instances: u32,
) -> io::Result<OwnedHandle> {
    let access = match direction {
        Direction::Command => PIPE_ACCESS_OUTBOUND,
        Direction::Response => PIPE_ACCESS_INBOUND,
    };
    let attributes = descriptor.non_inheritable_attributes();
    // SAFETY: The terminated name and initialized security descriptor live
    // through the call. Success transfers ownership of the server handle.
    pipe_handle(unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            access | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            instances,
            65_536,
            65_536,
            0,
            &attributes,
        )
    })
}

fn open_client(name: &[u16], direction: Direction) -> io::Result<OwnedHandle> {
    let access = match direction {
        Direction::Command => GENERIC_READ,
        Direction::Response => GENERIC_WRITE,
    };
    // SAFETY: The name is terminated; null security attributes keep the
    // new synchronous child handle non-inheritable until the spawn lock.
    pipe_handle(unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        )
    })
}

fn require_client_process(server: &OwnedHandle, expected: u32) -> io::Result<()> {
    if named_pipe_client_pid(server.as_handle())? != expected {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unexpected DevTools pipe client",
        ));
    }
    Ok(())
}

fn pipe_handle(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Both pipe constructors transfer a new owned handle on success.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}
