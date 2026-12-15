use std::{
    ffi::{c_int, c_void},
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::net::UnixStream,
    sync::atomic::{AtomicBool, Ordering},
};

const HELPER_FD: c_int = 3;
const F_SETFD: c_int = 2;
const F_DUPFD_CLOEXEC: c_int = 67;
const FD_CLOEXEC: c_int = 1;
const SOL_SOCKET: c_int = 0xffff;
const SO_TYPE: c_int = 0x1008;
const SOCK_STREAM: c_int = 1;

extern "C" {
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn getsockopt(fd: c_int, level: c_int, name: c_int, value: *mut c_void, len: *mut u32)
        -> c_int;
}

/// Open the launcher socket on fd 3 once, at startup of either ability helper.
/// The returned stream owns a close-on-exec duplicate; the original is also
/// marked close-on-exec and stays open until the helper exits. The helper must
/// exit when its server returns, not just drop the stream, to close the channel.
pub fn open_helper_socket() -> io::Result<UnixStream> {
    static OPENED: AtomicBool = AtomicBool::new(false);
    if OPENED.swap(true, Ordering::Relaxed) {
        return Err(io::Error::other("the helper socket was already opened"));
    }

    // SAFETY: this command reads fd 3 and returns a fresh descriptor, without
    // taking ownership of fd 3. The variadic argument is the minimum new fd.
    let fd = unsafe { fcntl(HELPER_FD, F_DUPFD_CLOEXEC, HELPER_FD + 1) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fcntl created this descriptor for us and no owner exists yet.
    let stream = UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) });
    let mut kind = 0;
    let mut len = std::mem::size_of_val(&kind) as u32;
    // SAFETY: stream owns a live fd; SO_TYPE writes a c_int to the sized buffer.
    if unsafe {
        getsockopt(
            stream.as_raw_fd(),
            SOL_SOCKET,
            SO_TYPE,
            (&mut kind as *mut c_int).cast(),
            &mut len,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if kind != SOCK_STREAM || len as usize != std::mem::size_of_val(&kind) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "fd 3 is not a stream socket",
        ));
    }
    // UnixStream::local_addr refuses an address family other than AF_UNIX.
    stream.local_addr()?;
    // SAFETY: the command sets only the fd flags; it does not close fd 3 or
    // create another owner of it. The variadic argument is the flag word.
    if unsafe { fcntl(HELPER_FD, F_SETFD, FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stream)
}
