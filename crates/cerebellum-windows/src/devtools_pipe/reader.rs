use std::cell::UnsafeCell;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{addr_of_mut, null, null_mut};
use std::sync::Arc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_PIPE_NOT_CONNECTED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::ReadFile;
use windows_sys::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::spawn::bool_result;

const READ_BYTES: usize = 65_536;

/// A response pipe with at most one overlapped read in flight.
pub struct DevToolsPipeReader {
    pipe: OwnedHandle,
    ready: DevToolsReadiness,
    storage: Box<UnsafeCell<ReadStorage>>,
    pending: bool,
    buffered: std::ops::Range<usize>,
    closed: bool,
}

struct ReadStorage {
    operation: OVERLAPPED,
    bytes: [u8; READ_BYTES],
}

// SAFETY: Moving the reader transfers the sole user-mode access to the
// allocation, without moving the allocation or closing the kernel handles.
// While pending, only the kernel touches the buffer or updates the OVERLAPPED.
unsafe impl Send for DevToolsPipeReader {}

impl DevToolsPipeReader {
    pub(super) fn new(pipe: OwnedHandle) -> io::Result<Self> {
        let ready = DevToolsReadiness(Arc::new(event(true)?));
        Ok(Self {
            pipe,
            ready,
            storage: Box::new(UnsafeCell::new(ReadStorage {
                operation: OVERLAPPED::default(),
                bytes: [0; READ_BYTES],
            })),
            pending: false,
            buffered: 0..0,
            closed: false,
        })
    }

    pub fn readiness(&self) -> DevToolsReadiness {
        self.ready.clone()
    }

    /// Return buffered bytes or EOF, or leave a read armed and return `WouldBlock`.
    pub fn try_read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        if destination.is_empty() || self.closed {
            return Ok(0);
        }
        if self.buffered.is_empty() {
            match self.complete_read() {
                Ok(0) => {
                    self.closed = true;
                    return Ok(0);
                }
                Ok(count) => self.buffered = 0..count,
                Err(error) if disconnected(&error) => {
                    self.closed = true;
                    return Ok(0);
                }
                Err(error) => return Err(error),
            }
        }
        let start = self.buffered.start;
        let count = destination.len().min(self.buffered.len());
        // SAFETY: Completion was observed; no kernel request owns the buffer.
        let bytes = unsafe { &(*self.storage.get()).bytes };
        destination[..count].copy_from_slice(&bytes[start..start + count]);
        self.buffered.start += count;
        Ok(count)
    }

    fn complete_read(&mut self) -> io::Result<usize> {
        let storage = self.storage.get();
        let pipe = self.pipe.as_raw_handle();
        // SAFETY: The pointer names the stable allocation; no reference is
        // made to the OVERLAPPED while the kernel may be updating it.
        let operation = unsafe { addr_of_mut!((*storage).operation) };
        let event = self.ready.0.as_raw_handle();
        if !self.pending {
            // SAFETY: The last request has completed. Only this thread issues
            // I/O, and it owns the event and both output locations.
            let started = unsafe {
                bool_result(ResetEvent(event))?;
                *operation = OVERLAPPED {
                    hEvent: event,
                    ..Default::default()
                };
                ReadFile(
                    pipe,
                    addr_of_mut!((*storage).bytes).cast::<u8>(),
                    READ_BYTES as u32,
                    null_mut(),
                    operation,
                )
            };
            if started == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                    return Err(error);
                }
                self.pending = true;
            }
        }
        if self.pending {
            // SAFETY: The event is live. Observe its signal before recycling
            // the event for another read, even if the I/O result is already set.
            match unsafe { WaitForSingleObject(event, 0) } {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => return Err(io::ErrorKind::WouldBlock.into()),
                _ => return Err(io::Error::last_os_error()),
            }
        }
        let mut count = 0;
        // SAFETY: The allocation and handle are still live. Nonblocking query
        // leaves an incomplete read armed on the same event.
        let result = unsafe { GetOverlappedResult(pipe, operation, &mut count, 0) };
        if result == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_IO_INCOMPLETE as i32) {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            self.pending = false;
            return Err(error);
        }
        self.pending = false;
        Ok(count as usize)
    }
}

impl Drop for DevToolsPipeReader {
    fn drop(&mut self) {
        if self.pending {
            let pipe = self.pipe.as_raw_handle();
            // SAFETY: Cancel only this read and wait for its terminal result
            // before freeing its buffer, event or OVERLAPPED. A completion
            // racing CancelIoEx still has to be collected.
            unsafe {
                let operation = addr_of_mut!((*self.storage.get()).operation);
                CancelIoEx(pipe, operation);
                GetOverlappedResult(pipe, operation, &mut 0, 1);
            }
        }
    }
}

fn disconnected(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::BrokenPipe
        || matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA | ERROR_HANDLE_EOF)
        )
}

/// Completion event for the response pipe's current read, not a second reader.
#[derive(Clone)]
pub struct DevToolsReadiness(Arc<OwnedHandle>);

impl DevToolsReadiness {
    /// Wait for a read or an owner mailbox submission. The mailbox wins ties.
    /// Returns true for read completion, false for a mailbox wake.
    pub fn wait(&self, mailbox: &DevToolsMailboxWake) -> io::Result<bool> {
        let handles = [mailbox.0.as_raw_handle(), self.0.as_raw_handle()];
        // SAFETY: Both event owners and the array remain live during the wait.
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) } {
            WAIT_OBJECT_0 => Ok(false),
            result if result == WAIT_OBJECT_0 + 1 => Ok(true),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// Wait for the armed read to complete, at most for `limit`.
    pub fn wait_for(&self, limit: Duration) -> io::Result<()> {
        // A whole millisecond at least, so that a short wait is not a busy loop.
        let limit = limit.as_micros().div_ceil(1000).clamp(1, 60_000) as u32;
        // SAFETY: The event is live for the duration of the call.
        match unsafe { WaitForSingleObject(self.0.as_raw_handle(), limit) } {
            WAIT_OBJECT_0 | WAIT_TIMEOUT => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

/// Auto-reset event signaled after work enters a connection owner's mailbox.
pub struct DevToolsMailboxWake(OwnedHandle);

impl DevToolsMailboxWake {
    pub fn new() -> io::Result<Self> {
        event(false).map(Self)
    }

    pub fn signal(&self) -> io::Result<()> {
        // SAFETY: The event is live for the duration of the call.
        bool_result(unsafe { SetEvent(self.0.as_raw_handle()) })
    }
}

fn event(manual_reset: bool) -> io::Result<OwnedHandle> {
    // SAFETY: This creates an unnamed, non-inheritable, initially unsignaled event.
    let handle = unsafe { CreateEventW(null(), manual_reset.into(), 0, null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Success transfers a new event handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}
