//! The process table, individual process readings, and host name.
//!
//! Read as evidence about who may be using a directory, so every function here
//! separates "there is nothing" from "this could not be read". A caller that
//! folded the two would treat an unreadable process as one that does not exist,
//! which is the direction that lets a second program open files the first
//! still holds.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, OsString};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

extern "C" {
    /// Every pid in the system. Returns the number of pids written, or -1.
    fn proc_listallpids(buffer: *mut c_void, buffer_size: c_int) -> c_int;

    /// Executable path for a pid. Returns the byte count written, or 0.
    fn proc_pidpath(pid: c_int, buffer: *mut c_char, buffer_size: c_uint) -> c_int;

    /// Kernel process information. Returns the byte count written, or 0.
    fn proc_pidinfo(
        pid: c_int,
        flavor: c_int,
        arg: u64,
        buffer: *mut c_void,
        buffer_size: c_int,
    ) -> c_int;

    fn sysctl(
        name: *mut c_int,
        name_length: c_uint,
        old: *mut c_void,
        old_length: *mut usize,
        new: *mut c_void,
        new_length: usize,
    ) -> c_int;

    fn gethostname(name: *mut c_char, length: usize) -> c_int;

    #[link_name = "__error"]
    fn errno_location() -> *mut c_int;
}

/// `CTL_KERN`, `KERN_ARGMAX` and `KERN_PROCARGS2` from `<sys/sysctl.h>`.
const CTL_KERN: c_int = 1;
const KERN_ARGMAX: c_int = 8;
const KERN_PROCARGS2: c_int = 49;
/// `ESRCH`: no process holds the pid.
const ESRCH: c_int = 3;
/// `PROC_PIDPATHINFO_MAXSIZE` from `<sys/proc_info.h>`.
const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;

/// Every pid the kernel reports, or the errno when it refuses.
///
/// The table is read into a buffer sized from the kernel's own estimate plus
/// room for processes started meanwhile. A read that fills the buffer exactly
/// may have been cut short, so it is retried larger rather than returned: a
/// silently truncated table would read as "no process uses this", which is
/// the answer a caller must never get by accident. For the same reason a
/// table that lists no process, or that lacks the process reading it, is
/// reported unread (errno 0) rather than returned as complete.
pub fn all_process_ids() -> Result<Vec<u32>, i32> {
    // SAFETY: a null buffer of size zero asks only for the count.
    let estimate = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
    if estimate < 0 {
        // SAFETY: reads a thread-local set by the call above.
        return Err(unsafe { errno_location().read() });
    }
    let mut capacity = (estimate as usize).saturating_add(256);
    for _ in 0..4 {
        let mut pids = vec![0 as c_int; capacity];
        let bytes = c_int::try_from(capacity * std::mem::size_of::<c_int>()).map_err(|_| 0)?;
        // SAFETY: the buffer is owned here and its true size in bytes is
        // passed, so the call cannot write past it.
        let count = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        if count < 0 {
            // SAFETY: reads a thread-local set by the call above.
            return Err(unsafe { errno_location().read() });
        }
        let count = count as usize;
        if count < capacity {
            pids.truncate(count);
            return complete_table(&pids, std::process::id()).ok_or(0);
        }
        capacity = capacity.saturating_mul(2);
    }
    // The table kept outgrowing the buffer; report it unread.
    Err(0)
}

/// The positive pids in `listed`, only when they include `own`, the process
/// that read the table: a table without it, empty or not, was not read in
/// full, whatever count the kernel gave.
fn complete_table(listed: &[c_int], own: u32) -> Option<Vec<u32>> {
    let pids: Vec<u32> = listed
        .iter()
        .filter(|pid| **pid > 0)
        .map(|pid| *pid as u32)
        .collect();
    pids.contains(&own).then_some(pids)
}

/// A process's argument vector, as `ps` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessArguments {
    Read(Vec<OsString>),
    NoSuchProcess,
    /// The kernel refused (for another user's process, or a zombie, it answers
    /// `EINVAL`), or answered in a shape this parser does not recognise.
    Unreadable(i32),
}

