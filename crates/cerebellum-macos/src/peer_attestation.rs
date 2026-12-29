//! Kernel-sourced socket peers and generation-bound running-code checks.
//!
//! Callers supply the host or server signing requirement from trusted
//! configuration, never from a frame or from the peer's own reported identity.

use crate::{
    audit_token_satisfies_requirement, code_satisfies_requirement, process_start_time,
    CodeSigningError, ProcessGeneration, ProcessStartTime, RequirementCheck,
};
use std::ffi::{c_int, c_void};
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::time::Duration;

// <sys/un.h>: the local-domain socket options are not SOL_SOCKET options.
const SOL_LOCAL: c_int = 0;
const LOCAL_PEERPID: c_int = 2;

extern "C" {
    fn getsockopt(
        socket: c_int,
        level: c_int,
        name: c_int,
        value: *mut c_void,
        size: *mut u32,
    ) -> c_int;
    fn getppid() -> c_int;
    fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, buffer: *mut c_void, size: c_int)
        -> c_int;
    static mach_task_self_: u32;
    fn task_info(task: u32, flavor: c_int, info: *mut c_int, count: *mut u32) -> c_int;
    // UNDECLARED SYSTEM CALL WRAPPER. libsystem_kernel exports it, but the
    // public SDK headers do not declare it. The prototype is from xnu's
    // bsd/sys/codesign.h. The kernel refuses a token whose pid version no
    // longer names the running process (ESRCH), so the flags it returns belong
    // to the same process image as the audit token.
    fn csops_audittoken(
        pid: c_int,
        ops: u32,
        useraddr: *mut c_void,
        usersize: usize,
        token: *const [u32; 8],
    ) -> c_int;
}

/// The main Google Chrome executable signed by Google's Developer ID.
/// Stock ad-hoc Chrome for Testing is not a production signing identity.
pub const CHROME_PARENT_REQUIREMENT: &str = "identifier \"com.google.Chrome\" \
     and anchor apple generic \
     and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
     and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
     and certificate leaf[subject.OU] = \"EQHXZ8M8AV\"";

/// The official Chrome for Testing version and platform whose loader hash is
/// pinned by the `chrome-for-testing-parent-probe` feature.
#[cfg(feature = "chrome-for-testing-parent-probe")]
pub const CHROME_FOR_TESTING_PARENT_PROBE_VERSION: &str = "155.0.8059.39 (mac-arm64)";

// The official Chrome for Testing loader is only linker/ad-hoc signed. Its
// cdhash pins that loader, but does NOT seal its dynamically loaded framework
// dependencies.
// The chrome-for-testing-parent-probe feature permits this weaker boundary only
// for an operator-approved test, and release-build.sh's signing-topology revision
// makes compilation reject the feature in shipped builds.
#[cfg(feature = "chrome-for-testing-parent-probe")]
const CHROME_FOR_TESTING_PARENT_PROBE_REQUIREMENT: &str =
    "cdhash H\"8f2a5ce4af6d1cd71fe66113dd809e4d106c3106\"";

/// Read the pid associated with a connected local socket by the kernel.
/// Works on both an accepted stream and a stream connected to a listener.
/// No pid supplied in the socket's payload is used.
pub fn local_socket_peer_pid(socket: &impl AsFd) -> io::Result<u32> {
    let mut pid: c_int = 0;
    let mut size = std::mem::size_of_val(&pid) as u32;
    // SAFETY: the borrowed descriptor stays live during the call; the output
    // buffer and its length have the pid_t and socklen_t layouts on macOS.
    let status = unsafe {
        getsockopt(
            socket.as_fd().as_raw_fd(),
            SOL_LOCAL,
            LOCAL_PEERPID,
            (&mut pid as *mut c_int).cast(),
            &mut size,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    if size != std::mem::size_of_val(&pid) as u32 || pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the kernel did not report a positive peer pid",
        ));
    }
    Ok(pid as u32)
}

/// Read the connected peer's kernel audit token, including its pid version.
/// Keep the full token when passing it to Security.framework; a PID alone
/// does not identify a process across exec or PID reuse.
///
/// On a socket pair the kernel reports the live token of whichever process
/// created the peer end or last did I/O on it, not of a process holding it.
/// After that process execs, the token names its new image.
pub fn local_socket_peer_audit_token(socket: &impl AsFd) -> io::Result<[u32; 8]> {
    const LOCAL_PEERTOKEN: c_int = 6;
    let mut token = [0u32; 8];
    let mut size = std::mem::size_of_val(&token) as u32;
    // SAFETY: Darwin returns an audit_token_t (eight u32s) at this socket
    // option, and the borrowed descriptor and sized output buffer are live.
    let status = unsafe {
        getsockopt(
            socket.as_fd().as_raw_fd(),
            SOL_LOCAL,
            LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    if size as usize != std::mem::size_of_val(&token) {
        return Err(io::Error::other("wrong LOCAL_PEERTOKEN size"));
    }
    Ok(token)
}

/// The process failed a code-signing requirement, or its pid and start time
/// could not be confirmed unchanged across the check.
#[derive(Debug)]
pub enum ProcessRequirementError {
    PeerPid(io::Error),
    StartTime(ProcessStartTime),
    CodeSigning(CodeSigningError),
    NotSatisfied(i32),
    ProcessChanged,
    ParentChanged,
    #[cfg(feature = "chrome-for-testing-parent-probe")]
    ProbeParentNotSatisfied {
        status: i32,
        required_version: &'static str,
    },
}

impl std::fmt::Display for ProcessRequirementError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PeerPid(error) => write!(formatter, "socket peer pid unavailable: {error}"),
            Self::StartTime(value) => write!(formatter, "process start time unavailable: {value:?}"),
            Self::CodeSigning(error) => write!(formatter, "running-code check failed: {error:?}"),
            Self::NotSatisfied(status) => write!(formatter, "running code does not satisfy the signing requirement ({status})"),
            Self::ProcessChanged => formatter.write_str("process generation changed during the signing check"),
            Self::ParentChanged => formatter.write_str("parent relationship changed during the signing check"),
            #[cfg(feature = "chrome-for-testing-parent-probe")]
            Self::ProbeParentNotSatisfied { status, required_version } => write!(formatter,
                "probe parent must be Chrome for Testing {required_version}; pinned running-code requirement failed ({status})"),
        }
    }
}

