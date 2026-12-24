use std::fs::{self, File, Metadata};
use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use super::invalid;

/// An owned Linux process descriptor.
#[derive(Debug)]
pub struct PidFd(OwnedFd);

impl PidFd {
    pub fn open_process(pid: u32) -> io::Result<Self> {
        let pid = libc::pid_t::try_from(pid)
            .ok()
            .filter(|&pid| pid > 0)
            .ok_or_else(|| invalid("invalid process ID"))?;
        // SAFETY: pidfd_open takes a numeric pid and flags, not pointers.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
        if fd == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a successful pidfd_open returns a new, owned descriptor.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd as RawFd) }))
    }

    pub fn open_peer(socket: BorrowedFd<'_>) -> io::Result<Self> {
        let mut fd: libc::c_int = -1;
        let mut len = size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: socket is borrowed for the call; SO_PEERPIDFD writes one int.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERPIDFD,
                (&mut fd as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        if fd < 0 {
            return Err(invalid("missing socket peer pidfd"));
        }
        // SAFETY: a successful SO_PEERPIDFD call returns a new, owned fd.
        let pidfd = Self(unsafe { OwnedFd::from_raw_fd(fd) });
        if len as usize != size_of::<libc::c_int>() {
            return Err(invalid("invalid socket peer pidfd size"));
        }
        Ok(pidfd)
    }

    /// `None` only when the kernel has no `SO_PEERPIDFD`, which came with Linux
    /// 6.5. Every other failure stays an error, so that it can't lead a caller
    /// to its weaker check for older kernels.
    pub fn read_optional_peer(reading: io::Result<Self>) -> io::Result<Option<Self>> {
        match reading {
            Err(error) if error.raw_os_error() == Some(libc::ENOPROTOOPT) => Ok(None),
            reading => reading.map(Some),
        }
    }

    /// The `Pid:` field as reported by fdinfo, including `-1` or `0`.
    pub fn read_pid(&self) -> io::Result<Option<i32>> {
        self.read_pid_with(|fd| fs::read_to_string(format!("/proc/self/fdinfo/{fd}")))
    }

    pub(crate) fn read_pid_with(
        &self,
        read: impl FnOnce(i32) -> io::Result<String>,
    ) -> io::Result<Option<i32>> {
        let fdinfo = read(self.0.as_raw_fd())?;
        Ok(fdinfo_pid(&fdinfo))
    }

    /// Non-blocking poll; true means the descriptor reported an event.
    pub fn read_ready(&self) -> io::Result<bool> {
        let mut pollfd = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialized pollfd is writable for the duration of the call.
        match unsafe { libc::poll(&mut pollfd, 1, 0) } {
            0 => Ok(false),
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(true),
        }
    }

    /// Signal the process held by this descriptor. False means it already exited.
    #[cfg(feature = "desk-probe")]
    pub fn desk_probe_kill(&self) -> io::Result<bool> {
        // SAFETY: the descriptor is live for the syscall; a null siginfo and
        // zero flags request a signal to the process identified by the fd.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.0.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0u32,
            )
        };
        if result == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(error)
        }
    }
}

fn fdinfo_pid(fdinfo: &str) -> Option<i32> {
    fdinfo
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))?
        .trim_ascii()
        .parse()
        .ok()
}

