//! Raw Linux syscall, procfs and dpkg readings for the native-messaging handshake.

use std::io;

mod dpkg;
mod process;

pub use dpkg::{
    open_root_image, read_dpkg_file_list_contains, read_dpkg_records, read_dpkg_status, DpkgRecord,
};
pub use process::{
    open_executable, read_boot_ticks, read_effective_uid, read_executable_metadata,
    read_executable_path, read_parent_pid, read_peer_credentials, read_process_environment,
    read_process_threads, PeerCredentials, PidFd, ProcessStat, ProcessThread,
};

/// Try `pidfd_open` on this kernel without reading procfs.
pub fn observe_kernel_pidfds() -> io::Result<()> {
    bind_probe(PidFd::open_process(std::process::id())).map(drop)
}

fn bind_probe<T>(result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| match error.raw_os_error() {
        Some(libc::ENOSYS) => {
            io::Error::new(io::ErrorKind::Unsupported, "needs Linux 5.3 or newer")
        }
        _ => error,
    })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_pidfd_open_is_reported_as_the_kernel_floor() {
        let error = bind_probe::<()>(Err(io::Error::from_raw_os_error(libc::ENOSYS))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(error.to_string(), "needs Linux 5.3 or newer");
        for errno in [libc::EINVAL, libc::EPERM, libc::EACCES, libc::ESRCH] {
            let other = bind_probe::<()>(Err(io::Error::from_raw_os_error(errno))).unwrap_err();
            assert_eq!(other.raw_os_error(), Some(errno));
        }
    }
}