impl std::error::Error for ProcessRequirementError {}

/// Check a socket peer's running code against a trusted signing requirement.
/// The start time must remain readable and unchanged across the signature
/// check, so a later holder of the pid cannot satisfy it for the original peer.
/// This reports code identity only; callers still enforce socket uid and frame
/// admission, including the host's separate parent-check attestation.
///
/// It does not survive an exec: the pid and start time stay the same when a
/// process execs into the trusted image. A helper checking the module that
/// spawned it uses `parent_peer_satisfies_requirement` instead.
pub fn peer_satisfies_requirement(
    socket: &impl AsFd,
    requirement: &str,
    timeout: Duration,
) -> Result<ProcessGeneration, ProcessRequirementError> {
    let pid = local_socket_peer_pid(socket).map_err(ProcessRequirementError::PeerPid)?;
    process_requirement_with(
        pid,
        requirement,
        timeout,
        process_start_time,
        code_satisfies_requirement,
    )
}

/// Check the calling host's current parent before opening the bridge socket.
/// Both the parent's generation and the parent relationship must survive the
/// signature check; a host reparented after Chrome exits does not pass.
pub fn parent_satisfies_chrome_requirement(
    timeout: Duration,
) -> Result<ProcessGeneration, ProcessRequirementError> {
    current_parent_requirement(CHROME_PARENT_REQUIREMENT, timeout)
}

/// Check a pinned Chrome for Testing parent for a real-browser acceptance test.
/// Its ad-hoc loader hash is a weaker identity than the production Chrome
/// signature, so this function exists only with `chrome-for-testing-parent-probe`.
/// Compilation rejects that feature when release-build.sh supplies its signing
/// attestation. Different builds fail with the required version/platform named.
#[cfg(feature = "chrome-for-testing-parent-probe")]
pub fn parent_satisfies_chrome_for_testing_probe_requirement(
    timeout: Duration,
) -> Result<ProcessGeneration, ProcessRequirementError> {
    current_parent_requirement(CHROME_FOR_TESTING_PARENT_PROBE_REQUIREMENT, timeout)
        .map_err(probe_parent_error)
}

#[cfg(feature = "chrome-for-testing-parent-probe")]
fn probe_parent_error(error: ProcessRequirementError) -> ProcessRequirementError {
    match error {
        ProcessRequirementError::NotSatisfied(status) => {
            ProcessRequirementError::ProbeParentNotSatisfied {
                status,
                required_version: CHROME_FOR_TESTING_PARENT_PROBE_VERSION,
            }
        }
        other => other,
    }
}

fn current_parent_requirement(
    requirement: &str,
    timeout: Duration,
) -> Result<ProcessGeneration, ProcessRequirementError> {
    parent_requirement_with(
        || {
            // SAFETY: getppid has no arguments or borrowed memory.
            unsafe { getppid() as u32 }
        },
        |pid| {
            process_requirement_with(
                pid,
                requirement,
                timeout,
                process_start_time,
                code_satisfies_requirement,
            )
        },
    )
}

fn parent_requirement_with(
    mut parent: impl FnMut() -> u32,
    check: impl FnOnce(u32) -> Result<ProcessGeneration, ProcessRequirementError>,
) -> Result<ProcessGeneration, ProcessRequirementError> {
    let pid = parent();
    let generation = check(pid)?;
    if parent() != pid {
        return Err(ProcessRequirementError::ParentChanged);
    }
    Ok(generation)
}

/// Why a helper refused the module at the other end of its inherited socket.
#[derive(Debug)]
pub enum ParentPeerError {
    /// A process or socket reading failed.
    Reading(io::Error),
    /// The private process-identity reading did not have the expected layout.
    LayoutCanary,
    /// The kernel recorded no version for the process that spawned this one.
    NoOriginalParentVersion,
    /// The socket's peer is not this process's parent.
    NotTheParent,
    /// The parent has run exec since it spawned this process.
    ParentExecuted,
    /// The parent's running code was not signed with the hardened runtime.
    NotHardened,
    /// The kernel marked the parent's code as debugged.
    Debugged,
    /// The parent's signature permits a debugger to attach.
    GetTaskAllow,
    CodeSigning(CodeSigningError),
    NotSatisfied(i32),
    /// The parent relationship changed during the signing check.
    ParentChanged,
}