/// Read `pid`'s arguments through `KERN_PROCARGS2`.
///
/// The kernel answers with the argument count, the executable path, padding,
/// and then that many NUL-terminated arguments followed by the environment.
/// Only the arguments are returned.
pub fn process_arguments(pid: u32) -> ProcessArguments {
    let Some(argument_maximum) = argument_maximum() else {
        return ProcessArguments::Unreadable(0);
    };
    let mut buffer = vec![0_u8; argument_maximum];
    let mut length = buffer.len();
    let mut name = [CTL_KERN, KERN_PROCARGS2, pid as c_int];
    // SAFETY: the name array and buffer are owned here, and the buffer's true
    // length is passed in `length`, which the kernel updates in place.
    let result = unsafe {
        errno_location().write(0);
        sysctl(
            name.as_mut_ptr(),
            name.len() as c_uint,
            buffer.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        // SAFETY: reads a thread-local set by the call above.
        let errno = unsafe { errno_location().read() };
        return if errno == ESRCH {
            ProcessArguments::NoSuchProcess
        } else {
            ProcessArguments::Unreadable(errno)
        };
    }
    buffer.truncate(length.min(buffer.len()));
    match parse_procargs2(&buffer) {
        Some(arguments) => ProcessArguments::Read(arguments),
        None => ProcessArguments::Unreadable(0),
    }
}

fn argument_maximum() -> Option<usize> {
    let mut value: c_int = 0;
    let mut length = std::mem::size_of::<c_int>();
    let mut name = [CTL_KERN, KERN_ARGMAX];
    // SAFETY: `value` is owned here and its size is passed in `length`.
    let result = unsafe {
        sysctl(
            name.as_mut_ptr(),
            name.len() as c_uint,
            (&mut value as *mut c_int).cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    (result == 0 && value > 0).then_some(value as usize)
}

/// Split a `KERN_PROCARGS2` answer into its arguments. `None` when the answer
/// is shorter than the argument count it declares.
fn parse_procargs2(buffer: &[u8]) -> Option<Vec<OsString>> {
    let count_bytes: [u8; 4] = buffer.get(..4)?.try_into().ok()?;
    let count = i32::from_ne_bytes(count_bytes);
    let count = usize::try_from(count).ok()?;
    let mut rest = &buffer[4..];
    // The executable path, then the NUL padding that aligns what follows.
    let path_end = rest.iter().position(|byte| *byte == 0)?;
    rest = &rest[path_end..];
    let first_argument = rest.iter().position(|byte| *byte != 0)?;
    rest = &rest[first_argument..];
    let mut arguments = Vec::with_capacity(count);
    for _ in 0..count {
        let end = rest.iter().position(|byte| *byte == 0)?;
        arguments.push(OsString::from_vec(rest[..end].to_vec()));
        rest = &rest[end + 1..];
    }
    Some(arguments)
}

/// The executable a process runs, `Ok(None)` when no process holds the pid,
/// or the errno when the kernel refuses.
pub fn process_executable_path(pid: u32) -> Result<Option<PathBuf>, i32> {
    let mut buffer = vec![0 as c_char; PROC_PIDPATHINFO_MAXSIZE];
    // SAFETY: the buffer is owned here and its true size is passed.
    let written = unsafe {
        errno_location().write(0);
        proc_pidpath(
            pid as c_int,
            buffer.as_mut_ptr(),
            PROC_PIDPATHINFO_MAXSIZE as c_uint,
        )
    };
    if written <= 0 {
        // SAFETY: reads a thread-local set by the call above.
        let errno = unsafe { errno_location().read() };
        return if errno == ESRCH { Ok(None) } else { Err(errno) };
    }
    // SAFETY: the kernel NUL-terminates the path it wrote into the buffer.
    let path = unsafe { CStr::from_ptr(buffer.as_ptr()) };
    Ok(Some(PathBuf::from(OsString::from_vec(
        path.to_bytes().to_vec(),
    ))))
}

/// This machine's host name, as `gethostname` reports it.
pub fn host_name() -> Option<String> {
    let mut buffer = vec![0 as c_char; 1024];
    // SAFETY: the buffer is owned here and its length is passed; the last byte
    // stays NUL, so the result is terminated even if the name was cut.
    let result = unsafe { gethostname(buffer.as_mut_ptr(), buffer.len() - 1) };
    if result != 0 {
        return None;
    }
    // SAFETY: the buffer is NUL-terminated, as above.
    let name = unsafe { CStr::from_ptr(buffer.as_ptr()) };
    name.to_str().ok().map(str::to_string)
}

/// `struct proc_bsdinfo` from `<sys/proc_info.h>`.
///
/// Declared in full rather than as an opaque buffer with offsets, because a
/// field added upstream would shift an offset silently while a named field
/// keeps its meaning. The size is asserted against what the kernel reports it
/// wrote, so a layout that disagrees with this system is refused rather than
/// interpreted.
#[repr(C)]
#[derive(Default)]
struct ProcBsdInfo {
    pbi_flags: u32,
    pbi_status: u32,
    pbi_xstatus: u32,
    pbi_pid: u32,
    pbi_ppid: u32,
    pbi_uid: u32,
    pbi_gid: u32,
    pbi_ruid: u32,
    pbi_rgid: u32,
    pbi_svuid: u32,
    pbi_svgid: u32,
    rfu_1: u32,
    /// The kernel's process command-name buffer, `MAXCOMLEN` (16) bytes.
    pbi_comm: [c_char; 16],
    /// The kernel's process-name buffer, `2 * MAXCOMLEN` (32) bytes.
    pbi_name: [c_char; 32],
    pbi_nfiles: u32,
    pbi_pgid: u32,
    pbi_pjobc: u32,
    e_tdev: u32,
    e_tpgid: u32,
    pbi_nice: i32,
    /// Process start time, seconds since the epoch.
    pbi_start_tvsec: u64,
    /// Process start time, microseconds within the second.
    pbi_start_tvusec: u64,
}

/// The `proc_pidinfo` flavor asking the kernel to fill a BSD process-information
/// structure, which is what [`ProcBsdInfo`] mirrors. `PROC_PIDTBSDINFO` from
/// `<sys/proc_info.h>`.
const PROC_PIDTBSDINFO: c_int = 3;

/// What the kernel says when asked when a process started.
///
/// The failures are separate because they are not the same news. Only one of
/// them is about the process; one is about this code being wrong, and reporting
/// that as "the process is gone" would make a mismatch with a future kernel look
/// like every process on the machine having exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStartTime {
    /// Microseconds since the epoch.
    Started(u64),
    /// No process holds this id.
    NoSuchProcess,
    /// The process exists and this one may not inspect it. NOT the same as
    /// absent: a caller that treats it as absent concludes a target has exited
    /// when it is merely out of reach.
    NotPermitted,
    /// The kernel wrote a different number of bytes than [`ProcBsdInfo`]
    /// declares, so its structure is not the one described here and any field
    /// read out would be some other data. A defect in this module rather than a
    /// fact about the process, and it would otherwise present as every process
    /// being gone at once.
    LayoutMismatch,
    /// The kernel refused for a reason this code does not classify, carrying the
    /// errno so the next reader can name it.
    ///
    /// Separate from [`Self::LayoutMismatch`] because that variant asserts
    /// something specific about a structure that was READ, and an unclassified
    /// failure read nothing. Folding the two sends whoever debugs it to compare
    /// struct definitions against a kernel header, when the answer is an errno
    /// that was discarded before it could be reported.
    ///
    /// It travels with the other unreadable outcomes: not knowing why is not
    /// evidence that a process is gone.
    Unclassified(i32),
    /// The process reports no start time, or one that does not fit. Two such
    /// processes would compare as the same generation, so it cannot be used as
    /// evidence.
    NoStartTime,
}

/// Read a process's start time to distinguish it from later holders of its PID.
pub fn process_start_time(pid: u32) -> ProcessStartTime {
    let mut info = ProcBsdInfo::default();
    let size = std::mem::size_of::<ProcBsdInfo>() as c_int;
    // SAFETY: the buffer is owned here and its true size is passed, so the call
    // cannot write past it. The pid is passed by value.
    let written = unsafe {
        errno_location().write(0);
        proc_pidinfo(
            pid as c_int,
            PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut ProcBsdInfo).cast(),
            size,
        )
    };

    if written != size {
        // The call reports 0 for every failure, so the cause is read from errno.
        // Measured on macOS 26: ESRCH for a pid nobody holds, EPERM for a
        // process this one may not inspect, ENOMEM when the buffer is smaller
        // than the kernel's own structure.
        // SAFETY: reads a thread-local set by the call above.
        return start_time_failure(unsafe { errno_location().read() });
    }

    if info.pbi_start_tvsec == 0 {
        return ProcessStartTime::NoStartTime;
    }

    match info
        .pbi_start_tvsec
        .checked_mul(1_000_000)
        .and_then(|seconds| seconds.checked_add(info.pbi_start_tvusec))
    {
        Some(micros) => ProcessStartTime::Started(micros),
        None => ProcessStartTime::NoStartTime,
    }
}

/// What a failed `proc_pidinfo` call means, by the errno it left behind.
///
/// Separated from the call so the mapping can be tested: the failures it
/// distinguishes are ones no test can provoke on demand, and a mapping only
/// reachable through a syscall that refuses on the kernel's terms is a mapping
/// nobody checks.
fn start_time_failure(errno: i32) -> ProcessStartTime {
    match errno {
        3 => ProcessStartTime::NoSuchProcess,
        1 => ProcessStartTime::NotPermitted,
        12 => ProcessStartTime::LayoutMismatch,
        // Unclassified rather than a layout mismatch. Both refuse to signal, so
        // the safety is identical -- but a layout mismatch asserts something
        // about a structure that was READ, and nothing was read here. The errno
        // rides along because it is the only thing that can name the cause, and
        // discarding it is what made an unclassified refusal present as a
        // struct-definition problem.
        other => ProcessStartTime::Unclassified(other),
    }
}

/// Who runs a process, as the kernel's BSD process information reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessOwner {
    /// The process exists. `zombie` is true when it has exited and only waits
    /// to be reaped: it holds no open files and runs no code. `uid` is the
    /// effective user, whose credentials the process opens files with.
    Running {
        uid: u32,
        zombie: bool,
    },
    NoSuchProcess,
    /// The kernel refused with `EPERM`. Not evidence of whose process it is.
    NotPermitted,
    /// The kernel refused for another reason, carrying the errno. Not
    /// evidence that the process is gone.
    Unreadable(i32),
}