/// The credentials returned by `SO_PEERCRED`.
#[derive(Debug)]
pub struct PeerCredentials {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

pub fn read_peer_credentials(socket: BorrowedFd<'_>) -> io::Result<PeerCredentials> {
    let mut creds = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: socket is borrowed for the call; SO_PEERCRED writes a ucred.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut creds as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != size_of::<libc::ucred>() {
        return Err(invalid("invalid socket peer credentials size"));
    }
    Ok(PeerCredentials {
        pid: creds.pid,
        uid: creds.uid,
        gid: creds.gid,
    })
}

pub fn read_effective_uid() -> u32 {
    // SAFETY: geteuid has no memory or ownership requirements.
    unsafe { libc::geteuid() }
}

pub fn read_parent_pid() -> u32 {
    // SAFETY: getppid has no memory or ownership requirements.
    unsafe { libc::getppid() as u32 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessStat {
    pub parent_pid: u32,
    pub start_ticks: u64,
}

impl ProcessStat {
    pub fn read(pid: u32) -> io::Result<Self> {
        let raw = fs::read(format!("/proc/{pid}/stat"))?;
        parse_stat(&raw).ok_or_else(|| invalid("invalid process stat record"))
    }
}

fn parse_stat(raw: &[u8]) -> Option<ProcessStat> {
    // The parenthesized process name can contain non-UTF-8 bytes, spaces, and
    // closing parentheses. The field after its final delimiter is state (3).
    let close = raw.iter().rposition(|&byte| byte == b')')?;
    let mut fields = raw[close + 1..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty());
    let parent_pid = str::from_utf8(fields.nth(1)?).ok()?.parse().ok()?;
    let start_ticks = str::from_utf8(fields.nth(17)?).ok()?.parse().ok()?;
    Some(ProcessStat {
        parent_pid,
        start_ticks,
    })
}

/// The time since boot in clock ticks, rounded down: the clock and the unit in
/// which `/proc/<pid>/stat` reports when a process started.
pub fn read_boot_ticks() -> io::Result<u64> {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: now is writable for the duration of the call.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: sysconf reads a process-global kernel configuration value.
    let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    boot_ticks(&now, ticks_per_second).ok_or_else(|| invalid("invalid boot-time clock reading"))
}

fn boot_ticks(now: &libc::timespec, ticks_per_second: libc::c_long) -> Option<u64> {
    let seconds = u64::try_from(now.tv_sec).ok()?;
    let nanoseconds = u64::try_from(now.tv_nsec).ok()?;
    let ticks_per_second = u64::try_from(ticks_per_second).ok()?;
    let tick = 1_000_000_000u64.checked_div(ticks_per_second)?;
    seconds
        .checked_mul(ticks_per_second)?
        .checked_add(nanoseconds.checked_div(tick)?)
}

fn exe_path(pid: u32) -> PathBuf {
    format!("/proc/{pid}/exe").into()
}

/// Open the executable currently named by `/proc/<pid>/exe` for reading.
pub fn open_executable(pid: u32) -> io::Result<File> {
    File::open(exe_path(pid))
}

/// Read the symlink's text, including any kernel-added ` (deleted)` suffix.
pub fn read_executable_path(pid: u32) -> io::Result<PathBuf> {
    fs::read_link(exe_path(pid))
}

/// Stat the current target of the executable link, not the link itself.
pub fn read_executable_metadata(pid: u32) -> io::Result<Metadata> {
    fs::metadata(exe_path(pid))
}

/// Read the NUL-delimited initial environment from procfs.
pub fn read_process_environment(pid: u32) -> io::Result<Vec<u8>> {
    fs::read(format!("/proc/{pid}/environ"))
}

fn parse_tracer_pid(status: &[u8]) -> io::Result<u32> {
    status
        .split(|&byte| byte == b'\n')
        .find_map(|line| line.strip_prefix(b"TracerPid:"))
        .and_then(|pid| str::from_utf8(pid.trim_ascii()).ok())
        .and_then(|pid| pid.parse().ok())
        .ok_or_else(|| invalid("invalid tracer PID"))
}

/// A task's ID, start ticks and `TracerPid` from separate procfs snapshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessThread {
    pub tid: u32,
    pub start_ticks: u64,
    pub tracer_pid: u32,
}

/// Read stat and status for each thread, including the leader. An exited
/// non-leader may disappear before both records can be read and is then omitted.
pub fn read_process_threads(pid: u32) -> io::Result<Vec<ProcessThread>> {
    read_tasks(pid, Path::new(&format!("/proc/{pid}/task")), read_task)
}

fn read_tasks(
    pid: u32,
    task_dir: &Path,
    mut read_task: impl FnMut(u32, &Path) -> io::Result<ProcessThread>,
) -> io::Result<Vec<ProcessThread>> {
    let mut threads = Vec::new();
    for entry in fs::read_dir(task_dir)? {
        let entry = entry?;
        let tid: u32 = entry
            .file_name()
            .to_str()
            .and_then(|tid| tid.parse().ok())
            .ok_or_else(|| invalid("invalid task ID"))?;
        match read_task(tid, &entry.path()) {
            Ok(thread) => threads.push(thread),
            // Procfs can find the task file and still lose the task before a read.
            Err(error)
                if tid != pid
                    && (error.kind() == io::ErrorKind::NotFound
                        || error.raw_os_error() == Some(libc::ESRCH)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(threads)
}

fn read_task(tid: u32, task: &Path) -> io::Result<ProcessThread> {
    let raw = fs::read(task.join("stat"))?;
    let stat = parse_stat(&raw).ok_or_else(|| invalid("invalid task stat record"))?;
    let tracer_pid = parse_tracer_pid(&fs::read(task.join("status"))?)?;
    Ok(ProcessThread {
        tid,
        start_ticks: stat.start_ticks,
        tracer_pid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn socket_peer_readings_report_credentials_pidfd_and_image() {
        let (socket, _other) = UnixStream::pair().unwrap();
        let pid = std::process::id();
        let creds = read_peer_credentials(socket.as_fd()).unwrap();
        let pidfd = PidFd::open_peer(socket.as_fd()).unwrap();
        assert_eq!(u32::try_from(creds.pid).unwrap(), pid);
        assert_eq!(creds.uid, read_effective_uid());
        assert_eq!(pidfd.read_pid().unwrap(), Some(creds.pid));
        assert!(!pidfd.read_ready().unwrap());
        assert!(open_executable(pid).unwrap().metadata().unwrap().is_file());
        assert!(read_executable_path(pid).unwrap().is_absolute());
        assert_eq!(
            ProcessStat::read(pid).unwrap().parent_pid,
            read_parent_pid()
        );
    }

    #[test]
    fn boot_ticks_use_the_unit_and_the_clock_of_process_start_times() {
        let time = |tv_sec, tv_nsec| libc::timespec { tv_sec, tv_nsec };
        assert_eq!(boot_ticks(&time(12, 349_999_999), 100), Some(1234));
        assert_eq!(boot_ticks(&time(12, 350_000_000), 100), Some(1235));
        assert_eq!(boot_ticks(&time(12, 0), 0), None);
        assert_eq!(boot_ticks(&time(12, 0), -1), None);

        let before = read_boot_ticks().unwrap();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let started = ProcessStat::read(child.id());
        let after = read_boot_ticks().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let started = started.unwrap().start_ticks;
        assert!(
            (before..=after).contains(&started),
            "{before} {started} {after}"
        );
    }

    #[test]
    fn stat_counts_from_the_final_comm_delimiter() {
        let raw =
            b"321 (weird name) \xff) S 123 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 98765 23";
        assert_eq!(
            parse_stat(raw),
            Some(ProcessStat {
                parent_pid: 123,
                start_ticks: 98765
            })
        );
        assert_eq!(parse_stat(b"321 (truncated) S 123"), None);
    }

    #[test]
    fn task_readings_keep_the_nonleader_tracer_separate_from_the_leader() {
        let task = PathBuf::from(format!(
            "/tmp/cerebellum-task-readings-{}",
            std::process::id()
        ));
        fs::create_dir(&task).unwrap();
        let fixture = (|| {
            for (tid, status) in [
                (321, b"TracerPid:\t0\n".as_slice()),
                (322, b"TracerPid:\t42\n"),
            ] {
                let entry = task.join(tid.to_string());
                fs::create_dir(&entry)?;
                fs::write(
                    entry.join("stat"),
                    b"321 (name) S 123 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 98765 23",
                )?;
                fs::write(entry.join("status"), status)?;
            }
            let mut observed = read_tasks(321, &task, read_task)?;
            observed.sort_by_key(|thread| thread.tid);
            Ok::<_, io::Error>(observed)
        })();
        fs::remove_dir_all(&task).unwrap();
        assert_eq!(
            fixture.unwrap(),
            [
                ProcessThread {
                    tid: 321,
                    start_ticks: 98765,
                    tracer_pid: 0
                },
                ProcessThread {
                    tid: 322,
                    start_ticks: 98765,
                    tracer_pid: 42
                },
            ]
        );
    }

    #[test]
    fn task_readings_skip_a_nonleader_that_exits_with_esrch() {
        let task = PathBuf::from(format!("/tmp/cerebellum-task-exit-{}", std::process::id()));
        fs::create_dir(&task).unwrap();
        let fixture = (|| {
            for tid in [321, 322, 323] {
                fs::create_dir(task.join(tid.to_string()))?;
            }
            let read_with_error = |failed_tid, errno| {
                read_tasks(321, &task, |tid, _| {
                    if tid == failed_tid {
                        return Err(io::Error::from_raw_os_error(errno));
                    }
                    Ok(ProcessThread {
                        tid,
                        start_ticks: 98765,
                        tracer_pid: 0,
                    })
                })
            };
            Ok::<_, io::Error>((
                read_with_error(323, libc::ESRCH),
                read_with_error(321, libc::ESRCH),
                read_with_error(321, libc::ENOENT),
                read_with_error(323, libc::EACCES),
            ))
        })();
        fs::remove_dir_all(&task).unwrap();
        let (nonleader_exited, leader_exited, leader_missing, nonleader_denied) = fixture.unwrap();
        let mut tids: Vec<_> = nonleader_exited
            .unwrap()
            .iter()
            .map(|thread| thread.tid)
            .collect();
        tids.sort_unstable();
        assert_eq!(tids, [321, 322]);
        assert_eq!(leader_exited.unwrap_err().raw_os_error(), Some(libc::ESRCH));
        assert_eq!(
            leader_missing.unwrap_err().raw_os_error(),
            Some(libc::ENOENT)
        );
        assert_eq!(
            nonleader_denied.unwrap_err().raw_os_error(),
            Some(libc::EACCES)
        );
    }

    #[test]
    fn fdinfo_pid_reads_pid_not_nspid_including_exited_or_hidden_values() {
        assert_eq!(
            fdinfo_pid("flags:\t02000002\nPid:\t123\nNSpid:\t123\t1\n"),
            Some(123)
        );
        assert_eq!(fdinfo_pid("Pid:\t-1\n"), Some(-1));
        assert_eq!(fdinfo_pid("Pid:\t0\n"), Some(0));
        assert_eq!(fdinfo_pid("NSpid:\t123\n"), None);
    }

    #[test]
    fn pidfd_readings_report_when_a_process_has_exited() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = child.id();
        let fd = PidFd::open_process(pid);
        let observed = fd.as_ref().map(|fd| fd.read_ready());
        child.kill().unwrap();
        child.wait().unwrap();

        assert!(!observed.unwrap().unwrap());
        let fd = fd.unwrap();
        assert!(fd.read_ready().unwrap());
        assert_eq!(fd.read_pid().unwrap(), Some(-1));
    }
}