impl std::fmt::Display for ParentPeerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Reading(error) => write!(formatter, "process reading failed: {error}"),
            Self::LayoutCanary => formatter.write_str("process identity layout check failed"),
            Self::NoOriginalParentVersion => formatter.write_str("no original parent version"),
            Self::NotTheParent => formatter.write_str("the socket peer is not the parent"),
            Self::ParentExecuted => formatter.write_str("the parent ran exec after spawning"),
            Self::NotHardened => formatter.write_str("the parent lacks the hardened runtime"),
            Self::Debugged => formatter.write_str("the parent's code is marked as debugged"),
            Self::GetTaskAllow => formatter.write_str("the parent permits debugger attachment"),
            Self::CodeSigning(error) => write!(formatter, "running-code check failed: {error:?}"),
            Self::NotSatisfied(status) => write!(
                formatter,
                "the parent does not satisfy the signing requirement ({status})"
            ),
            Self::ParentChanged => {
                formatter.write_str("parent relationship changed during the signing check")
            }
        }
    }
}

impl std::error::Error for ParentPeerError {}

/// A helper's check that the module at the other end of its inherited socket
/// is the process that spawned it, still running the image it spawned from,
/// and that image satisfies `requirement`.
///
/// A pid and start time do not prove this: both survive exec, so a process
/// could hand one end of a socket pair to a child, spawn the helper on the
/// other end, exec into the trusted module and pass. Its pid version changes
/// on exec, and the kernel records the parent's pid version when it creates a
/// process. So all of these conditions must hold in one check:
/// - the socket's peer token names this process's parent pid;
/// - the token's pid version is the one the parent had when it spawned this
///   process, so the parent has not exec'd since;
/// - the kernel's code-signing flags for that same token show the hardened
///   runtime, no debugging, and no permission to attach a debugger later.
///   Security.framework can accept a correctly signed parent without these
///   protections;
/// - Security.framework accepts the code named by that same token;
/// - the parent pid is unchanged after that check.
///
/// A peer token naming any other process, such as a child that did the last
/// I/O on the module's end, fails the first part.
/// The requirement is built only after the private-layout and parent checks.
pub fn parent_peer_satisfies_requirement<R: AsRef<str>>(
    socket: &impl AsFd,
    requirement: impl FnOnce() -> Result<R, CodeSigningError>,
    timeout: Duration,
) -> Result<(), ParentPeerError> {
    parent_peer_check_with(
        || unique_identity(std::process::id()),
        own_audit_token,
        || {
            // SAFETY: getppid has no arguments or borrowed memory.
            unsafe { getppid() as u32 }
        },
        || local_socket_peer_audit_token(socket),
        code_status_flags,
        |token| audit_token_satisfies_requirement(token, requirement()?.as_ref(), timeout),
    )
}

// Code-signing status flags from xnu's osfmk/kern/cs_blobs.h.
const CS_OPS_STATUS: u32 = 0;
const CS_GET_TASK_ALLOW: u32 = 0x0000_0004;
const CS_RUNTIME: u32 = 0x0001_0000;
const CS_DEBUGGED: u32 = 0x1000_0000;