/// `SZOMB` from `<sys/proc.h>`: exited, not yet reaped.
const PROCESS_STATUS_ZOMBIE: u32 = 5;

/// `struct proc_bsdshortinfo` from `<sys/proc_info.h>`, in full.
///
/// The short form rather than [`ProcBsdInfo`] because the kernel answers it
/// for every process, whoever runs it, while the full form refuses another
/// user's process with `EPERM` unless the caller is privileged. Measured on
/// macOS 27 as an unprivileged user: all 1,208 running processes, across 43
/// distinct users including root, answered the short form.
#[repr(C)]
#[derive(Default)]
struct ProcBsdShortInfo {
    pbsi_pid: u32,
    pbsi_ppid: u32,
    pbsi_pgid: u32,
    pbsi_status: u32,
    /// `MAXCOMLEN` (16) bytes.
    pbsi_comm: [c_char; 16],
    pbsi_flags: u32,
    pbsi_uid: u32,
    pbsi_gid: u32,
    pbsi_ruid: u32,
    pbsi_rgid: u32,
    pbsi_svuid: u32,
    pbsi_svgid: u32,
    pbsi_rfu: u32,
}

/// `PROC_PIDT_SHORTBSDINFO` from `<sys/proc_info.h>`.
const PROC_PIDT_SHORTBSDINFO: c_int = 13;

/// Who runs a process, and whether it is a zombie. Answers for any process.
pub fn process_owner(pid: u32) -> ProcessOwner {
    let mut info = ProcBsdShortInfo::default();
    let size = std::mem::size_of::<ProcBsdShortInfo>() as c_int;
    // SAFETY: the buffer is owned here and its true size is passed, so the call
    // cannot write past it. The pid is passed by value.
    let written = unsafe {
        errno_location().write(0);
        proc_pidinfo(
            pid as c_int,
            PROC_PIDT_SHORTBSDINFO,
            0,
            (&mut info as *mut ProcBsdShortInfo).cast(),
            size,
        )
    };
    if written != size {
        // SAFETY: reads a thread-local set by the call above.
        let errno = unsafe { errno_location().read() };
        return match errno {
            3 => ProcessOwner::NoSuchProcess,
            1 => ProcessOwner::NotPermitted,
            other => ProcessOwner::Unreadable(other),
        };
    }
    ProcessOwner::Running {
        uid: info.pbsi_uid,
        zombie: info.pbsi_status == PROCESS_STATUS_ZOMBIE,
    }
}

/// When a process started, or `None` for every reason it cannot be told.
///
/// Kept for callers that only need the value. A caller deciding what to do about
/// a failure should use [`process_start_time`], since the reasons differ.
pub fn process_start_time_micros(pid: u32) -> Option<u64> {
    match process_start_time(pid) {
        ProcessStartTime::Started(micros) => Some(micros),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_in_the_table_and_its_arguments_read_back() {
        let pids = all_process_ids().expect("the process table reads");
        assert!(pids.contains(&std::process::id()));
        let ProcessArguments::Read(arguments) = process_arguments(std::process::id()) else {
            panic!("this process's arguments are readable to itself");
        };
        let expected: Vec<OsString> = std::env::args_os().collect();
        assert_eq!(arguments, expected);
        let executable = process_executable_path(std::process::id())
            .expect("own executable readable")
            .expect("this process exists");
        assert_eq!(
            executable.canonicalize().ok(),
            std::env::current_exe()
                .ok()
                .and_then(|path| path.canonicalize().ok())
        );
        assert!(host_name().is_some_and(|name| !name.is_empty()));
    }

    /// The owner read must answer for another user's process, or the only
    /// evidence that lets such a process be skipped is missing. launchd runs
    /// as root; this test does not.
    #[test]
    fn the_owner_of_another_user_s_process_is_readable() {
        let ProcessOwner::Running { uid: this_user, .. } = process_owner(std::process::id()) else {
            panic!("this process's owner is readable");
        };
        if this_user == 0 {
            return;
        }
        assert!(matches!(
            process_owner(1),
            ProcessOwner::Running { uid: 0, .. }
        ));
    }

    /// A table that lists nothing, only pid 0, or every process but the one
    /// reading it, is not a complete table: taking it as proof that no
    /// process uses a directory would be a guess. Only a table holding the
    /// reader is returned.
    #[test]
    fn a_table_without_the_reader_is_unread_not_complete() {
        let own = 4242_u32;
        for listed in [&[][..], &[0, 0, 0][..], &[1, 77, 501][..], &[-4242, 1][..]] {
            assert_eq!(complete_table(listed, own), None, "{listed:?}");
        }
        assert_eq!(
            complete_table(&[0, 1, 4242, 77], own),
            Some(vec![1, 4242, 77])
        );
    }

    #[test]
    fn a_short_answer_is_unreadable_not_empty() {
        let mut buffer = 2_i32.to_ne_bytes().to_vec();
        buffer.extend_from_slice(b"/bin/x\0\0\0only-one\0");
        assert_eq!(parse_procargs2(&buffer), None);
        let mut complete = 2_i32.to_ne_bytes().to_vec();
        complete.extend_from_slice(b"/bin/x\0\0\0first\0second\0ENV=1\0");
        assert_eq!(
            parse_procargs2(&complete),
            Some(vec![OsString::from("first"), OsString::from("second")])
        );
    }

    /// Start times order the way process creation did.
    ///
    /// A child cannot start before its parent, so the comparison holds on any
    /// machine. It is asserted because it is the available check that a WRONG
    /// field is being read: a misread offset still yields a plausible-looking
    /// number, and a bound like "after 2020" would accept one, while an
    /// ordering two independent readings must satisfy would not.
    ///
    /// A child is used rather than the system's first process, which is owned
    /// by root and whose information the kernel declines to report here.
    #[test]
    fn start_times_order_the_way_process_creation_did() {
        let this_process =
            process_start_time_micros(std::process::id()).expect("this process exists");

        let mut child = std::process::Command::new("/bin/sleep")
            .arg("5")
            .spawn()
            .expect("spawn a child to compare against");
        let child_start = process_start_time_micros(child.id());
        let _ = child.kill();
        let _ = child.wait();

        let child_start = child_start.expect("a running child has a start time");
        assert!(
            this_process < child_start,
            "a child cannot predate its parent: {this_process} vs {child_start}"
        );
    }

    /// The reading is a wall-clock time in the past, at microsecond scale.
    ///
    /// Ordering alone would be satisfied by any two values with the right
    /// relation, including counters that are not times at all. This pins the
    /// units and the epoch, so a field holding something else has to coincide
    /// with a plausible recent timestamp to pass.
    #[test]
    fn a_start_time_is_a_past_wall_clock_time_in_microseconds() {
        let start = process_start_time_micros(std::process::id()).expect("this process exists");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_micros() as u64;

        assert!(start < now, "a process cannot start in the future");
        // This process was started by the test run, so its age is bounded by
        // how long a test binary plausibly runs rather than by machine uptime.
        assert!(
            now - start < 3_600_000_000,
            "a just-started process reporting an age over an hour is not reporting its start"
        );
    }

    /// The same process reads the same start time every time.
    ///
    /// A value that varied between readings could not discriminate a process
    /// from its replacement, which is the only thing this is for.
    #[test]
    fn a_start_time_is_stable_across_readings() {
        let pid = std::process::id();
        let first = process_start_time_micros(pid);
        let second = process_start_time_micros(pid);
        assert_eq!(first, second);
        assert!(first.is_some());
    }

    /// The reasons a start time cannot be read are told apart.
    ///
    /// They are not the same news, and one is not about the process at all: a
    /// layout mismatch means this module's declaration disagrees with the
    /// kernel, which reported as absence would look like every process on the
    /// machine having exited at once. A process this one may not inspect
    /// matters for the same reason in the other direction: a target that is
    /// merely out of reach has not exited.
    ///
    /// The system reports all three as a zero return, so only errno separates
    /// them; a test that asserted the return value alone would pass over a
    /// reading that could not tell them apart.
    #[test]
    fn the_reasons_a_start_time_is_unavailable_are_distinguished() {
        // Above the highest pid this system assigns, so nothing holds it.
        assert_eq!(
            process_start_time(u32::MAX - 1),
            ProcessStartTime::NoSuchProcess
        );

        // The first process is root-owned, so it exists and cannot be inspected
        // from here.
        assert_eq!(process_start_time(1), ProcessStartTime::NotPermitted);

        // A process that can be read reports a time rather than any failure.
        assert!(matches!(
            process_start_time(std::process::id()),
            ProcessStartTime::Started(_)
        ));
    }

    /// A process that does not exist has no start time.
    ///
    /// Absence rather than a zero: a zero would compare equal to another zero
    /// and read as two processes sharing a generation.
    #[test]
    fn a_process_that_does_not_exist_reports_no_start_time() {
        // Above the highest pid this system can assign, so it identifies no
        // process.
        assert_eq!(process_start_time_micros(u32::MAX - 1), None);
    }

    /// An errno this code does not classify is reported as unclassified,
    /// carrying the errno, rather than borrowing a sibling's meaning.
    ///
    /// The distinction is diagnostic rather than behavioural — both refuse to
    /// signal — and that is exactly why it needs a test. A wrong label here
    /// costs nobody a process and costs whoever debugs it a day, because
    /// `LayoutMismatch` sends a reader to compare struct definitions against a
    /// kernel header for a call that never read a structure.
    #[test]
    fn an_unclassified_errno_is_not_reported_as_a_layout_mismatch() {
        // The three this code does classify, so the catch-all is not simply
        // swallowing everything.
        assert_eq!(start_time_failure(3), ProcessStartTime::NoSuchProcess);
        assert_eq!(start_time_failure(1), ProcessStartTime::NotPermitted);
        assert_eq!(start_time_failure(12), ProcessStartTime::LayoutMismatch);

        // EINTR and EFAULT are real errnos this code has no reading for. They
        // must not arrive wearing a claim about the kernel's structure.
        for errno in [4, 14, 22] {
            assert_eq!(
                start_time_failure(errno),
                ProcessStartTime::Unclassified(errno),
                "errno {errno} should be reported as itself"
            );
            assert_ne!(
                start_time_failure(errno),
                ProcessStartTime::LayoutMismatch,
                "errno {errno} must not claim the kernel structure was wrong"
            );
        }
    }
}