/// The kernel's code-signing status flags for the process image named by
/// `token`.
fn code_status_flags(token: [u32; 8]) -> io::Result<u32> {
    let mut flags = 0u32;
    // SAFETY: flags is writable for the size passed, and the token is a live
    // eight-word audit_token_t that the kernel only reads.
    let status = unsafe {
        csops_audittoken(
            token[TOKEN_PID] as c_int,
            CS_OPS_STATUS,
            (&raw mut flags).cast(),
            std::mem::size_of::<u32>(),
            &token,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(flags)
}

// audit_token_t: val[5] is the pid and val[7] the pid version.
const TOKEN_PID: usize = 5;
const TOKEN_PID_VERSION: usize = 7;

/// The fields of xnu's private `struct proc_uniqidentifierinfo` that the
/// parent check reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UniqueIdentity {
    /// Bytes the kernel returned; the struct is 56 bytes.
    size: usize,
    /// `p_idversion`: this process's pid version.
    pid_version: i32,
    /// `p_orig_ppidversion`: the parent's pid version when it created this
    /// process.
    original_parent_version: i32,
}

fn parent_peer_check_with(
    own_identity: impl FnOnce() -> io::Result<UniqueIdentity>,
    own_token: impl FnOnce() -> io::Result<[u32; 8]>,
    mut parent: impl FnMut() -> u32,
    peer_token: impl FnOnce() -> io::Result<[u32; 8]>,
    code_flags: impl FnOnce([u32; 8]) -> io::Result<u32>,
    check: impl FnOnce([u32; 8]) -> Result<RequirementCheck, CodeSigningError>,
) -> Result<(), ParentPeerError> {
    // The canary checks size and p_idversion against the public audit token.
    // It does not establish that byte 36 still holds p_orig_ppidversion:
    // revalidate that field on every supported macOS major version.
    let own = own_identity().map_err(ParentPeerError::Reading)?;
    let own_token = own_token().map_err(ParentPeerError::Reading)?;
    if own.size != UNIQUE_IDENTITY_SIZE
        || own.pid_version <= 0
        || own.pid_version as u32 != own_token[TOKEN_PID_VERSION]
    {
        return Err(ParentPeerError::LayoutCanary);
    }
    if own.original_parent_version <= 0 {
        return Err(ParentPeerError::NoOriginalParentVersion);
    }
    let parent_pid = parent();
    let token = peer_token().map_err(ParentPeerError::Reading)?;
    if token[TOKEN_PID] != parent_pid {
        return Err(ParentPeerError::NotTheParent);
    }
    if token[TOKEN_PID_VERSION] != own.original_parent_version as u32 {
        return Err(ParentPeerError::ParentExecuted);
    }
    // These flags decide before the signature is read. The signature read can
    // also fail for an unhardened parent, but whether it does depends on where
    // the parent's executable lives, so it is not a dependable refusal.
    let flags = code_flags(token).map_err(ParentPeerError::Reading)?;
    if flags & CS_RUNTIME == 0 {
        return Err(ParentPeerError::NotHardened);
    }
    if flags & CS_DEBUGGED != 0 {
        return Err(ParentPeerError::Debugged);
    }
    if flags & CS_GET_TASK_ALLOW != 0 {
        return Err(ParentPeerError::GetTaskAllow);
    }
    let result = check(token).map_err(ParentPeerError::CodeSigning)?;
    if parent() != parent_pid {
        return Err(ParentPeerError::ParentChanged);
    }
    match result {
        RequirementCheck::Satisfied => Ok(()),
        RequirementCheck::NotSatisfied(status) => Err(ParentPeerError::NotSatisfied(status)),
    }
}

// PRIVATE KERNEL INTERFACE. `proc_pidinfo` flavor 17,
// PROC_PIDUNIQIDENTIFIERINFO, returns xnu's `struct proc_uniqidentifierinfo`
// (bsd/sys/proc_info_private.h, formerly the PRIVATE part of
// bsd/sys/proc_info.h; filled by proc_piduniqidentifierinfo in
// bsd/kern/proc_info.c): uuid[16], p_uniqueid u64, p_puniqueid u64,
// p_idversion i32 at byte 32, p_orig_ppidversion i32 at byte 36, two reserved
// u64s; 56 bytes. The public SDK does not declare it. Measured on macOS 27.2.
// Revalidate this layout on each supported macOS major version; see the
// limits of the canary in `parent_peer_check_with`.
const PROC_PIDUNIQIDENTIFIERINFO: c_int = 17;
const UNIQUE_IDENTITY_SIZE: usize = 56;

fn unique_identity(pid: u32) -> io::Result<UniqueIdentity> {
    let mut buffer = [0u8; UNIQUE_IDENTITY_SIZE];
    // SAFETY: the buffer is writable for the size passed; the kernel writes at
    // most that many bytes and returns how many it wrote.
    let size = unsafe {
        proc_pidinfo(
            pid as c_int,
            PROC_PIDUNIQIDENTIFIERINFO,
            0,
            buffer.as_mut_ptr().cast(),
            UNIQUE_IDENTITY_SIZE as c_int,
        )
    };
    if size <= 0 {
        return Err(io::Error::last_os_error());
    }
    let field = |offset: usize| {
        i32::from_ne_bytes(
            buffer[offset..offset + 4]
                .try_into()
                .expect("four bytes inside the buffer"),
        )
    };
    Ok(UniqueIdentity {
        size: size as usize,
        pid_version: field(32),
        original_parent_version: field(36),
    })
}

fn own_audit_token() -> io::Result<[u32; 8]> {
    const TASK_AUDIT_TOKEN: c_int = 15;
    let mut token = [0u32; 8];
    let mut count: u32 = 8;
    // SAFETY: mach_task_self_ is this task's port name; the output buffer
    // holds TASK_AUDIT_TOKEN_COUNT (8) natural-sized words.
    let status = unsafe {
        task_info(
            mach_task_self_,
            TASK_AUDIT_TOKEN,
            token.as_mut_ptr().cast(),
            &mut count,
        )
    };
    if status != 0 || count != 8 {
        return Err(io::Error::other(format!(
            "task_info audit token failed ({status})"
        )));
    }
    Ok(token)
}

fn process_requirement_with(
    pid: u32,
    requirement: &str,
    timeout: Duration,
    mut start_time: impl FnMut(u32) -> ProcessStartTime,
    check: impl FnOnce(u32, &str, Duration) -> Result<RequirementCheck, CodeSigningError>,
) -> Result<ProcessGeneration, ProcessRequirementError> {
    let before = match start_time(pid) {
        ProcessStartTime::Started(micros) => micros,
        other => return Err(ProcessRequirementError::StartTime(other)),
    };
    let result = check(pid, requirement, timeout).map_err(ProcessRequirementError::CodeSigning)?;
    let after = match start_time(pid) {
        ProcessStartTime::Started(micros) => micros,
        other => return Err(ProcessRequirementError::StartTime(other)),
    };
    if after != before {
        return Err(ProcessRequirementError::ProcessChanged);
    }
    let generation = ProcessGeneration {
        pid,
        start_time_micros: before,
    };
    match result {
        RequirementCheck::Satisfied => Ok(generation),
        RequirementCheck::NotSatisfied(status) => {
            Err(ProcessRequirementError::NotSatisfied(status))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    const BOUND: Duration = Duration::from_secs(10);

    #[test]
    fn signature_check_is_bound_to_the_same_process_generation() {
        let mut times = [
            ProcessStartTime::Started(123),
            ProcessStartTime::Started(123),
        ]
        .into_iter();
        let result = process_requirement_with(
            42,
            "trusted requirement",
            BOUND,
            |pid| {
                assert_eq!(pid, 42);
                times.next().unwrap()
            },
            |pid, requirement, timeout| {
                assert_eq!(
                    (pid, requirement, timeout),
                    (42, "trusted requirement", BOUND)
                );
                Ok(RequirementCheck::Satisfied)
            },
        )
        .unwrap();
        assert_eq!(
            result,
            ProcessGeneration {
                pid: 42,
                start_time_micros: 123
            }
        );
        assert!(
            times.next().is_none(),
            "both start-time readings must happen"
        );
    }

    #[test]
    fn a_satisfied_signature_does_not_mask_pid_reuse() {
        let mut times = [
            ProcessStartTime::Started(123),
            ProcessStartTime::Started(456),
        ]
        .into_iter();
        assert!(matches!(
            process_requirement_with(
                42,
                "trusted",
                BOUND,
                |_| times.next().unwrap(),
                |_, _, _| Ok(RequirementCheck::Satisfied)
            ),
            Err(ProcessRequirementError::ProcessChanged)
        ));
    }

    #[test]
    fn unreadable_start_times_never_compare_as_the_same_generation() {
        for absent in [
            ProcessStartTime::NoSuchProcess,
            ProcessStartTime::NotPermitted,
            ProcessStartTime::LayoutMismatch,
            ProcessStartTime::Unclassified(5),
            ProcessStartTime::NoStartTime,
        ] {
            assert!(matches!(
                process_requirement_with(42, "trusted", BOUND, |_| absent,
                    |_, _, _| panic!("no signature check without an initial generation")),
                Err(ProcessRequirementError::StartTime(value)) if value == absent
            ));
            let mut times = [ProcessStartTime::Started(123), absent].into_iter();
            assert!(matches!(
                process_requirement_with(42, "trusted", BOUND, |_| times.next().unwrap(),
                    |_, _, _| Ok(RequirementCheck::Satisfied)),
                Err(ProcessRequirementError::StartTime(value)) if value == absent
            ));
        }
    }

    #[test]
    fn signature_check_errors_are_not_success() {
        assert!(matches!(
            process_requirement_with(
                42,
                "trusted",
                BOUND,
                |_| ProcessStartTime::Started(123),
                |_, _, _| Err(CodeSigningError::TimedOut)
            ),
            Err(ProcessRequirementError::CodeSigning(
                CodeSigningError::TimedOut
            ))
        ));
    }

    #[test]
    fn a_changed_parent_relationship_does_not_pass() {
        let mut parents = [42, 1].into_iter();
        assert!(matches!(
            parent_requirement_with(
                || parents.next().unwrap(),
                |pid| Ok(ProcessGeneration {
                    pid,
                    start_time_micros: 123
                })
            ),
            Err(ProcessRequirementError::ParentChanged)
        ));
    }

    #[test]
    fn a_stable_parent_relationship_returns_the_checked_generation() {
        let generation = parent_requirement_with(
            || 42,
            |pid| {
                Ok(ProcessGeneration {
                    pid,
                    start_time_micros: 123,
                })
            },
        )
        .unwrap();
        assert_eq!(
            generation,
            ProcessGeneration {
                pid: 42,
                start_time_micros: 123
            }
        );
    }

    #[test]
    fn a_non_chrome_parent_does_not_satisfy_the_browser_requirement() {
        assert!(matches!(
            parent_satisfies_chrome_requirement(BOUND),
            Err(ProcessRequirementError::NotSatisfied(_))
        ));
    }

    #[test]
    #[cfg(feature = "chrome-for-testing-parent-probe")]
    fn a_different_probe_parent_names_the_exact_required_cft_build() {
        let error = parent_satisfies_chrome_for_testing_probe_requirement(BOUND).unwrap_err();
        assert!(matches!(
            error,
            ProcessRequirementError::ProbeParentNotSatisfied {
                required_version: "155.0.8059.39 (mac-arm64)",
                ..
            }
        ));
        assert!(error.to_string().contains("155.0.8059.39 (mac-arm64)"));
        assert!(matches!(
            code_satisfies_requirement(
                std::process::id(),
                CHROME_FOR_TESTING_PARENT_PROBE_REQUIREMENT,
                BOUND
            ),
            Ok(RequirementCheck::NotSatisfied(_))
        ));
    }

    const OWN: UniqueIdentity = UniqueIdentity {
        size: UNIQUE_IDENTITY_SIZE,
        pid_version: 9,
        original_parent_version: 5,
    };

    fn token(pid: u32, pid_version: u32) -> [u32; 8] {
        let mut token = [0; 8];
        token[TOKEN_PID] = pid;
        token[TOKEN_PID_VERSION] = pid_version;
        token
    }

    fn parent_check(
        own: UniqueIdentity,
        parents: &[u32],
        peer: io::Result<[u32; 8]>,
        result: Result<RequirementCheck, CodeSigningError>,
    ) -> (Result<(), ParentPeerError>, bool) {
        parent_check_with_flags(own, parents, peer, Ok(CS_RUNTIME), result)
    }

    fn parent_check_with_flags(
        own: UniqueIdentity,
        parents: &[u32],
        peer: io::Result<[u32; 8]>,
        flags: io::Result<u32>,
        result: Result<RequirementCheck, CodeSigningError>,
    ) -> (Result<(), ParentPeerError>, bool) {
        let mut parents = parents.iter().copied();
        let mut checked = false;
        let outcome = parent_peer_check_with(
            || Ok(own),
            || Ok(token(1000, 9)),
            || parents.next().expect("parent read at most twice"),
            || peer,
            |token| {
                assert_eq!(token[TOKEN_PID], 42);
                flags
            },
            |token| {
                checked = true;
                assert_eq!(token[TOKEN_PID], 42);
                result
            },
        );
        (outcome, checked)
    }

    #[test]
    fn the_unchanged_parent_on_the_peer_end_passes_only_with_its_signature() {
        let ok = || Ok(RequirementCheck::Satisfied);
        assert!(matches!(
            parent_check(OWN, &[42, 42], Ok(token(42, 5)), ok()),
            (Ok(()), true)
        ));
        assert!(matches!(
            parent_check(
                OWN,
                &[42, 42],
                Ok(token(42, 5)),
                Ok(RequirementCheck::NotSatisfied(-67050))
            ),
            (Err(ParentPeerError::NotSatisfied(-67050)), true)
        ));
        assert!(matches!(
            parent_check(
                OWN,
                &[42, 42],
                Ok(token(42, 5)),
                Err(CodeSigningError::TimedOut)
            ),
            (
                Err(ParentPeerError::CodeSigning(CodeSigningError::TimedOut)),
                true
            )
        ));
    }

    #[test]
    fn a_parent_that_execd_a_non_parent_peer_or_a_new_parent_is_refused() {
        let ok = || Ok(RequirementCheck::Satisfied);
        // The parent's pid version moved on from the one recorded at spawn.
        assert!(matches!(
            parent_check(OWN, &[42, 42], Ok(token(42, 6)), ok()),
            (Err(ParentPeerError::ParentExecuted), false)
        ));
        // Another process, such as a child, did the last I/O on the peer end.
        assert!(matches!(
            parent_check(OWN, &[42, 42], Ok(token(43, 5)), ok()),
            (Err(ParentPeerError::NotTheParent), false)
        ));
        assert!(matches!(
            parent_check(OWN, &[42, 1], Ok(token(42, 5)), ok()),
            (Err(ParentPeerError::ParentChanged), true)
        ));
        assert!(matches!(
            parent_check(OWN, &[42], Err(io::Error::other("no peer")), ok()),
            (Err(ParentPeerError::Reading(_)), false)
        ));
    }

    #[test]
    fn the_private_identity_reading_must_pass_its_canary() {
        let ok = || Ok(RequirementCheck::Satisfied);
        for own in [
            UniqueIdentity { size: 48, ..OWN },
            UniqueIdentity { size: 64, ..OWN },
            UniqueIdentity {
                pid_version: 8,
                ..OWN
            },
            UniqueIdentity {
                pid_version: 0,
                ..OWN
            },
        ] {
            assert!(matches!(
                parent_check(own, &[], Ok(token(42, 5)), ok()),
                (Err(ParentPeerError::LayoutCanary), false)
            ));
        }
        for original_parent_version in [0, -1] {
            let own = UniqueIdentity {
                original_parent_version,
                ..OWN
            };
            assert!(matches!(
                parent_check(
                    own,
                    &[],
                    Ok(token(42, original_parent_version as u32)),
                    ok()
                ),
                (Err(ParentPeerError::NoOriginalParentVersion), false)
            ));
        }
        assert!(matches!(
            parent_peer_check_with(
                || Err(io::Error::other("unreadable")),
                || Ok(token(1000, 9)),
                || panic!("no parent read after a failed reading"),
                || panic!("no peer read after a failed reading"),
                |_| panic!("no flag read after a failed reading"),
                |_| panic!("no signature check after a failed reading"),
            ),
            Err(ParentPeerError::Reading(_))
        ));
    }

    /// The signature is not even read for a parent without the hardened
    /// runtime or with code the kernel marked as debugged.
    #[test]
    fn an_unhardened_or_debugged_parent_is_refused_before_its_signature_is_read() {
        let ok = || Ok(RequirementCheck::Satisfied);
        let parent = |flags| parent_check_with_flags(OWN, &[42], Ok(token(42, 5)), flags, ok());
        // Ad hoc and linker-signed, as Cargo leaves a test executable.
        assert!(matches!(
            parent(Ok(0x0002_0002)),
            (Err(ParentPeerError::NotHardened), false)
        ));
        assert!(matches!(
            parent(Ok(CS_RUNTIME | CS_DEBUGGED)),
            (Err(ParentPeerError::Debugged), false)
        ));
        assert!(matches!(
            parent(Err(io::Error::from_raw_os_error(3))),
            (Err(ParentPeerError::Reading(_)), false)
        ));
    }

    #[test]
    fn a_hardened_parent_that_permits_debugging_is_refused_before_its_signature_is_read() {
        assert!(matches!(
            parent_check_with_flags(
                OWN,
                &[42, 42],
                Ok(token(42, 5)),
                Ok(CS_RUNTIME | CS_GET_TASK_ALLOW),
                Ok(RequirementCheck::Satisfied),
            ),
            (Err(ParentPeerError::GetTaskAllow), false)
        ));
    }

    /// The live kernel readings agree with each other on this macOS: the
    /// private p_idversion matches the public audit token, and the kernel
    /// recorded a version for the process that started the test.
    #[test]
    fn this_macos_passes_the_identity_canary() {
        let own = unique_identity(std::process::id()).unwrap();
        let token = own_audit_token().unwrap();
        assert_eq!(own.size, UNIQUE_IDENTITY_SIZE);
        assert_eq!(own.pid_version as u32, token[TOKEN_PID_VERSION]);
        assert_eq!(token[TOKEN_PID], std::process::id());
        assert!(own.original_parent_version > 0);
    }

    /// Revalidate `csops_audittoken`, the private code-signing flag read, on
    /// every supported macOS major version on both Intel and Apple Silicon.
    /// A hardened live process must return flags. A token with a dead PID
    /// version must fail even when its PID still names a live process.
    #[test]
    fn this_macos_passes_the_audit_token_code_status_canary() {
        let mut peer = SocketPeer::start_with_runtime(true, NO_ENTITLEMENTS);
        let token = local_socket_peer_audit_token(&peer.stream).unwrap();
        assert_eq!(token[TOKEN_PID], peer.child.id());
        let flags = code_status_flags(token).unwrap();
        assert_ne!(flags & CS_RUNTIME, 0, "{flags:#x}");
        assert_eq!(flags & (CS_DEBUGGED | CS_GET_TASK_ALLOW), 0, "{flags:#x}");

        let mut stale_token = token;
        stale_token[TOKEN_PID_VERSION] = stale_token[TOKEN_PID_VERSION].wrapping_sub(1);
        assert!(code_status_flags(stale_token).is_err());
        assert!(code_status_flags(token).is_ok(), "fixture is still live");

        peer.child.kill().unwrap();
        peer.child.wait().unwrap();
        assert!(code_status_flags(token).is_err());
    }

    const NO_ENTITLEMENTS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict/></plist>
"#;
    const GET_TASK_ALLOW_ENTITLEMENTS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>com.apple.security.get-task-allow</key><true/></dict></plist>
"#;

    /// The get-task-allow refusal is checked against the kernel, not against
    /// a value the test shares with the code. A hardened copy signed with the
    /// entitlement must report bit 0x4 (xnu's CS_GET_TASK_ALLOW) and be
    /// refused; the same copy signed without it must pass the flag checks.
    /// Revalidate with the other code-status canaries on each macOS version.
    #[test]
    fn this_macos_reports_get_task_allow_and_the_parent_check_refuses_it() {
        let live_flags = |entitlements| {
            let peer = SocketPeer::start_with_runtime(true, entitlements);
            let peer_token = local_socket_peer_audit_token(&peer.stream).unwrap();
            assert_eq!(peer_token[TOKEN_PID], peer.child.id());
            code_status_flags(peer_token).unwrap()
        };
        let parent = |flags| {
            parent_check_with_flags(
                OWN,
                &[42, 42],
                Ok(token(42, 5)),
                Ok(flags),
                Ok(RequirementCheck::Satisfied),
            )
        };

        let debuggable = live_flags(GET_TASK_ALLOW_ENTITLEMENTS);
        assert_ne!(debuggable & 0x4, 0, "{debuggable:#x}");
        assert_ne!(debuggable & CS_RUNTIME, 0, "{debuggable:#x}");
        assert_eq!(debuggable & CS_DEBUGGED, 0, "{debuggable:#x}");
        assert!(matches!(
            parent(debuggable),
            (Err(ParentPeerError::GetTaskAllow), false)
        ));

        let plain = live_flags(NO_ENTITLEMENTS);
        assert_eq!(plain & 0x4, 0, "{plain:#x}");
        assert!(matches!(parent(plain), (Ok(()), true)));
    }

    /// The live flag reading works on this macOS. Cargo leaves this test
    /// executable without the hardened runtime, so a parent built the same way
    /// is refused.
    #[test]
    fn this_test_executable_reads_as_unhardened() {
        let flags = code_status_flags(own_audit_token().unwrap()).unwrap();
        assert_eq!(flags & CS_RUNTIME, 0, "{flags:#x}");
        assert_eq!(flags & CS_DEBUGGED, 0, "{flags:#x}");
    }

    #[test]
    fn a_non_socket_cannot_report_a_peer_pid() {
        let file = std::fs::File::open("/dev/null").unwrap();
        assert!(local_socket_peer_pid(&file).is_err());
    }

    /// An executable built by Cargo has no trusted signing credential. On
    /// Apple Silicon it has only the ad-hoc signature required to execute.
    /// The separate client process also distinguishes LOCAL_PEERPID from a
    /// mistaken getpid call; the client checks the listener's pid in turn.
    #[test]
    fn unsigned_socket_peer_is_refused() {
        let peer = SocketPeer::start();
        assert_eq!(
            local_socket_peer_pid(&peer.stream).unwrap(),
            peer.child.id()
        );
        let identity = crate::code_signing_identity(peer.child.id(), BOUND).unwrap();
        assert!(
            identity.team_id.is_none(),
            "the fixture must not have a trusted signer"
        );
        let host_requirement = "identifier \"ck-browser-native-host\" and anchor apple generic";
        assert!(
            matches!(
                peer_satisfies_requirement(&peer.stream, host_requirement, BOUND),
                Err(ProcessRequirementError::NotSatisfied(_))
            ),
            "an unsigned peer must not pass"
        );
        // The Chrome requirement is parsed by Security.framework too, not
        // merely compared as a string in a test double.
        assert!(matches!(
            peer_satisfies_requirement(&peer.stream, CHROME_PARENT_REQUIREMENT, BOUND),
            Err(ProcessRequirementError::NotSatisfied(_))
        ));
    }

    #[test]
    fn a_matching_peer_requirement_reports_its_kernel_generation() {
        #[cfg(target_arch = "x86_64")]
        if crate::pinned_executable::run_in_signed_copy(
            "peer_attestation::tests::a_matching_peer_requirement_reports_its_kernel_generation",
        ) {
            return;
        }
        let peer = SocketPeer::start();
        let requirement = crate::code_signing_identity(peer.child.id(), BOUND)
            .unwrap()
            .designated_requirement
            .expect("the ad-hoc fixture has a cdhash requirement");
        let generation = peer_satisfies_requirement(&peer.stream, &requirement, BOUND).unwrap();
        assert_eq!(generation.pid, peer.child.id());
        assert_eq!(
            ProcessStartTime::Started(generation.start_time_micros),
            process_start_time(peer.child.id())
        );
    }

    struct SocketPeer {
        stream: UnixStream,
        child: Child,
        directory: PathBuf,
    }

    impl SocketPeer {
        fn start() -> Self {
            Self::start_with_runtime(false, NO_ENTITLEMENTS)
        }

        /// `entitlements` is the plist signed into the hardened copy; it is
        /// unused when `hardened` is false.
        fn start_with_runtime(hardened: bool, entitlements: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            // A short path avoids sockaddr_un's small path limit on macOS.
            let directory = PathBuf::from(format!(
                "/tmp/ck-peer-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .unwrap();
            let socket_path = directory.join("socket");
            let listener = UnixListener::bind(&socket_path).unwrap();
            std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let mut executable = std::env::current_exe().unwrap();
            if hardened {
                let signed = directory.join("hardened-peer");
                std::fs::copy(&executable, &signed).unwrap();
                let plist = directory.join("entitlements.plist");
                std::fs::write(&plist, entitlements).unwrap();
                let output = Command::new("/usr/bin/codesign")
                    .args([
                        "--force",
                        "--sign",
                        "-",
                        "--options",
                        "runtime",
                        "--entitlements",
                    ])
                    .arg(&plist)
                    .arg(&signed)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "signing hardened peer failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                executable = signed;
            }
            let mut child = Command::new(executable)
                .args([
                    "--exact",
                    "peer_attestation::tests::socket_client_fixture",
                    "--ignored",
                ])
                .env("CK_PEER_TEST_SOCKET", &socket_path)
                .env("CK_PEER_TEST_SERVER_PID", std::process::id().to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let deadline = Instant::now() + BOUND;
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = std::fs::remove_dir_all(&directory);
                        panic!("fixture did not connect: {error}");
                    }
                }
            };
            stream.set_read_timeout(Some(BOUND)).unwrap();
            let mut peer = Self {
                stream,
                child,
                directory,
            };
            let mut ready = [0];
            peer.stream
                .read_exact(&mut ready)
                .expect("client checked the server's kernel peer pid");
            assert_eq!(ready, [1]);
            peer
        }
    }

    impl Drop for SocketPeer {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    #[test]
    #[ignore = "helper: invoked only as a scratch socket client subprocess"]
    fn socket_client_fixture() {
        let mut stream =
            UnixStream::connect(std::env::var_os("CK_PEER_TEST_SOCKET").unwrap()).unwrap();
        let server_pid: u32 = std::env::var("CK_PEER_TEST_SERVER_PID")
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(local_socket_peer_pid(&stream).unwrap(), server_pid);
        stream.write_all(&[1]).unwrap();
        stream.set_read_timeout(Some(BOUND * 4)).unwrap();
        let _ = stream.read(&mut [0]);
    }
}
