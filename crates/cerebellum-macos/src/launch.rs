//! Raw macOS process creation and executed-image readings.
//!
//! Policy does not live here. The functions accept an exact executable, argument
//! vector, environment, and descriptor set, then return process and code-signing
//! facts. Callers decide whether those facts authorize release.

use std::ffi::{c_char, c_int, c_short, c_void, CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

pub use crate::barred_cleanup::ProcessControlError;
use crate::barred_cleanup::{
    command_barred_target, kill_and_reap_unguarded_target, poll_by, Clock, GuardedCalls,
    GuardianCommand, TargetCalls,
};
use crate::{process_start_time, ProcessStartTime};

const POSIX_SPAWN_SETSIGDEF: c_short = 0x0004;
const POSIX_SPAWN_SETSIGMASK: c_short = 0x0008;
const POSIX_SPAWN_START_SUSPENDED: c_short = 0x0080;
const POSIX_SPAWN_CLOEXEC_DEFAULT: c_short = 0x4000;
const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 1;
/// Where the target's standard descriptors point. The file-actions object
/// copies the path, so it need not outlive the spawn.
const NULL_DEVICE: &std::ffi::CStr = c"/dev/null";
const F_DUPFD_CLOEXEC: c_int = 67;
const F_SETFD: c_int = 2;
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
const O_NONBLOCK: c_int = 0x0004;
const FD_CLOEXEC: c_int = 1;
// The value on Darwin. Declared here beside the other signal and fcntl
// constants rather than pulled from a crate, matching this module's existing
// practice of naming exactly the libc surface it uses.
const EINTR: c_int = 4;
/// Why a guardian exited, carried in its exit status.
///
/// The launcher cannot ask a dead guardian what happened, and a release that
/// fails with a broken pipe has already lost the answer. These make the exit
/// status the record instead. Offset by the signal-failure code when the
/// guardian could not signal the target at all.
///
/// Zero means the guardian carried out a command it was given -- release or
/// terminate. Both are normal, so neither is distinguished here: the code
/// answers "why did this guardian exit WITHOUT being commanded", which is the
/// question a launcher asks when it finds the pipe already closed.
const GUARDIAN_COMMANDED: c_int = 0;
const GUARDIAN_LAUNCHER_GONE: c_int = 101;
const GUARDIAN_UNKNOWN_COMMAND: c_int = 102;
const GUARDIAN_READ_FAILED: c_int = 103;
const GUARDIAN_SIGNAL_FAILED: c_int = 10;
const SIGCONT: c_int = 19;
const SIGKILL: c_int = 9;
#[cfg(test)]
const SIGTERM: c_int = 15;
#[cfg(test)]
const SIGUSR1: c_int = 30;
#[cfg(test)]
const SIGSTOP: c_int = 17;
#[cfg(test)]
const WUNTRACED: c_int = 2;
#[cfg(test)]
const SIG_BLOCK: c_int = 1;
#[cfg(test)]
const SIG_IGN: usize = 1;
#[cfg(test)]
const SIG_ERR: usize = usize::MAX;
const WNOHANG: c_int = 1;
#[cfg(test)]
const O_ACCMODE: c_int = 3;
const PROC_PIDLISTFDS: c_int = 1;
const CF_NUMBER_SINT32_TYPE: c_int = 3;
const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;

#[repr(C)]
struct CfDictionaryKeyCallbacks {
    version: isize,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
    hash: *const c_void,
}

#[repr(C)]
struct CfDictionaryValueCallbacks {
    version: isize,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ProcFdInfo {
    proc_fd: i32,
    proc_fdtype: u32,
}

type PosixSpawnAttr = *mut c_void;
type PosixSpawnFileActions = *mut c_void;
type SignalSet = u32;
type CfTypeRef = *const c_void;
type CfDictionaryRef = *const c_void;
type CfStringRef = *const c_void;
type SecCodeRef = *const c_void;

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecGuestAttributePid: CfStringRef;
    static kSecCodeInfoIdentifier: CfStringRef;
    static kSecCodeInfoUnique: CfStringRef;

    fn SecCodeCopyGuestWithAttributes(
        host: SecCodeRef,
        attributes: CfDictionaryRef,
        flags: u32,
        guest: *mut SecCodeRef,
    ) -> i32;
    fn SecCodeCheckValidity(code: SecCodeRef, flags: u32, requirement: *const c_void) -> i32;
    fn SecCodeCopySigningInformation(
        code: SecCodeRef,
        flags: u32,
        information: *mut CfDictionaryRef,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: CfDictionaryKeyCallbacks;
    static kCFTypeDictionaryValueCallBacks: CfDictionaryValueCallbacks;

    fn CFNumberCreate(allocator: *const c_void, ty: c_int, value: *const c_void) -> CfTypeRef;
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        count: isize,
        key_callbacks: *const CfDictionaryKeyCallbacks,
        value_callbacks: *const CfDictionaryValueCallbacks,
    ) -> CfDictionaryRef;
    fn CFDictionaryGetValue(dictionary: CfDictionaryRef, key: *const c_void) -> CfTypeRef;
    fn CFStringGetCString(
        string: CfStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> bool;
    fn CFDataGetLength(data: CfTypeRef) -> isize;
    fn CFDataGetBytePtr(data: CfTypeRef) -> *const u8;
    fn CFRelease(value: CfTypeRef);
}

extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn pipe(descriptors: *mut c_int) -> c_int;
    fn fork() -> c_int;
    fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buffer: *const c_void, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
    #[cfg(test)]
    fn flock(fd: c_int, operation: c_int) -> c_int;
    #[cfg(test)]
    fn pthread_sigmask(how: c_int, set: *const SignalSet, old_set: *mut SignalSet) -> c_int;
    #[cfg(test)]
    fn sigaddset(set: *mut SignalSet, signal: c_int) -> c_int;
    fn sigemptyset(set: *mut SignalSet) -> c_int;
    fn sigfillset(set: *mut SignalSet) -> c_int;
    #[cfg(test)]
    fn sigprocmask(how: c_int, set: *const SignalSet, old_set: *mut SignalSet) -> c_int;
    #[cfg(test)]
    fn signal(signal: c_int, handler: *const c_void) -> *const c_void;
    fn getdtablesize() -> c_int;
    fn kill(pid: c_int, signal: c_int) -> c_int;
    fn notify_is_valid_token(token: c_int) -> bool;
    /// The thread's `errno` location. Read directly because the safe wrapper
    /// allocates, and the one caller runs in a fork child where only
    /// async-signal-safe calls are permitted.
    fn __error() -> *mut c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(status: c_int) -> !;

    fn posix_spawn_file_actions_init(actions: *mut PosixSpawnFileActions) -> c_int;
    fn posix_spawn_file_actions_destroy(actions: *mut PosixSpawnFileActions) -> c_int;
    fn posix_spawn_file_actions_adddup2(
        actions: *mut PosixSpawnFileActions,
        source: c_int,
        target: c_int,
    ) -> c_int;
    fn posix_spawn_file_actions_addinherit_np(
        actions: *mut PosixSpawnFileActions,
        fd: c_int,
    ) -> c_int;
    fn posix_spawn_file_actions_addopen(
        actions: *mut PosixSpawnFileActions,
        fd: c_int,
        path: *const c_char,
        flags: c_int,
        mode: u16,
    ) -> c_int;
    fn posix_spawnattr_init(attributes: *mut PosixSpawnAttr) -> c_int;
    fn posix_spawnattr_destroy(attributes: *mut PosixSpawnAttr) -> c_int;
    fn posix_spawnattr_setflags(attributes: *mut PosixSpawnAttr, flags: c_short) -> c_int;
    fn posix_spawnattr_setsigdefault(
        attributes: *mut PosixSpawnAttr,
        signals: *const SignalSet,
    ) -> c_int;
    fn posix_spawnattr_setsigmask(
        attributes: *mut PosixSpawnAttr,
        signals: *const SignalSet,
    ) -> c_int;
    fn posix_spawn(
        pid: *mut c_int,
        path: *const c_char,
        actions: *const PosixSpawnFileActions,
        attributes: *const PosixSpawnAttr,
        argv: *const *mut c_char,
        environment: *const *mut c_char,
    ) -> c_int;

    fn proc_pidinfo(
        pid: c_int,
        flavor: c_int,
        arg: u64,
        buffer: *mut c_void,
        buffer_size: c_int,
    ) -> c_int;
}

/// The kernel generation that distinguishes a process from a later PID reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessGeneration {
    pub pid: u32,
    pub start_time_micros: u64,
}

/// Code-signing identity of the executable image currently mapped into a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutedImageIdentity {
    pub signing_identifier: String,
    pub unique_code_hash: String,
}

impl ExecutedImageIdentity {
    pub fn display_identity(&self) -> String {
        format!(
            "identifier={};cdhash={}",
            self.signing_identifier, self.unique_code_hash
        )
    }
}

/// Raw launch failures, without a browser policy interpretation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnError {
    InvalidExecutable,
    InvalidArgument,
    InvalidEnvironment,
    InvalidDescriptor,
    Pipe(io::ErrorKind),
    DuplicateDescriptor(io::ErrorKind),
    Fork(io::ErrorKind),
    Spawn(c_int),
    DeadlineExpired,
    TerminationUnproven,
    ResponsibilityDisclaimUnavailable,
    ProcessMissing,
    ProcessInspectionDenied,
    ProcessLayoutMismatch,
    /// The kernel refused to describe the process for a reason this code does
    /// not classify. Carries the errno, which is the only thing that can name
    /// it: without it a reader is left comparing struct definitions against a
    /// kernel header for a failure that never read a structure.
    ProcessInspectionFailed(i32),
    ProcessStartTimeMissing,
}

/// Failures while reading the mapped image's validated code-signing identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageIdentityError {
    NoSuchCode(i32),
    InvalidCode(i32),
    SigningInformation(i32),
    MissingSigningIdentifier,
    MissingUniqueCodeHash,
    InvalidSigningIdentifier,
}

/// Terminate a process only if it is still the exact generation named.
///
/// The caller supplies the generation it recorded when the process was trusted,
/// and this re-reads the kernel's start time immediately before signalling. A
/// pid alone is not identity: pids are reused, so signalling on a pid match
/// after a crash can kill an unrelated program that happens to hold that number
/// now — on a machine this module does not own.
///
/// Reports whether a signal was sent, so a caller can tell "the process was
/// gone" from "the process was replaced" from "it was terminated". An
/// unreadable start time is refused rather than treated as a mismatch, since
/// not knowing is not the same as knowing it differs.
///
/// Lives here because this crate is the only one permitted raw system calls,
/// and a caller that instead spawned `/bin/kill` would achieve the same effect
/// while stepping outside the boundary that makes such calls auditable.
pub fn terminate_exact_generation(
    generation: ProcessGeneration,
) -> Result<TerminationOutcome, ProcessControlError> {
    // Read the start time directly rather than through `verify_generation`,
    // which folds an unreadable reading into "changed". Here the difference
    // decides whether a signal is sent, and NOT KNOWING WHETHER THIS IS THE
    // SAME PROCESS MUST NOT READ AS KNOWING IT IS NOT: the first is a refusal,
    // the second would let a caller conclude the orphan is already gone.
    match process_start_time(generation.pid) {
        ProcessStartTime::Started(start) if start == generation.start_time_micros => {}
        ProcessStartTime::Started(_) | ProcessStartTime::NoSuchProcess => {
            return Ok(TerminationOutcome::AlreadyGoneOrReplaced)
        }
        // Every reading that is not an answer refuses to signal. Unclassified
        // joins them for the reason the others are here: not knowing why the
        // kernel refused is not evidence about which process holds this pid,
        // and a signal sent on that basis could land on a replacement.
        ProcessStartTime::NotPermitted
        | ProcessStartTime::LayoutMismatch
        | ProcessStartTime::Unclassified(_)
        | ProcessStartTime::NoStartTime => return Err(ProcessControlError::GenerationChanged),
    }

    if unsafe { kill(generation.pid as c_int, SIGKILL) } != 0 {
        // A signal that fails because the process left in the meantime is the
        // outcome we wanted, not a failure.
        return match process_start_time(generation.pid) {
            ProcessStartTime::Started(start) if start == generation.start_time_micros => {
                Err(ProcessControlError::Signal(io::ErrorKind::Other))
            }
            ProcessStartTime::Started(_) | ProcessStartTime::NoSuchProcess => {
                Ok(TerminationOutcome::AlreadyGoneOrReplaced)
            }
            _ => Err(ProcessControlError::Signal(io::ErrorKind::Other)),
        };
    }
    Ok(TerminationOutcome::Signalled)
}

/// What a generation-checked termination did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminationOutcome {
    /// The exact generation was signalled.
    Signalled,
    /// Nothing was signalled: that generation had already exited, or the pid
    /// now belongs to a different process.
    AlreadyGoneOrReplaced,
}

/// A target created in the suspended state with a death-pipe guardian.
///
/// `POSIX_SPAWN_START_SUSPENDED` stops the target after the kernel has installed
/// its executable image but before its first user-space instruction. That makes
/// the actual mapped image available to Security.framework without allowing the
/// browser to touch its profile. The launcher remains the target's parent so it
/// can reap every normal terminal path. A separate guardian blocks on a pipe
/// whose write end exists only in the launcher; EOF makes the guardian kill the
/// still-suspended target if the launcher dies before release.
pub struct BarredChild {
    generation: ProcessGeneration,
    guardian_pid: c_int,
    command: Option<OwnedFd>,
}

impl BarredChild {
    pub fn generation(&self) -> ProcessGeneration {
        self.generation
    }

    /// Give the desk probe's accomplice a copy of the guardian command pipe.
    /// Ordinary launchers must keep the release authority in `BarredChild`.
    #[cfg(feature = "desk-probe")]
    pub fn desk_probe_release_command(&self) -> Result<OwnedFd, SpawnError> {
        duplicate_descriptor(
            self.command
                .as_ref()
                .ok_or(SpawnError::InvalidDescriptor)?
                .as_raw_fd(),
        )
    }

    /// The exec attack replaces the owner; its stand-in must reap the guardian.
    #[cfg(feature = "desk-probe")]
    pub fn desk_probe_guardian_pid(&self) -> u32 {
        self.guardian_pid as u32
    }

    /// Release this exact generation once. The guardian resumes the target only
    /// after receiving the explicit byte; closing the descriptor means death,
    /// not success.
    ///
    /// If the guardian misses its deadline, the launcher attempts to stop
    /// both children. The guardian may already have resumed the target. A
    /// timeout never yields a released child or proves both were reaped.
    pub fn release(mut self) -> Result<ReleasedChild, ProcessControlError> {
        verify_generation(self.generation)?;
        let generation = self.generation;
        let result = command_barred_target(&mut self.guarded_calls(), GuardianCommand::Release);
        std::mem::forget(self);
        result.map(|()| ReleasedChild {
            generation,
            reap: ReapState::default(),
        })
    }

    /// Kill the barred target, then reap both processes owned by the launcher,
    /// within `BARRED_CLEANUP_BUDGET`. Any error leaves the cleanup unproven.
    pub fn terminate_and_reap(mut self) -> Result<(), ProcessControlError> {
        let result = self.terminate_inner();
        std::mem::forget(self);
        result
    }

    /// Takes the command pipe, so a handle is commanded at most once and a
    /// later drop spends no second budget.
    fn terminate_inner(&mut self) -> Result<(), ProcessControlError> {
        command_barred_target(&mut self.guarded_calls(), GuardianCommand::Terminate)
    }

    fn guarded_calls(&mut self) -> KernelGuardedCalls {
        KernelGuardedCalls {
            guardian_pid: self.guardian_pid,
            target: KernelTargetCalls(self.generation.pid as c_int),
            command: self.command.take(),
        }
    }
}

impl Drop for BarredChild {
    fn drop(&mut self) {
        let _ = self.terminate_inner();
    }
}

/// Ownership of a released target remains represented by this handle.
pub struct ReleasedChild {
    generation: ProcessGeneration,
    reap: ReapState,
}

/// A kernel exit observation for an owned child. Waiting does not reap it.
pub struct ChildExitWatch(Option<OwnedFd>);

impl ChildExitWatch {
    fn new(pid: u32) -> io::Result<Self> {
        use crate::kqueue::{
            kevent, kqueue, KernelEvent, EVFILT_PROC, EV_ADD, EV_ONESHOT, NOTE_EXIT,
        };
        // SAFETY: no inputs; on success the caller owns the returned descriptor.
        let queue = unsafe { kqueue() };
        if queue < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: kqueue handed this descriptor to us and it is open.
        let queue = unsafe { OwnedFd::from_raw_fd(queue) };
        // SAFETY: fcntl only changes descriptor inheritance on our own queue.
        if unsafe { fcntl(queue.as_raw_fd(), F_SETFD, FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let event = KernelEvent {
            ident: pid as usize,
            filter: EVFILT_PROC,
            flags: EV_ADD | EV_ONESHOT,
            fflags: NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: one readable change, no output events, and no wait.
        if unsafe {
            kevent(
                queue.as_raw_fd(),
                &event,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        } < 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(3) {
                // ESRCH: the child already exited.
                return Ok(Self(None));
            }
            return Err(error);
        }
        Ok(Self(Some(queue)))
    }

    /// Wait at most `timeout`. A timeout is not a process-exit event.
    pub fn wait(&self, timeout: std::time::Duration) -> io::Result<bool> {
        use crate::kqueue::{kevent, KernelEvent, Timespec, EVFILT_PROC, NOTE_EXIT};
        let Some(queue) = &self.0 else {
            return Ok(true);
        };
        let timeout = Timespec {
            seconds: isize::try_from(timeout.as_secs()).unwrap_or(isize::MAX),
            nanoseconds: timeout.subsec_nanos() as isize,
        };
        let mut event = std::mem::MaybeUninit::<KernelEvent>::uninit();
        // SAFETY: no changes; the event slot and timeout are valid for the call.
        match unsafe {
            kevent(
                queue.as_raw_fd(),
                std::ptr::null(),
                0,
                event.as_mut_ptr(),
                1,
                &timeout,
            )
        } {
            -1 => Err(io::Error::last_os_error()),
            0 => Ok(false),
            _ => {
                // SAFETY: kevent returned an event and initialized the slot.
                let event = unsafe { event.assume_init() };
                Ok(event.filter == EVFILT_PROC && event.fflags & NOTE_EXIT != 0)
            }
        }
    }
}

#[cfg(test)]
#[test]
fn child_exit_watch_times_out_then_observes_exit_without_reaping() {
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let mut child = Command::new("/bin/sh")
        .args(["-c", "read -r line; exit 7"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let watch = ChildExitWatch::new(child.id()).unwrap();
    assert!(!watch.wait(Duration::ZERO).unwrap());
    drop(child.stdin.take());
    assert!(watch.wait(Duration::from_secs(2)).unwrap());
    assert_eq!(child.wait().unwrap().code(), Some(7));
}

impl ReleasedChild {
    pub fn generation(&self) -> ProcessGeneration {
        self.generation
    }

    /// Observe the owned child independently of any pipes it inherited.
    pub fn watch_exit(&self) -> io::Result<ChildExitWatch> {
        if self.reap.reaped {
            return Ok(ChildExitWatch(None));
        }
        ChildExitWatch::new(self.generation.pid)
    }

    /// Reap an exited child without waiting; the returned value is its raw
    /// `waitpid` status. The handle still owns a running child.
    pub fn try_wait_status(&mut self) -> Option<i32> {
        if self.reap.reaped {
            return None;
        }
        let pid = self.generation.pid as c_int;
        let mut status = 0;
        // SAFETY: waitpid only observes/reaps our child and writes a c_int.
        if unsafe { waitpid(pid, &mut status, WNOHANG) } == pid {
            self.reap.reaped = true;
            Some(status)
        } else {
            None
        }
    }

    /// Block until the target exits, then reap it in the launcher.
    ///
    /// A deliberate wait with no bound of its own. The ability helper's
    /// teardown waits here on a helper that may still be running and bounds the
    /// wait from outside, killing the helper when its own timer runs out. A
    /// caller that has already seen the target exit, such as the browser
    /// launch and session paths, uses `reap_exited` instead, which cannot block.
    /// If this wait fails, dropping the handle still runs the bounded cleanup.
    pub fn wait(mut self) -> Result<(), ProcessControlError> {
        let result = wait_for_pid(self.generation.pid as c_int);
        if result.is_ok() {
            self.reap.reaped = true;
        }
        result
    }

    /// Reap a target whose exit the caller has already observed.
    ///
    /// This never signals and never blocks in `waitpid`: it polls the owned pid
    /// with `WNOHANG` until `RELEASED_CHILD_CLEANUP_BUDGET` runs out, which
    /// covers the short gap between the kernel announcing an exit and the
    /// zombie becoming reapable. A target that is still running when the budget
    /// ends is reported as `Reap(TimedOut)` and left unreaped; dropping the
    /// handle afterwards does not signal or wait again. Use `wait` only where
    /// waiting for a running target to exit is the point.
    pub fn reap_exited(mut self) -> Result<(), ProcessControlError> {
        self.reap
            .reap_exited(&mut KernelChildCalls(self.generation))
    }

    /// Terminate only if the PID still names the released generation, then reap
    /// the launcher's direct child within `RELEASED_CHILD_CLEANUP_BUDGET`.
    ///
    /// Any failure here is final for this handle: dropping it afterwards does
    /// not signal or wait again.
    pub fn terminate_and_reap(mut self) -> Result<(), ProcessControlError> {
        self.reap.terminate(&mut KernelChildCalls(self.generation))
    }
}

impl Drop for ReleasedChild {
    fn drop(&mut self) {
        self.reap
            .drop_cleanup(&mut KernelChildCalls(self.generation));
    }
}

/// The longest one cleanup of a released child may spend reaping it.
///
/// The caller is usually holding something until cleanup ends, such as a
/// profile slot, so a child that will not exit must not hold it forever.
/// After a `SIGKILL` the kernel normally makes the child reapable within
/// milliseconds; the budget only bounds the case where it does not.
const RELEASED_CHILD_CLEANUP_BUDGET: Duration = Duration::from_secs(2);

/// What the kernel says now holds a released child's pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenerationReading {
    /// The recorded generation still holds the pid.
    Exact,
    /// No process holds the pid: the child has exited and is at most a zombie
    /// waiting for this launcher to reap it.
    Absent,
    /// A different process holds the pid, so the child was reaped by someone
    /// else and the pid may now belong to another child of this launcher.
    Replaced,
    /// The start time could not be read, so nothing is known about the pid.
    Unreadable,
}

/// The kernel calls that cleaning up one released child makes.
///
/// A seam so tests can make each call stall, fail or be interrupted on demand,
/// which a real child cannot be made to do reliably.
trait OwnedChildCalls: Clock {
    fn read_generation(&mut self) -> GenerationReading;
    /// Send `SIGKILL` to the owned pid.
    fn send_kill(&mut self) -> Result<(), io::ErrorKind>;
    /// One `waitpid(pid, WNOHANG)`: `Ok(true)` when it reaped the child,
    /// `Ok(false)` when the child has not exited yet.
    fn try_reap(&mut self) -> Result<bool, io::ErrorKind>;
}

/// The real kernel calls, made on one released child's pid.
struct KernelChildCalls(ProcessGeneration);

impl OwnedChildCalls for KernelChildCalls {
    fn read_generation(&mut self) -> GenerationReading {
        match process_start_time(self.0.pid) {
            ProcessStartTime::Started(start) if start == self.0.start_time_micros => {
                GenerationReading::Exact
            }
            ProcessStartTime::Started(_) => GenerationReading::Replaced,
            ProcessStartTime::NoSuchProcess => GenerationReading::Absent,
            ProcessStartTime::NotPermitted
            | ProcessStartTime::LayoutMismatch
            | ProcessStartTime::Unclassified(_)
            | ProcessStartTime::NoStartTime => GenerationReading::Unreadable,
        }
    }

    fn send_kill(&mut self) -> Result<(), io::ErrorKind> {
        // Callers send this only right after reading the exact generation.
        send_sigkill(self.0.pid as c_int)
    }

    fn try_reap(&mut self) -> Result<bool, io::ErrorKind> {
        try_reap_pid(self.0.pid as c_int).map(|status| status.is_some())
    }
}

impl Clock for KernelChildCalls {
    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// The real kernel calls on a barred target, the launcher's suspended direct
/// child, before any guardian watches it or apart from its guardian.
struct KernelTargetCalls(c_int);

impl TargetCalls for KernelTargetCalls {
    fn kill_target(&mut self) -> Result<(), io::ErrorKind> {
        send_sigkill(self.0)
    }

    fn try_reap_target(&mut self) -> Result<bool, io::ErrorKind> {
        try_reap_pid(self.0).map(|status| status.is_some())
    }
}

impl Clock for KernelTargetCalls {
    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// The real kernel calls on a barred target, its guardian, and the command
/// pipe to that guardian. Both children are this launcher's direct children.
struct KernelGuardedCalls {
    guardian_pid: c_int,
    target: KernelTargetCalls,
    command: Option<OwnedFd>,
}

impl GuardedCalls for KernelGuardedCalls {
    fn holds_command(&self) -> bool {
        self.command.is_some()
    }

    fn write_command(&mut self, byte: u8) -> Result<(), io::ErrorKind> {
        let Some(command) = &self.command else {
            return Err(io::ErrorKind::BrokenPipe);
        };
        // SAFETY: one byte from this frame, written to a descriptor this
        // value owns and keeps open for the call.
        match unsafe { write(command.as_raw_fd(), (&byte as *const u8).cast(), 1) } {
            1 => Ok(()),
            -1 => Err(io::Error::last_os_error().kind()),
            _ => Err(io::ErrorKind::WriteZero),
        }
    }

    fn close_command(&mut self) {
        self.command = None;
    }

    fn try_reap_guardian(&mut self) -> Result<Option<c_int>, io::ErrorKind> {
        try_reap_pid(self.guardian_pid)
    }

    fn kill_guardian(&mut self) -> Result<(), io::ErrorKind> {
        send_sigkill(self.guardian_pid)
    }
}

impl TargetCalls for KernelGuardedCalls {
    fn kill_target(&mut self) -> Result<(), io::ErrorKind> {
        self.target.kill_target()
    }

    fn try_reap_target(&mut self) -> Result<bool, io::ErrorKind> {
        self.target.try_reap_target()
    }
}

impl Clock for KernelGuardedCalls {
    fn now(&mut self) -> Instant {
        self.target.now()
    }

    fn pause(&mut self, duration: Duration) {
        self.target.pause(duration);
    }
}

/// Send `SIGKILL` to one PID, never a group: callers pass only a positive PID
/// of their own unreaped child.
fn send_sigkill(pid: c_int) -> Result<(), io::ErrorKind> {
    if pid <= 0 {
        return Err(io::ErrorKind::InvalidInput);
    }
    // SAFETY: a plain pid and signal are passed by value.
    if unsafe { kill(pid, SIGKILL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error().kind())
    }
}

/// One `waitpid(pid, WNOHANG)`: the raw status when it reaped the child,
/// `None` while the child is still running.
fn try_reap_pid(pid: c_int) -> Result<Option<c_int>, io::ErrorKind> {
    if pid <= 0 {
        return Err(io::ErrorKind::InvalidInput);
    }
    let mut status = 0;
    // SAFETY: waitpid only observes or reaps this launcher's own child and
    // writes one c_int; WNOHANG makes it return at once.
    match unsafe { waitpid(pid, &mut status, WNOHANG) } {
        reaped if reaped == pid => Ok(Some(status)),
        0 => Ok(None),
        -1 => Err(io::Error::last_os_error().kind()),
        _ => Err(io::ErrorKind::Other),
    }
}

/// Whether a released child has been reaped, and whether its one cleanup
/// attempt has been used up.
#[derive(Debug, Default)]
struct ReapState {
    reaped: bool,
    /// Set by the first bounded reap or termination, whatever its result,
    /// so a failed or timed-out attempt is not followed by a second budget
    /// when the handle is dropped.
    cleanup_spent: bool,
}

impl ReapState {
    fn reap_exited(&mut self, calls: &mut impl OwnedChildCalls) -> Result<(), ProcessControlError> {
        self.cleanup_spent = true;
        if self.reaped {
            return Ok(());
        }
        let deadline = calls.now() + RELEASED_CHILD_CLEANUP_BUDGET;
        let result = reap_by(calls, deadline);
        self.reaped = result.is_ok();
        result
    }

    fn terminate(&mut self, calls: &mut impl OwnedChildCalls) -> Result<(), ProcessControlError> {
        self.cleanup_spent = true;
        if self.reaped {
            // An already reaped child no longer owns its pid, so there is
            // nothing this handle may signal.
            return Err(ProcessControlError::GenerationChanged);
        }
        let (result, reaped) = terminate_then_reap(calls);
        self.reaped = reaped;
        result
    }

    fn drop_cleanup(&mut self, calls: &mut impl OwnedChildCalls) {
        if self.reaped || self.cleanup_spent {
            return;
        }
        self.cleanup_spent = true;
        self.reaped = terminate_then_reap(calls).1;
    }
}

/// Kill the released child if its exact generation still holds the pid, then
/// reap it by one deadline. Returns the result and whether the child was
/// reaped, which can be true even when the result is an error.
///
/// Nothing is signalled unless the generation reads as exact. When it cannot
/// be read, or the signal is refused, the child may still be running, so it
/// gets one non-blocking reap attempt and no wait.
fn terminate_then_reap(
    calls: &mut impl OwnedChildCalls,
) -> (Result<(), ProcessControlError>, bool) {
    let deadline = calls.now() + RELEASED_CHILD_CLEANUP_BUDGET;
    match calls.read_generation() {
        GenerationReading::Exact => match calls.send_kill() {
            Ok(()) => {
                let result = reap_by(calls, deadline);
                let reaped = result.is_ok();
                (result, reaped)
            }
            Err(kind) => (
                Err(ProcessControlError::Signal(kind)),
                calls.try_reap() == Ok(true),
            ),
        },
        // The child has already exited, so reaping it waits on no live process.
        // Still reported as a changed generation, because it was not this call
        // that ended it.
        GenerationReading::Absent => {
            let reaped = reap_by(calls, deadline).is_ok();
            (Err(ProcessControlError::GenerationChanged), reaped)
        }
        // Not even a non-blocking reap: the pid may now name a different child
        // of this launcher, and reaping that one would take its exit status
        // from whoever owns it.
        GenerationReading::Replaced => (Err(ProcessControlError::GenerationChanged), false),
        GenerationReading::Unreadable => (
            Err(ProcessControlError::GenerationChanged),
            calls.try_reap() == Ok(true),
        ),
    }
}

/// Reap the owned pid with `WNOHANG` until it is reaped or `deadline` passes.
///
/// Makes at least one attempt even when the deadline has already passed. An
/// interrupted attempt is retried at once, but only after checking the
/// deadline, so a stream of interruptions cannot extend the wait.
fn reap_by(calls: &mut impl OwnedChildCalls, deadline: Instant) -> Result<(), ProcessControlError> {
    poll_by(calls, deadline, |calls| {
        calls.try_reap().map(|reaped| reaped.then_some(()))
    })
    .map_err(ProcessControlError::Reap)
}

/// Spawn an executable suspended before its first user-space instruction.
///
/// The target receives `/dev/null` on descriptors 0 (read-only), 1 and 2
/// (write-only), and the two CDP descriptors mapped to Chromium's fixed
/// descriptors 3 and 4. It does not inherit this process's standard streams:
/// the daemon captures this module's stderr into a file that must stay empty
/// unless this module itself printed, and a browser's own logging (which can
/// carry page-derived text) would otherwise land there.
/// `POSIX_SPAWN_CLOEXEC_DEFAULT` closes every other descriptor rather than
/// relying on unrelated code to have marked its descriptors close-on-exec. Its
/// signal mask starts empty and all inherited ignored dispositions start at
/// their defaults.
pub fn spawn_barred(
    executable: &Path,
    arguments: &[OsString],
    environment: &[(OsString, OsString)],
    cdp_command_read_fd: RawFd,
    cdp_response_write_fd: RawFd,
) -> Result<BarredChild, SpawnError> {
    spawn_barred_with_responsibility(
        executable,
        arguments,
        environment,
        cdp_command_read_fd,
        cdp_response_write_fd,
        true,
    )
}

/// Create a suspended child only while the caller's deadline permits it.
/// If the synchronous spawn or process start-time read returns late, reap before
/// returning the refusal. The target never runs a user-space instruction.
pub fn spawn_barred_until(
    executable: &Path,
    arguments: &[OsString],
    environment: &[(OsString, OsString)],
    cdp_command_read_fd: RawFd,
    cdp_response_write_fd: RawFd,
    deadline: Instant,
) -> Result<BarredChild, SpawnError> {
    spawn_barred_impl(
        executable,
        arguments,
        environment,
        cdp_command_read_fd,
        cdp_response_write_fd,
        SpawnBarrier {
            disclaim: true,
            channel: ChannelMode::Cdp,
            deadline: Some(deadline),
        },
    )
}

fn spawn_barred_with_responsibility(
    executable: &Path,
    arguments: &[OsString],
    environment: &[(OsString, OsString)],
    cdp_command_read_fd: RawFd,
    cdp_response_write_fd: RawFd,
    disclaim: bool,
) -> Result<BarredChild, SpawnError> {
    spawn_barred_impl(
        executable,
        arguments,
        environment,
        cdp_command_read_fd,
        cdp_response_write_fd,
        SpawnBarrier {
            disclaim,
            channel: ChannelMode::Cdp,
            deadline: None,
        },
    )
}

/// The barred browser protocol reserves stdin for /dev/null. This minimal
/// variant maps its command pipe to stdin instead, leaving stdout and stderr
/// silent and retaining the guardian, kernel generation and responsibility
/// disclaim. It does not inherit any daemon credentials or environment.
pub fn spawn_barred_stdin(
    executable: &Path,
    arguments: &[OsString],
) -> Result<(BarredChild, OwnedFd), SpawnError> {
    let (read, write) = create_pipe()?;
    let (unused_read, unused_write) = create_pipe()?;
    let child = spawn_barred_impl(
        executable,
        arguments,
        &[],
        read.as_raw_fd(),
        unused_write.as_raw_fd(),
        SpawnBarrier {
            disclaim: true,
            channel: ChannelMode::Stdin,
            deadline: None,
        },
    )?;
    drop((read, unused_read, unused_write));
    Ok((child, write))
}

/// Cursor-helper command pipe on stdin and a private reply pipe on fd 4.
/// Standard output/error remain /dev/null; no daemon descriptors are inherited.
pub fn spawn_barred_cursor(
    executable: &Path,
    arguments: &[OsString],
) -> Result<(BarredChild, OwnedFd, OwnedFd), SpawnError> {
    let (read, write) = create_pipe()?;
    // Queries must never wait for pipe space.
    let flags = unsafe { fcntl(write.as_raw_fd(), F_GETFL) };
    if flags < 0 || unsafe { fcntl(write.as_raw_fd(), F_SETFL, flags | O_NONBLOCK) } < 0 {
        return Err(SpawnError::Pipe(io::Error::last_os_error().kind()));
    }
    let (reply_read, reply_write) = create_pipe()?;
    let child = spawn_barred_impl(
        executable,
        arguments,
        &[],
        read.as_raw_fd(),
        reply_write.as_raw_fd(),
        SpawnBarrier {
            disclaim: true,
            channel: ChannelMode::Stdin,
            deadline: None,
        },
    )?;
    Ok((child, write, reply_read))
}

/// One unnamed socket pair, with only the helper's end inherited on fd 3.
/// The helper starts disclaimed and suspended, with an empty environment and
/// all standard streams on /dev/null. Verify its mapped image before release
/// and before sending any request through the returned launcher end.
pub fn spawn_barred_socket(
    executable: &Path,
    arguments: &[OsString],
) -> Result<(BarredChild, std::os::unix::net::UnixStream), SpawnError> {
    // macOS has no SOCK_CLOEXEC (socketpair refuses the flag with
    // EPROTONOSUPPORT), so std marks both ends close-on-exec just after
    // creating them. A concurrent spawn without close-on-exec-by-default can
    // retain either end through exec. A passive holder can delay EOF; one
    // that uses the descriptor can also read or inject bytes on the stream.
    // A fork that never execs can inherit even close-on-exec descriptors.
    let (launcher, helper) =
        std::os::unix::net::UnixStream::pair().map_err(|error| SpawnError::Pipe(error.kind()))?;
    let child = spawn_barred_impl(
        executable,
        arguments,
        &[],
        helper.as_raw_fd(),
        helper.as_raw_fd(),
        SpawnBarrier {
            disclaim: true,
            channel: ChannelMode::Socket,
            deadline: None,
        },
    )?;
    Ok((child, launcher))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChannelMode {
    Cdp,
    Stdin,
    Socket,
}

struct SpawnBarrier {
    disclaim: bool,
    channel: ChannelMode,
    deadline: Option<Instant>,
}

fn spawn_barred_impl(
    executable: &Path,
    arguments: &[OsString],
    environment: &[(OsString, OsString)],
    cdp_command_read_fd: RawFd,
    cdp_response_write_fd: RawFd,
    barrier: SpawnBarrier,
) -> Result<BarredChild, SpawnError> {
    let SpawnBarrier {
        disclaim,
        channel,
        deadline,
    } = barrier;
    if !executable.is_absolute() {
        return Err(SpawnError::InvalidExecutable);
    }
    if cdp_command_read_fd < 0
        || cdp_response_write_fd < 0
        || (cdp_command_read_fd == cdp_response_write_fd && channel != ChannelMode::Socket)
    {
        return Err(SpawnError::InvalidDescriptor);
    }

    let executable = c_string(executable.as_os_str()).ok_or(SpawnError::InvalidExecutable)?;
    let mut argument_strings = Vec::with_capacity(arguments.len() + 1);
    argument_strings.push(executable.clone());
    for argument in arguments {
        argument_strings.push(c_string(argument).ok_or(SpawnError::InvalidArgument)?);
    }
    let mut argv: Vec<*mut c_char> = argument_strings
        .iter()
        .map(|argument| argument.as_ptr().cast_mut())
        .collect();
    argv.push(std::ptr::null_mut());

    let mut environment_strings = Vec::with_capacity(environment.len());
    for (name, value) in environment {
        let mut bytes = name.as_os_str().as_bytes().to_vec();
        if bytes.is_empty() || bytes.contains(&b'=') || bytes.contains(&0) {
            return Err(SpawnError::InvalidEnvironment);
        }
        bytes.push(b'=');
        bytes.extend_from_slice(value.as_os_str().as_bytes());
        environment_strings.push(CString::new(bytes).map_err(|_| SpawnError::InvalidEnvironment)?);
    }
    let mut envp: Vec<*mut c_char> = environment_strings
        .iter()
        .map(|entry| entry.as_ptr().cast_mut())
        .collect();
    envp.push(std::ptr::null_mut());

    prepare_fork_handlers();

    let command_source = duplicate_descriptor(cdp_command_read_fd)?;
    let response_source = duplicate_descriptor(cdp_response_write_fd)?;
    let (death_read, death_write) = create_pipe()?;
    let (mut actions, mut attributes) = prepare_spawn(
        command_source.as_raw_fd(),
        response_source.as_raw_fd(),
        disclaim,
        channel,
    )?;

    // `posix_spawn` may enter framework and libc initialization, so it must run
    // in the ordinary multithreaded process rather than in a child of `fork`.
    let mut target_pid = 0;
    let expired = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
    let spawn_status = if expired() {
        None
    } else {
        Some(unsafe {
            posix_spawn(
                &mut target_pid,
                executable.as_ptr(),
                &actions,
                &attributes,
                argv.as_ptr(),
                envp.as_ptr(),
            )
        })
    };
    let _ = unsafe { posix_spawn_file_actions_destroy(&mut actions) };
    let _ = unsafe { posix_spawnattr_destroy(&mut attributes) };
    drop(command_source);
    drop(response_source);
    let spawn_status = spawn_status.ok_or(SpawnError::DeadlineExpired)?;
    if spawn_status != 0 || target_pid <= 0 {
        return Err(SpawnError::Spawn(spawn_status));
    }

    // Read the table limit before fork so the guardian can close inherited
    // descriptors using only the async-signal-safe `close` syscall.
    let descriptor_limit = unsafe { getdtablesize() };
    // SAFETY: fork has no pointer arguments. The child branch calls only
    // async-signal-safe process functions before `_exit`.
    let guardian_pid = unsafe { fork() };
    if guardian_pid < 0 {
        let error = io::Error::last_os_error().kind();
        // No guardian exists, so nothing else can signal the target before the
        // launcher reaps it.
        kill_and_reap_unguarded_target(&mut KernelTargetCalls(target_pid))
            .map_err(|_| SpawnError::TerminationUnproven)?;
        return Err(SpawnError::Fork(error));
    }
    if guardian_pid == 0 {
        guardian_main(death_read.as_raw_fd(), target_pid, descriptor_limit);
    }
    drop(death_read);

    let generation = match process_start_time(target_pid as u32) {
        ProcessStartTime::Started(value) => Ok(value),
        ProcessStartTime::NoSuchProcess => Err(SpawnError::ProcessMissing),
        ProcessStartTime::NotPermitted => Err(SpawnError::ProcessInspectionDenied),
        ProcessStartTime::LayoutMismatch => Err(SpawnError::ProcessLayoutMismatch),
        // Carries the errno rather than borrowing the layout-mismatch error,
        // so a launch that fails this way can be diagnosed from the failure
        // instead of from a guess about which kernel structure moved.
        ProcessStartTime::Unclassified(errno) => Err(SpawnError::ProcessInspectionFailed(errno)),
        ProcessStartTime::NoStartTime => Err(SpawnError::ProcessStartTimeMissing),
    };
    let start_time_micros = match generation.and_then(|start| {
        if expired() {
            Err(SpawnError::DeadlineExpired)
        } else {
            Ok(start)
        }
    }) {
        Ok(start) => start,
        Err(error) => {
            let mut calls = KernelGuardedCalls {
                guardian_pid,
                target: KernelTargetCalls(target_pid),
                command: Some(death_write),
            };
            command_barred_target(&mut calls, GuardianCommand::Terminate)
                .map_err(|_| SpawnError::TerminationUnproven)?;
            return Err(error);
        }
    };

    Ok(BarredChild {
        generation: ProcessGeneration {
            pid: target_pid as u32,
            start_time_micros,
        },
        guardian_pid,
        command: Some(death_write),
    })
}

/// Validate and read the code-signing identity of the image mapped into `pid`.
///
/// `SecCodeCopyGuestWithAttributes` asks the kernel code host for the running
/// guest. `SecCodeCheckValidity` then performs dynamic validation, including the
/// host chain, and Apple documents it as secure against filesystem-source
/// modification. Signing information is read only after that validation.
pub fn executed_image_identity(pid: u32) -> Result<ExecutedImageIdentity, ImageIdentityError> {
    let signed_pid = pid as c_int;
    // SAFETY: CoreFoundation copies the integer into an owned object.
    let number = unsafe {
        CFNumberCreate(
            std::ptr::null(),
            CF_NUMBER_SINT32_TYPE,
            (&signed_pid as *const c_int).cast(),
        )
    };
    if number.is_null() {
        return Err(ImageIdentityError::NoSuchCode(-1));
    }
    let key = unsafe { kSecGuestAttributePid };
    let keys = [key.cast::<c_void>()];
    let values = [number];
    // SAFETY: key and value arrays contain one valid CF object each; the standard
    // callbacks retain both into the returned dictionary.
    let attributes = unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    };
    unsafe { CFRelease(number) };
    if attributes.is_null() {
        return Err(ImageIdentityError::NoSuchCode(-1));
    }

    let mut code = std::ptr::null();
    // SAFETY: output points to one SecCodeRef slot, and attributes is retained.
    let lookup =
        unsafe { SecCodeCopyGuestWithAttributes(std::ptr::null(), attributes, 0, &mut code) };
    unsafe { CFRelease(attributes) };
    if lookup != 0 || code.is_null() {
        return Err(ImageIdentityError::NoSuchCode(lookup));
    }

    // SAFETY: code is a live SecCodeRef returned above. A null requirement asks
    // for signature, host-chain and dynamic-validity checks without local policy.
    let validity = unsafe { SecCodeCheckValidity(code, 0, std::ptr::null()) };
    if validity != 0 {
        unsafe { CFRelease(code) };
        return Err(ImageIdentityError::InvalidCode(validity));
    }

    let mut information = std::ptr::null();
    // SAFETY: code was validated and the output slot receives a retained
    // dictionary. Generic identifier and unique hash are available at this flag.
    let status = unsafe {
        SecCodeCopySigningInformation(code, SEC_CS_SIGNING_INFORMATION, &mut information)
    };
    unsafe { CFRelease(code) };
    if status != 0 || information.is_null() {
        return Err(ImageIdentityError::SigningInformation(status));
    }

    let identifier_value =
        unsafe { CFDictionaryGetValue(information, kSecCodeInfoIdentifier.cast::<c_void>()) };
    if identifier_value.is_null() {
        unsafe { CFRelease(information) };
        return Err(ImageIdentityError::MissingSigningIdentifier);
    }
    let mut identifier_buffer = vec![0 as c_char; 4096];
    let identifier_ok = unsafe {
        CFStringGetCString(
            identifier_value,
            identifier_buffer.as_mut_ptr(),
            identifier_buffer.len() as isize,
            CF_STRING_ENCODING_UTF8,
        )
    };
    if !identifier_ok {
        unsafe { CFRelease(information) };
        return Err(ImageIdentityError::InvalidSigningIdentifier);
    }
    // SAFETY: CFStringGetCString succeeded and therefore wrote a NUL terminator.
    let signing_identifier =
        match unsafe { std::ffi::CStr::from_ptr(identifier_buffer.as_ptr()) }.to_str() {
            Ok(identifier) => identifier.to_owned(),
            Err(_) => {
                unsafe { CFRelease(information) };
                return Err(ImageIdentityError::InvalidSigningIdentifier);
            }
        };

    let hash_value = unsafe { CFDictionaryGetValue(information, kSecCodeInfoUnique.cast()) };
    if hash_value.is_null() {
        unsafe { CFRelease(information) };
        return Err(ImageIdentityError::MissingUniqueCodeHash);
    }
    let hash_length = unsafe { CFDataGetLength(hash_value) };
    let hash_pointer = unsafe { CFDataGetBytePtr(hash_value) };
    if hash_length <= 0 || hash_pointer.is_null() {
        unsafe { CFRelease(information) };
        return Err(ImageIdentityError::MissingUniqueCodeHash);
    }
    // SAFETY: the pointer and length belong to the retained information
    // dictionary and are copied before it is released.
    let hash = unsafe { std::slice::from_raw_parts(hash_pointer, hash_length as usize) };
    let unique_code_hash = hex(hash);
    unsafe { CFRelease(information) };

    Ok(ExecutedImageIdentity {
        signing_identifier,
        unique_code_hash,
    })
}

/// Enumerate the descriptor numbers the kernel reports for a process.
pub fn process_descriptors(pid: u32) -> Result<Vec<RawFd>, io::ErrorKind> {
    // Ask for the required byte count first. A process may open another
    // descriptor between calls, so the second buffer includes spare entries.
    let required =
        unsafe { proc_pidinfo(pid as c_int, PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if required < 0 {
        return Err(io::Error::last_os_error().kind());
    }
    let entry_size = std::mem::size_of::<ProcFdInfo>();
    let count = (required as usize / entry_size).saturating_add(16).max(16);
    let mut entries = vec![
        ProcFdInfo {
            proc_fd: -1,
            proc_fdtype: 0
        };
        count
    ];
    let capacity = (entries.len() * entry_size) as c_int;
    let written = unsafe {
        proc_pidinfo(
            pid as c_int,
            PROC_PIDLISTFDS,
            0,
            entries.as_mut_ptr().cast(),
            capacity,
        )
    };
    if written < 0 {
        return Err(io::Error::last_os_error().kind());
    }
    entries.truncate(written as usize / entry_size);
    Ok(entries.into_iter().map(|entry| entry.proc_fd).collect())
}

fn prepare_spawn(
    command_source: RawFd,
    response_source: RawFd,
    disclaim: bool,
    channel: ChannelMode,
) -> Result<(PosixSpawnFileActions, PosixSpawnAttr), SpawnError> {
    let mut actions: PosixSpawnFileActions = std::ptr::null_mut();
    let mut attributes: PosixSpawnAttr = std::ptr::null_mut();
    let mut status = unsafe { posix_spawn_file_actions_init(&mut actions) };
    if status == 0 && channel != ChannelMode::Stdin {
        status = unsafe { posix_spawn_file_actions_adddup2(&mut actions, command_source, 3) };
    }
    if status == 0 && channel != ChannelMode::Socket {
        status = unsafe { posix_spawn_file_actions_adddup2(&mut actions, response_source, 4) };
    }
    // Standard descriptors are opened fresh on /dev/null in the child rather
    // than inherited, so nothing the browser prints reaches this process's own
    // streams. Descriptors a file action opens survive CLOEXEC_DEFAULT.
    for (fd, flags) in [(0, O_RDONLY), (1, O_WRONLY), (2, O_WRONLY)] {
        if fd == 0 && channel == ChannelMode::Stdin {
            continue;
        }
        if status == 0 {
            status = unsafe {
                posix_spawn_file_actions_addopen(&mut actions, fd, NULL_DEVICE.as_ptr(), flags, 0)
            };
        }
    }
    if status == 0 && channel == ChannelMode::Stdin {
        status = unsafe { posix_spawn_file_actions_adddup2(&mut actions, command_source, 0) };
    }
    let inherited: &[RawFd] = match channel {
        ChannelMode::Cdp => &[3, 4],
        ChannelMode::Stdin => &[0, 4],
        ChannelMode::Socket => &[3],
    };
    for &fd in inherited {
        if status == 0 {
            status = unsafe { posix_spawn_file_actions_addinherit_np(&mut actions, fd) };
        }
    }
    if status == 0 {
        status = unsafe { posix_spawnattr_init(&mut attributes) };
    }
    let mut signal_mask = 0;
    if status == 0 {
        status = unsafe { sigemptyset(&mut signal_mask) };
    }
    if status == 0 {
        status = unsafe { posix_spawnattr_setsigmask(&mut attributes, &signal_mask) };
    }
    let mut default_signals = 0;
    if status == 0 {
        status = unsafe { sigfillset(&mut default_signals) };
    }
    if status == 0 {
        status = unsafe { posix_spawnattr_setsigdefault(&mut attributes, &default_signals) };
    }
    if status == 0 {
        status = unsafe {
            posix_spawnattr_setflags(
                &mut attributes,
                POSIX_SPAWN_START_SUSPENDED
                    | POSIX_SPAWN_CLOEXEC_DEFAULT
                    | POSIX_SPAWN_SETSIGMASK
                    | POSIX_SPAWN_SETSIGDEF,
            )
        };
    }
    if status != 0 {
        if !actions.is_null() {
            let _ = unsafe { posix_spawn_file_actions_destroy(&mut actions) };
        }
        if !attributes.is_null() {
            let _ = unsafe { posix_spawnattr_destroy(&mut attributes) };
        }
        return Err(SpawnError::Spawn(status));
    }
    if disclaim {
        // Make Chrome its own responsible process (see responsibility.rs), so it
        // can't use this module's Screen Recording, Accessibility or Input
        // Monitoring grants. If that can't be done, Chrome isn't launched.
        let result =
            unsafe { crate::responsibility::disclaim_spawn_attributes(&mut attributes, dlsym) };
        if result.is_err() {
            let _ = unsafe { posix_spawn_file_actions_destroy(&mut actions) };
            let _ = unsafe { posix_spawnattr_destroy(&mut attributes) };
            return Err(SpawnError::ResponsibilityDisclaimUnavailable);
        }
    }
    Ok((actions, attributes))
}

fn prepare_fork_handlers() {
    // libnotify installs a child-side `fork` handler backed by lazily initialized
    // once-state. If another thread starts that initialization while `fork`
    // snapshots the process, the child inherits an in-progress gate whose owner
    // thread no longer exists. libSystem detects that gate in `_notify_fork_child`
    // and kills the child before `fork` returns. This side-effect-free public
    // query initializes libnotify's process-global state before the guardian can
    // enter the child side of `fork`.
    let _ = unsafe { notify_is_valid_token(0) };
}

fn guardian_main(death_read: RawFd, target_pid: c_int, descriptor_limit: c_int) -> ! {
    // Only async-signal-safe calls are allowed here: another thread may have held
    // any userspace lock when `fork` copied the process. Closing every inherited
    // descriptor except the death pipe also prevents this helper from extending
    // unrelated pipe, socket, or file authority.
    for descriptor in 0..descriptor_limit {
        if descriptor != death_read {
            let _ = unsafe { close(descriptor) };
        }
    }

    let mut command = 0u8;
    // A signal may interrupt this read without consuming the command. Retry
    // rather than treating that interruption as a command failure and killing a
    // target the launcher was about to release. `errno` is read through the raw
    // location because the safe wrapper is not async-signal-safe in a fork child.
    let received = loop {
        // SAFETY: a one-byte buffer this frame owns, and a descriptor kept open
        // above.
        let result = unsafe { read(death_read, (&mut command as *mut u8).cast(), 1) };
        if result >= 0 {
            break result;
        }
        // SAFETY: reading the thread's errno location, which is valid whenever
        // a libc call has just reported failure.
        if unsafe { *__error() } != EINTR {
            break result;
        }
    };
    // The exit code records WHICH branch was taken, because the launcher can
    // otherwise only observe that the guardian is gone. A release that finds a
    // closed pipe has already lost the reason unless the guardian carried it.
    let (signal, reason) = match (received, command) {
        // Both commanded outcomes exit zero: the guardian did what it was told.
        (1, b'R') => (SIGCONT, GUARDIAN_COMMANDED),
        (1, b'T') => (SIGKILL, GUARDIAN_COMMANDED),
        // Every write end closed. The launcher holds one until it commands, so
        // this means the launcher died -- which is what the guardian exists for.
        (0, _) => (SIGKILL, GUARDIAN_LAUNCHER_GONE),
        (1, _) => (SIGKILL, GUARDIAN_UNKNOWN_COMMAND),
        _ => (SIGKILL, GUARDIAN_READ_FAILED),
    };
    // Before release the launcher is still the target's parent, so an exited
    // target retains its PID until that parent reaps it. After launcher death,
    // the guardian cannot read a start time without violating fork safety; PID
    // reuse would require an independent target death, launchd reaping it, and a
    // reuse in the interval between death-pipe wakeup and this signal.
    let signalled = unsafe { kill(target_pid, signal) } == 0;
    let _ = unsafe { close(death_read) };
    unsafe {
        _exit(if signalled {
            reason
        } else {
            reason + GUARDIAN_SIGNAL_FAILED
        })
    }
}

fn verify_generation(generation: ProcessGeneration) -> Result<(), ProcessControlError> {
    match process_start_time(generation.pid) {
        ProcessStartTime::Started(start) if start == generation.start_time_micros => Ok(()),
        _ => Err(ProcessControlError::GenerationChanged),
    }
}

fn wait_for_pid(pid: c_int) -> Result<(), ProcessControlError> {
    waitpid_status_retry(pid)
        .map(|_| ())
        .map_err(ProcessControlError::Reap)
}

fn waitpid_status_retry(pid: c_int) -> Result<c_int, io::ErrorKind> {
    loop {
        let mut status = 0;
        let result = unsafe { waitpid(pid, &mut status, 0) };
        if result == pid {
            return Ok(status);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.kind());
        }
    }
}

fn c_string(value: &OsStr) -> Option<CString> {
    CString::new(value.as_bytes()).ok()
}

/// Darwin's `O_CLOEXEC`, which `pipe2` accepts as its flag.
const O_CLOEXEC: c_int = 0x0100_0000;

type Pipe2 = unsafe extern "C" fn(*mut c_int, c_int) -> c_int;

/// libSystem's `pipe2`, when this macOS has it. macOS 27 exports it from
/// libsystem_kernel, but the SDK headers do not declare it and older releases
/// lack it, so it is looked up at run time rather than linked.
fn pipe2_function() -> Option<Pipe2> {
    static PIPE2: std::sync::OnceLock<Option<Pipe2>> = std::sync::OnceLock::new();
    *PIPE2.get_or_init(|| {
        // SAFETY: RTLD_DEFAULT (-2) searches every loaded image; the name is a
        // NUL-terminated literal.
        let symbol = unsafe { dlsym((-2isize) as *mut c_void, c"pipe2".as_ptr()) };
        // SAFETY: libSystem's symbol is `int pipe2(int fildes[2], int flags)`,
        // which matches `Pipe2` on Darwin.
        (!symbol.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, Pipe2>(symbol) })
    })
}

/// Both ends are close-on-exec. With `pipe2` they are created that way, so a
/// program another thread starts at the same moment cannot inherit them.
/// Without it they are marked straight after creation, which leaves that
/// short window open on older macOS.
fn create_pipe() -> Result<(OwnedFd, OwnedFd), SpawnError> {
    let mut descriptors = [-1; 2];
    if let Some(pipe2) = pipe2_function() {
        // SAFETY: the array has room for the two descriptors pipe2 writes.
        if unsafe { pipe2(descriptors.as_mut_ptr(), O_CLOEXEC) } != 0 {
            return Err(SpawnError::Pipe(io::Error::last_os_error().kind()));
        }
        // SAFETY: both descriptors were freshly returned by pipe2 and
        // ownership is transferred exactly once into these values.
        return Ok(unsafe {
            (
                OwnedFd::from_raw_fd(descriptors[0]),
                OwnedFd::from_raw_fd(descriptors[1]),
            )
        });
    }
    if unsafe { pipe(descriptors.as_mut_ptr()) } != 0 {
        return Err(SpawnError::Pipe(io::Error::last_os_error().kind()));
    }
    for descriptor in descriptors {
        if unsafe { fcntl(descriptor, F_SETFD, FD_CLOEXEC) } < 0 {
            let _ = unsafe { close(descriptors[0]) };
            let _ = unsafe { close(descriptors[1]) };
            return Err(SpawnError::Pipe(io::Error::last_os_error().kind()));
        }
    }
    // SAFETY: both descriptors were freshly returned by pipe and ownership is
    // transferred exactly once into these values.
    Ok(unsafe {
        (
            OwnedFd::from_raw_fd(descriptors[0]),
            OwnedFd::from_raw_fd(descriptors[1]),
        )
    })
}

fn duplicate_descriptor(source: RawFd) -> Result<OwnedFd, SpawnError> {
    let duplicated = unsafe { fcntl(source, F_DUPFD_CLOEXEC, 10) };
    if duplicated < 0 {
        return Err(SpawnError::DuplicateDescriptor(
            io::Error::last_os_error().kind(),
        ));
    }
    // SAFETY: fcntl returned a fresh descriptor owned by this call.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicated) })
}

// Only test fixtures still write whole buffers this way. A command to a
// guardian goes through `KernelGuardedCalls::write_command` instead, so each
// interrupted write is retried against the command's deadline.
#[cfg(test)]
fn write_byte(fd: RawFd, byte: u8) -> Result<(), io::ErrorKind> {
    write_all_raw(fd, &[byte])
}

#[cfg(test)]
fn write_all_raw(fd: RawFd, mut bytes: &[u8]) -> Result<(), io::ErrorKind> {
    while !bytes.is_empty() {
        let written = unsafe { write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if written > 0 {
            bytes = &bytes[written as usize..];
            continue;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.kind());
        }
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::barred_cleanup::BARRED_CLEANUP_BUDGET;

    /// A copy of this test binary under `/tmp`, to hand to `spawn_barred` and
    /// its variants instead of `std::env::current_exe()`.
    ///
    /// Those launches disclaim privacy responsibility, so the child is the
    /// process macOS asks permissions for, under the name of its own image.
    /// The build directory may live on an external disk, which macOS treats
    /// as a removable volume: a child started from there makes macOS prompt
    /// the person at the desk to let "cerebellum_macos-<hash>" access files
    /// on a removable volume, and every rebuild is a new binary that asks
    /// again. `/tmp` is on the internal disk. The copy is named by its
    /// content, so one build reuses one path rather than copying per test.
    /// A plain `Command` launch usually inherits a live responsible process,
    /// so macOS attributes privacy requests to that process instead.
    fn relocated_test_executable() -> PathBuf {
        let bytes = fs::read(std::env::current_exe().expect("test executable"))
            .expect("read test executable");
        crate::content_named_fixture::content_named_fixture(
            "launch-test-executable",
            "launch-test-executable",
            &bytes,
            0o700,
        )
    }

    #[test]
    fn socket_helper_is_barred_and_inherits_only_its_socket_and_no_launcher_environment() {
        use std::io::{Read, Write};
        let _serial = serialize_launch_fixtures();
        let executable = relocated_test_executable();
        let (child, mut socket) = spawn_barred_socket(
            &executable,
            &[
                "--ignored".into(),
                "--exact".into(),
                "launch::tests::socket_observer_reports_isolation".into(),
                "--test-threads=1".into(),
            ],
        )
        .expect("spawn socket observer");
        let mut descriptors = process_descriptors(child.generation().pid).unwrap();
        descriptors.sort_unstable();
        assert_eq!(descriptors, [0, 1, 2, 3]);
        socket.set_nonblocking(true).unwrap();
        assert_eq!(
            socket.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let child = child.release().expect("release socket observer");
        let mut byte = [0];
        socket.read_exact(&mut byte).expect("first byte");
        assert_eq!(byte, *b"H");
        socket.write_all(b"G").unwrap();
        let mut report = [0; 2];
        socket.read_exact(&mut report).expect("isolation report");
        let mut environment_names = String::new();
        socket.read_to_string(&mut environment_names).unwrap();
        assert_eq!(
            report,
            [1, 1],
            "no launcher environment and null stdio required; names={environment_names}"
        );
        child.wait().expect("reap socket observer");
    }

    /// Each helper profile compiles and installs, keeps the inherited socket
    /// working, and refuses network, new programs, file writes and Mach
    /// services outside its allowlist. The module signature check under each
    /// profile is proven by the hardened fd-3 test in the cerebellum crate
    /// (macOS refuses those reads for this linker-signed test image). Without
    /// privacy grants this cannot show that EventKit and Contacts still read
    /// under the profile; that needs an attended run on a Mac with the grants.
    #[test]
    fn helper_sandboxes_refuse_network_exec_writes_and_unlisted_services() {
        use std::io::{Read, Write};
        use std::net::{Ipv4Addr, TcpListener, UdpSocket};

        let _serial = serialize_launch_fixtures();
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let executable = relocated_test_executable();
        for kind in [0u8, 1, 2, 3] {
            let (child, mut socket) = spawn_barred_socket(
                &executable,
                &[
                    "--ignored".into(),
                    "--exact".into(),
                    "launch::tests::helper_sandbox_socket_fixture".into(),
                    "--test-threads=1".into(),
                ],
            )
            .expect("spawn sandbox probe");
            socket
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            let child = child.release().expect("release sandbox probe");
            let lookalike_root = sandbox_fixture_home(child.generation().pid);
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&lookalike_root)
                .unwrap();
            let people = lookalike_root.join("Library/Images/People");
            fs::create_dir_all(&people).unwrap();
            fs::write(people.join("test-cache"), b"fixture can write here").unwrap();
            let metadata = lookalike_root
                .join("Library/Application Support/AddressBook/Sources/AB12/Metadata");
            fs::create_dir_all(&metadata).unwrap();
            fs::write(metadata.join(".info"), b"fixture can write here").unwrap();
            socket.write_all(&[kind]).unwrap();
            socket.write_all(&std::process::id().to_be_bytes()).unwrap();
            for port in [
                tcp.local_addr().unwrap().port(),
                udp.local_addr().unwrap().port(),
            ] {
                socket.write_all(&port.to_be_bytes()).unwrap();
            }
            let mut report = String::new();
            socket
                .read_to_string(&mut report)
                .expect("read report over fd 3");
            child.wait().expect("reap sandbox probe");
            fs::remove_dir_all(lookalike_root).unwrap();
            // Only the profile with a synthetic home allows these writes.
            let cache = if kind == 3 { "allowed" } else { "denied" };
            assert_eq!(
                report,
                format!(
                    "peer=launcher, tcp=denied, udp=denied, exec=denied, write=denied, \
                 lookalike-write={cache}, source-metadata-write={cache}, \
                 unlisted-service=denied, listed-service=found"
                ),
                "profile {kind}"
            );
        }
    }

    fn sandbox_fixture_home(pid: u32) -> PathBuf {
        // Brackets are literal path bytes but special in a regular expression.
        PathBuf::from(format!("/private/tmp/ck-sandbox-[fixture]-{pid}"))
    }

    #[test]
    #[ignore = "launched by the helper sandbox test"]
    fn helper_sandbox_socket_fixture() {
        use std::ffi::c_uint;
        use std::io::{Read, Write};
        use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
        use std::os::unix::net::UnixStream;

        extern "C" {
            static bootstrap_port: c_uint;
            fn bootstrap_look_up(port: c_uint, name: *const c_char, service: *mut c_uint) -> c_int;
        }
        let look_up = |name: &std::ffi::CStr| {
            let mut service = 0;
            // SAFETY: libSystem's task bootstrap port and a NUL-terminated name;
            // the output receives one send right, which this short-lived
            // fixture never releases.
            unsafe { bootstrap_look_up(bootstrap_port, name.as_ptr(), &mut service) }
        };
        // SAFETY: the socket launch contract gives this child ownership of fd 3.
        let mut socket = unsafe { UnixStream::from_raw_fd(3) };
        let probe = || -> io::Result<String> {
            // libSystem may print sandbox compiler errors to stderr. Exercise
            // that path here, where the fixture's stdio is already on /dev/null.
            if crate::network_sandbox::apply_uncompilable_test_profile().is_ok() {
                return Err(io::Error::other("an invalid profile reported success"));
            }
            let mut kind = [0];
            (&socket).read_exact(&mut kind)?;
            // Bind before applying the profile so the UDP check reaches connect,
            // rather than failing to create a bound socket in the first place.
            let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
            let unlisted = c"com.apple.coreservices.launchservicesd";
            if look_up(unlisted) != 0 {
                return Err(io::Error::other(
                    "the unlisted service is missing unsandboxed",
                ));
            }
            let mut input = [0; 8];
            (&socket).read_exact(&mut input)?;
            let launcher = u32::from_be_bytes(input[..4].try_into().unwrap());
            let written = PathBuf::from(format!(
                "/private/tmp/ck-sandbox-write-{}",
                std::process::id()
            ));
            let lookalike_root = sandbox_fixture_home(std::process::id());
            match kind[0] {
                0 => crate::apply_helper_sandbox(crate::HelperSandbox::Fda),
                1 => crate::apply_helper_sandbox(crate::HelperSandbox::Pim),
                2 => crate::apply_helper_sandbox(crate::HelperSandbox::PimNoWrites),
                3 => crate::network_sandbox::apply_pim_fixture_home(&lookalike_root),
                _ => return Err(io::Error::other("unknown fixture profile")),
            }?;
            let peer = crate::local_socket_peer_pid(&socket)?;
            let endpoint = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, u16::from_be_bytes(port)));
            let tcp_result =
                TcpStream::connect_timeout(&endpoint([input[4], input[5]]), Duration::from_secs(2));
            let udp_result = udp.connect(endpoint([input[6], input[7]]));
            fn denied<T>(result: &io::Result<T>) -> bool {
                matches!(result, Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
            }
            let exec = match spawn_barred(Path::new("/bin/sh"), &[], &[], 0, 1) {
                Err(SpawnError::Spawn(1)) => "denied".to_owned(),
                Ok(child) => {
                    let _ = child.terminate_and_reap();
                    "allowed".to_owned()
                }
                Err(other) => format!("{other:?}"),
            };
            let write = fs::write(&written, b"x");
            let lookalike = fs::write(
                lookalike_root.join("Library/Images/People/test-cache"),
                b"x",
            );
            let source_metadata = fs::write(
                lookalike_root
                    .join("Library/Application Support/AddressBook/Sources/AB12/Metadata/.info"),
                b"x",
            );
            if write.is_ok() {
                let _ = fs::remove_file(&written);
            }
            let unlisted = look_up(unlisted);
            let listed = look_up(c"com.apple.cfprefsd.daemon");
            let report_cache = |result: io::Result<()>| {
                if denied(&result) {
                    "denied".to_owned()
                } else if result.is_ok() {
                    "allowed".to_owned()
                } else {
                    format!("{result:?}")
                }
            };
            let report = format!(
                "peer={}, tcp={}, udp={}, exec={exec}, write={}, lookalike-write={}, \
                 source-metadata-write={}, unlisted-service={}, listed-service={}",
                if peer == launcher {
                    "launcher".to_owned()
                } else {
                    format!("{peer}")
                },
                if denied(&tcp_result) {
                    "denied".to_owned()
                } else {
                    format!("{tcp_result:?}")
                },
                if denied(&udp_result) {
                    "denied".to_owned()
                } else {
                    format!("{udp_result:?}")
                },
                if denied(&write) {
                    "denied".to_owned()
                } else {
                    format!("{write:?}")
                },
                report_cache(lookalike),
                report_cache(source_metadata),
                if unlisted == 0 {
                    "found".to_owned()
                } else {
                    "denied".to_owned()
                },
                if listed == 0 {
                    "found".to_owned()
                } else {
                    format!("{listed}")
                },
            );
            Ok(report)
        };
        let report = probe().unwrap_or_else(|error| error.to_string());
        socket.write_all(report.as_bytes()).unwrap();
    }

    fn fixture_args(name: &str) -> Vec<OsString> {
        ["--ignored", "--exact", name, "--test-threads=1"]
            .into_iter()
            .map(OsString::from)
            .collect()
    }

    fn send_requirement(socket: &mut std::os::unix::net::UnixStream, requirement: &str) {
        use std::io::Write;
        socket
            .write_all(&(requirement.len() as u32).to_be_bytes())
            .unwrap();
        socket.write_all(requirement.as_bytes()).unwrap();
    }

    fn read_report(socket: &mut std::os::unix::net::UnixStream) -> String {
        use std::io::Read;
        socket
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let mut report = String::new();
        socket.read_to_string(&mut report).expect("read report");
        report
    }

    fn own_requirement() -> String {
        crate::code_signing_identity(std::process::id(), Duration::from_secs(5))
            .unwrap()
            .designated_requirement
            .expect("the ad-hoc test image has a cdhash requirement")
    }

    /// The helper-side module check against real processes. The helper is a
    /// copy of this test image, and so is every parent, so the signature part
    /// would match: each refusal below comes from the process checks, which
    /// run before the signature is read.
    #[test]
    fn a_helper_accepts_only_its_unchanged_parent_on_the_peer_end() {
        use std::io::Write;
        let _serial = serialize_launch_fixtures();
        let executable = relocated_test_executable();
        let requirement = own_requirement();
        let helper_args = fixture_args("launch::tests::parent_peer_check_fixture");

        // This process spawned the helper and is the peer on its socket.
        let (child, mut socket) = spawn_barred_socket(&executable, &helper_args).unwrap();
        let child = child.release().unwrap();
        send_requirement(&mut socket, &requirement);
        socket.write_all(&[1]).unwrap();
        // The process checks pass and the code-signing flags are read. Cargo
        // leaves this test executable without the hardened runtime, so the
        // check refuses it before reading the signature; the hardened fd-3
        // test in the cerebellum crate shows the full pass against a
        // re-signed parent.
        let report = read_report(&mut socket);
        assert_eq!(report, "NotHardened");
        child.wait().unwrap();

        // A different live child does the last I/O on this process's end.
        // It has its own pid; the fixture does not recycle the parent's pid.
        let (child, mut socket) = spawn_barred_socket(&executable, &helper_args).unwrap();
        let child = child.release().unwrap();
        send_requirement(&mut socket, &requirement);
        let (_unused_read, unused_write) = create_pipe().unwrap();
        let writer = spawn_barred(
            &executable,
            &fixture_args("launch::tests::different_live_child_does_last_io_fixture"),
            &[],
            socket.as_raw_fd(),
            unused_write.as_raw_fd(),
        )
        .unwrap()
        .release()
        .unwrap();
        assert_eq!(read_report(&mut socket), "not-the-parent");
        writer.terminate_and_reap().unwrap();
        child.wait().unwrap();

        // The helper's parent execs into the same image after spawning it.
        let (parent, mut channel) = spawn_barred_socket(
            &executable,
            &fixture_args("launch::tests::exec_parent_fixture"),
        )
        .unwrap();
        let parent = parent.release().unwrap();
        assert_eq!(read_report(&mut channel), "parent-executed");
        parent.wait().unwrap();
    }

    #[test]
    #[ignore = "launched by the parent peer check test"]
    fn parent_peer_check_fixture() {
        use std::io::{Read, Write};
        // SAFETY: the socket launch contract gives this child ownership of fd 3.
        let mut socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(3) };
        let mut length = [0; 4];
        socket.read_exact(&mut length).unwrap();
        let mut requirement = vec![0; u32::from_be_bytes(length) as usize];
        socket.read_exact(&mut requirement).unwrap();
        // Check only once whoever is meant to do the last I/O has done it.
        socket.read_exact(&mut [0]).unwrap();
        let result = crate::parent_peer_satisfies_requirement(
            &socket,
            || Ok(std::str::from_utf8(&requirement).unwrap()),
            Duration::from_secs(5),
        );
        let report = match result {
            Ok(()) => "passed".to_owned(),
            Err(crate::ParentPeerError::NotTheParent) => "not-the-parent".to_owned(),
            Err(crate::ParentPeerError::ParentExecuted) => "parent-executed".to_owned(),
            Err(other) => format!("{other:?}"),
        };
        socket.write_all(report.as_bytes()).unwrap();
    }

    #[test]
    #[ignore = "launched by the parent peer check test"]
    fn different_live_child_does_last_io_fixture() {
        use std::io::Write;
        // SAFETY: fd 3 is the launching test's end of the helper's socket.
        let mut socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(3) };
        socket.write_all(&[1]).unwrap();
        // Stay alive so the helper's token lookup finds this process.
        std::thread::sleep(Duration::from_secs(30));
    }

    #[test]
    #[ignore = "launched by the parent peer check test"]
    fn exec_parent_fixture() {
        use std::os::unix::process::CommandExt;
        let executable = relocated_test_executable();
        let (helper, link) = spawn_barred_socket(
            &executable,
            &fixture_args("launch::tests::parent_peer_check_fixture"),
        )
        .unwrap();
        let helper = helper.release().unwrap();
        // The new image keeps the helper link and fd 3, the test's channel.
        assert_eq!(unsafe { fcntl(link.as_raw_fd(), F_SETFD, 0) }, 0);
        let error = Command::new(&executable)
            .args(fixture_args(
                "launch::tests::exec_parent_after_exec_fixture",
            ))
            .env("CK_EXEC_PARENT_LINK", link.as_raw_fd().to_string())
            .exec();
        drop(helper);
        panic!("exec failed: {error}");
    }

    #[test]
    #[ignore = "launched by the parent peer check test"]
    fn exec_parent_after_exec_fixture() {
        use std::io::Write;
        let Ok(link) = std::env::var("CK_EXEC_PARENT_LINK") else {
            return;
        };
        // SAFETY: the pre-exec image passed its helper link's descriptor
        // number, and fd 3 is the launching test's channel.
        let mut link =
            unsafe { std::os::unix::net::UnixStream::from_raw_fd(link.parse().unwrap()) };
        let mut channel = unsafe { std::os::unix::net::UnixStream::from_raw_fd(3) };
        send_requirement(&mut link, &own_requirement());
        link.write_all(&[1]).unwrap();
        let report = read_report(&mut link);
        channel.write_all(report.as_bytes()).unwrap();
    }

    #[test]
    fn socket_helper_with_unexpected_mapped_identity_is_killed_without_release_or_request() {
        use std::io::Read;
        let _serial = serialize_launch_fixtures();
        let executable = relocated_test_executable();
        let (child, mut socket) =
            spawn_barred_socket(&executable, &[]).expect("spawn barred test image");
        let generation = child.generation();
        assert_ne!(
            crate::code_satisfies_requirement(
                generation.pid,
                "identifier \"not-the-expected-helper\" and anchor apple generic",
                Duration::from_secs(5),
            )
            .expect("evaluate mapped image"),
            crate::RequirementCheck::Satisfied,
        );
        child.terminate_and_reap().expect("kill unreleased image");
        assert_reaped_by_launcher(generation.pid);
        assert_eq!(socket.read(&mut [0]).expect("closed helper socket"), 0);
    }

    #[test]
    #[ignore = "launched by the isolated socket-helper test"]
    fn socket_observer_reports_isolation() {
        use std::io::{Read, Write};
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let null = fs::metadata("/dev/null").unwrap();
        let stdio_null = (0..=2).all(|fd| {
            // SAFETY: standard descriptors remain borrowed for this short reading.
            let file = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
            let metadata = file.metadata().unwrap();
            let access = unsafe { fcntl(fd, F_GETFL) } & O_ACCMODE;
            metadata.file_type().is_char_device()
                && metadata.rdev() == null.rdev()
                && access == if fd == 0 { 0 } else { 1 }
        });
        // SAFETY: the socket launch contract gives this child ownership of fd 3.
        let mut socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(3) };
        socket.write_all(b"H").unwrap();
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"G");
        socket
            .write_all(&[
                // CoreFoundation creates this setting during process startup,
                // after exec; it is not an inherited launcher credential.
                u8::from(std::env::vars_os().all(|(name, _)| name == "__CF_USER_TEXT_ENCODING")),
                u8::from(stdio_null),
            ])
            .unwrap();
        socket
            .write_all(
                std::env::vars_os()
                    .map(|(name, _)| name.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(",")
                    .as_bytes(),
            )
            .unwrap();
    }

    #[test]
    fn disclaim_makes_fixture_its_own_responsible_process() {
        let _serial = serialize_launch_fixtures();
        let fixture = relocated_test_executable();
        // When an upstream responsible process exits, macOS can report each
        // descendant as self-responsible even for ordinary spawns. Use one
        // live, disclaimed launcher for both children so only the spawn
        // attribute differs.
        let (launcher, mut observations) = spawn_barred_socket(
            &fixture,
            &[
                "--ignored".into(),
                "--exact".into(),
                "launch::tests::responsibility_fixture_launcher".into(),
            ],
        )
        .unwrap();
        let launcher = launcher.release().unwrap();
        let launcher_pid = launcher.generation().pid;
        let exit = launcher.watch_exit().unwrap();
        observations
            .set_read_timeout(Some(Duration::from_secs(35)))
            .unwrap();
        let mut report = String::new();
        observations
            .read_to_string(&mut report)
            .expect("read responsibility contrast from launcher");
        assert!(exit.wait(Duration::from_secs(5)).unwrap());
        launcher.wait().unwrap();
        let values = report
            .split_ascii_whitespace()
            .map(|pid| pid.parse::<u32>().unwrap())
            .collect::<Vec<_>>();
        let [launcher_owner, control_pid, control_owner, disclaimed_pid, disclaimed_owner] =
            values[..]
        else {
            panic!("expected five PIDs from the launcher, got {report:?}");
        };
        assert_eq!(
            launcher_owner, launcher_pid,
            "launcher must own responsibility"
        );
        assert_ne!(
            control_owner, control_pid,
            "control must distinguish inheritance from disclaim"
        );
        assert_eq!(
            control_owner, launcher_owner,
            "control must inherit launcher responsibility"
        );
        assert_eq!(
            disclaimed_owner, disclaimed_pid,
            "disclaimed fixture must own its privacy responsibility"
        );
    }

    #[test]
    #[ignore = "spawned by the responsibility contrast test"]
    fn responsibility_fixture_launcher() {
        // SAFETY: the socket launch contract gives this child ownership of fd 3.
        let mut observations = unsafe { std::os::unix::net::UnixStream::from_raw_fd(3) };
        let responsible = crate::responsible_pid(std::process::id())
            .expect("launcher must report a responsible process");
        writeln!(observations, "{responsible}").unwrap();
        let fixture = relocated_test_executable();
        let directory = TestDirectory::new("responsibility");
        for disclaim in [false, true] {
            let report = directory.join(if disclaim { "disclaimed" } else { "inherited" });
            let (command_read, _command_write, _response_read, response_write) = cdp_descriptors();
            let child = spawn_barred_with_responsibility(
                &fixture,
                &[
                    "--ignored".into(),
                    "--exact".into(),
                    "launch::tests::responsibility_fixture_sleeper".into(),
                ],
                &[(
                    "CEREBELLUM_RESPONSIBILITY_REPORT".into(),
                    report.clone().into_os_string(),
                )],
                command_read.as_raw_fd(),
                response_write.as_raw_fd(),
                disclaim,
            )
            .unwrap()
            .release()
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(15);
            let contents = loop {
                if let Ok(contents) = fs::read_to_string(&report) {
                    if !contents.is_empty() {
                        break contents;
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "fixture did not report responsibility"
                );
                std::thread::sleep(Duration::from_millis(10));
            };
            let responsible: u32 = contents.parse().unwrap();
            let pid = child.generation().pid;
            child.terminate_and_reap().unwrap();
            writeln!(observations, "{pid} {responsible}").unwrap();
        }
    }

    #[test]
    #[ignore = "spawned by the responsibility contrast test"]
    fn responsibility_fixture_sleeper() {
        type ResponsiblePid = unsafe extern "C" fn(c_int) -> c_int;
        let symbol = unsafe {
            dlsym(
                (-2isize) as *mut c_void,
                c"responsibility_get_pid_responsible_for_pid".as_ptr(),
            )
        };
        assert!(!symbol.is_null(), "responsibility query unavailable");
        // SAFETY: the symbol is libSystem's
        // `pid_t responsibility_get_pid_responsible_for_pid(pid_t)` (private
        // header responsibility.h). Darwin's `pid_t` is `c_int`, so the
        // function type matches. It returns the pid macOS checks privacy
        // permissions against for the given process.
        let query = unsafe { std::mem::transmute::<*mut c_void, ResponsiblePid>(symbol) };
        let responsible = unsafe { query(std::process::id() as c_int) };
        assert!(responsible > 0);
        fs::write(
            std::env::var_os("CEREBELLUM_RESPONSIBILITY_REPORT").unwrap(),
            responsible.to_string(),
        )
        .unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    // Forking process fixtures concurrently makes each fixture inherit transient
    // descriptors from the others, obscuring the whitelist property under test.
    static LAUNCH_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Take the serialization lock without letting one failure rename the rest.
    ///
    /// A panicking test poisons this mutex, so every later test that unwraps the
    /// lock fails with `PoisonError` instead of running. One real failure then
    /// arrives as six or seven, all naming tests that were never executed, and
    /// the one that actually broke is indistinguishable from the ones that did
    /// not. That happened here: a single spawn failure was read as a broad
    /// failure of the launch layer, and diagnosing it meant separating the
    /// original from its victims before anything could be investigated.
    ///
    /// Recovering the guard is safe because the data is `()` — there is no
    /// invariant a panicking holder could have left half-established. What the
    /// lock protects is the ordering between fixtures, and the next test wants
    /// that ordering whether or not its predecessor panicked.
    fn serialize_launch_fixtures() -> std::sync::MutexGuard<'static, ()> {
        LAUNCH_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(name: &str) -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "cerebellum-macos-launch-{name}-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir(&path).expect("create test directory");
            Self(path)
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn cdp_descriptors() -> (OwnedFd, OwnedFd, OwnedFd, OwnedFd) {
        let (command_read, command_write) = create_pipe().expect("command pipe");
        let (response_read, response_write) = create_pipe().expect("response pipe");
        (command_read, command_write, response_read, response_write)
    }

    fn assert_reaped_by_launcher(pid: u32) {
        let mut status = 0;
        // A successful wait here would consume a zombie and prove the production
        // path returned before fulfilling its own reaping responsibility.
        let observed = unsafe { waitpid(pid as c_int, &mut status, WNOHANG) };
        assert_eq!(
            observed, -1,
            "target {pid} remained waitable by its launcher"
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(10),
            "waitpid refused for a reason other than ECHILD"
        );
    }

    fn spawn_shell(script: &str) -> BarredChild {
        let (command_read, _command_write, _response_read, response_write) = cdp_descriptors();
        spawn_barred(
            Path::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from(script)],
            &[],
            command_read.as_raw_fd(),
            response_write.as_raw_fd(),
        )
        .expect("spawn barred shell")
    }

    fn observed_signal_state(name: &str) -> (u32, usize) {
        let directory = TestDirectory::new(name);
        let report = directory.join("signal-state");
        let helper = std::env::current_exe().expect("test executable");
        let status = Command::new(helper)
            .arg("--ignored")
            .arg("--exact")
            .arg("launch::tests::signal_state_parent_launches_observer")
            .env("CEREBELLUM_SIGNAL_STATE_REPORT", &report)
            .status()
            .expect("run signal-state parent helper");
        assert_eq!(
            status.code(),
            Some(0),
            "signal-state helper failed: {status}"
        );

        let raw = fs::read_to_string(report).expect("spawned observer wrote signal state");
        let mut values = raw.lines();
        let mask = values
            .next()
            .expect("observer reported a mask")
            .parse()
            .expect("numeric signal mask");
        let disposition = values
            .next()
            .expect("observer reported a disposition")
            .parse()
            .expect("numeric signal disposition");
        assert!(values.next().is_none(), "unexpected signal report: {raw:?}");
        (mask, disposition)
    }

    #[test]
    fn spawned_child_starts_with_empty_signal_mask() {
        let _serial = serialize_launch_fixtures();
        let (mask, _) = observed_signal_state("signal-mask");
        assert_eq!(mask, 0, "spawned child reported signal mask {mask}");
    }

    #[test]
    fn spawned_child_starts_with_default_signal_disposition() {
        let _serial = serialize_launch_fixtures();
        let (_, disposition) = observed_signal_state("signal-disposition");
        assert_eq!(
            disposition, 0,
            "spawned child reported signal disposition {disposition}"
        );
    }

    #[test]
    #[ignore = "launched by the signal-state regression tests"]
    fn signal_state_parent_launches_observer() {
        let Some(report) = std::env::var_os("CEREBELLUM_SIGNAL_STATE_REPORT") else {
            return;
        };

        let mut blocked = 0;
        assert_eq!(unsafe { sigemptyset(&mut blocked) }, 0);
        assert_eq!(unsafe { sigaddset(&mut blocked, SIGTERM) }, 0);
        assert_eq!(
            unsafe { pthread_sigmask(SIG_BLOCK, &blocked, std::ptr::null_mut()) },
            0
        );
        let previous = unsafe { signal(SIGUSR1, SIG_IGN as *const c_void) };
        assert_ne!(previous as usize, SIG_ERR, "ignore SIGUSR1");

        let (command_read, _command_write, _response_read, response_write) = cdp_descriptors();
        let executable = relocated_test_executable();
        let child = spawn_barred(
            &executable,
            &[
                OsString::from("--ignored"),
                OsString::from("--exact"),
                OsString::from("launch::tests::signal_state_observer_reports_own_state"),
            ],
            &[(OsString::from("CEREBELLUM_SIGNAL_STATE_REPORT"), report)],
            command_read.as_raw_fd(),
            response_write.as_raw_fd(),
        )
        .expect("spawn barred signal observer");
        child
            .release()
            .expect("release signal observer")
            .wait()
            .expect("reap signal observer");
    }

    #[test]
    #[ignore = "launched by the signal-state parent helper"]
    fn signal_state_observer_reports_own_state() {
        let Some(report) = std::env::var_os("CEREBELLUM_SIGNAL_STATE_REPORT") else {
            return;
        };

        let mut mask = 0;
        assert_eq!(
            unsafe { sigprocmask(SIG_BLOCK, std::ptr::null(), &mut mask) },
            0
        );
        let disposition = unsafe { signal(SIGUSR1, std::ptr::null()) } as usize;
        fs::write(report, format!("{mask}\n{disposition}\n")).expect("write observed signal state");
    }

    /// Written by the observer to its own stdout and stderr. Its presence in a
    /// stream the launching process can read is the leak under test.
    const STDIO_MARKER: &str = "cerebellum-stdio-leak-marker";

    /// Run the stdio helper with piped standard streams and return what the
    /// observer reported about its descriptors plus everything that reached the
    /// helper's stdout and stderr.
    ///
    /// The helper is a separate process so that its fd 1 and 2 are pipes this
    /// test reads, standing in for the daemon's capture of the module's stderr.
    /// `mode` chooses how the helper launches the observer: `barred` goes
    /// through `spawn_barred`, `inherited` uses a plain `Command` that inherits
    /// the helper's streams and so must visibly leak.
    fn observe_standard_streams(name: &str, mode: &str) -> (String, String, String) {
        let directory = TestDirectory::new(name);
        let report = directory.join("stdio");
        let helper = std::env::current_exe().expect("test executable");
        let output = Command::new(helper)
            .arg("--ignored")
            .arg("--exact")
            .arg("launch::tests::stdio_parent_launches_observer")
            .env("CEREBELLUM_STDIO_REPORT", &report)
            .env("CEREBELLUM_STDIO_SPAWN", mode)
            // A pipe rather than /dev/null, so the inherited control cannot
            // read as /dev/null on fd 0 by accident.
            .stdin(std::process::Stdio::piped())
            .output()
            .expect("run stdio parent helper");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(
            output.status.code(),
            Some(0),
            "stdio helper failed: {}\nstdout: {stdout}\nstderr: {stderr}",
            output.status
        );
        let report = fs::read_to_string(report).expect("observer wrote its descriptor report");
        (report, stdout, stderr)
    }

    #[test]
    fn the_target_writes_its_standard_streams_to_dev_null() {
        let _serial = serialize_launch_fixtures();
        let (report, stdout, stderr) = observe_standard_streams("stdio-barred", "barred");
        assert!(
            !stderr.contains(STDIO_MARKER),
            "the target's stderr reached the launcher's stderr: {stderr:?}"
        );
        assert!(
            !stdout.contains(STDIO_MARKER),
            "the target's stdout reached the launcher's stdout: {stdout:?}"
        );
        // Access mode 0 is O_RDONLY, 1 is O_WRONLY.
        assert_eq!(report, "0 null 0\n1 null 1\n2 null 1\n");
    }

    /// The positive control for the test above: an observer that does inherit
    /// the helper's streams is seen to deliver the marker, so the absence
    /// asserted above is not a capture that could never see anything.
    #[test]
    fn an_inheriting_child_is_seen_to_leak_the_marker() {
        let _serial = serialize_launch_fixtures();
        let (report, stdout, stderr) = observe_standard_streams("stdio-inherited", "inherited");
        assert!(stderr.contains(STDIO_MARKER), "stderr capture: {stderr:?}");
        assert!(stdout.contains(STDIO_MARKER), "stdout capture: {stdout:?}");
        assert!(
            report.contains("1 other") && report.contains("2 other"),
            "inherited pipes read as /dev/null: {report:?}"
        );
    }

    #[test]
    #[ignore = "launched by the standard-stream tests"]
    fn stdio_parent_launches_observer() {
        let Some(report) = std::env::var_os("CEREBELLUM_STDIO_REPORT") else {
            return;
        };
        let mode = std::env::var("CEREBELLUM_STDIO_SPAWN").expect("spawn mode");
        // The inheriting control runs the same copy, so both modes start the
        // same image and differ only in how they are launched.
        let executable = relocated_test_executable();
        let observer = [
            OsString::from("--ignored"),
            OsString::from("--exact"),
            OsString::from("launch::tests::stdio_observer_reports_own_descriptors"),
        ];
        match mode.as_str() {
            "barred" => {
                let (command_read, _command_write, _response_read, response_write) =
                    cdp_descriptors();
                spawn_barred(
                    &executable,
                    &observer,
                    &[(OsString::from("CEREBELLUM_STDIO_REPORT"), report)],
                    command_read.as_raw_fd(),
                    response_write.as_raw_fd(),
                )
                .expect("spawn barred stdio observer")
                .release()
                .expect("release stdio observer")
                .wait()
                .expect("reap stdio observer");
            }
            "inherited" => {
                let status = Command::new(&executable)
                    .args(&observer)
                    .env("CEREBELLUM_STDIO_REPORT", report)
                    .status()
                    .expect("run inheriting stdio observer");
                assert!(status.success(), "inheriting observer failed: {status}");
            }
            other => panic!("unknown spawn mode {other:?}"),
        }
    }

    #[test]
    #[ignore = "launched by the stdio parent helper"]
    fn stdio_observer_reports_own_descriptors() {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let Some(report) = std::env::var_os("CEREBELLUM_STDIO_REPORT") else {
            return;
        };
        let null = fs::metadata("/dev/null").expect("stat /dev/null");
        let mut lines = String::new();
        for fd in 0..=2 {
            // SAFETY: fd is open for the life of this process; ManuallyDrop
            // keeps the borrowed File from closing it.
            let file = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
            let metadata = file.metadata().expect("fstat standard descriptor");
            let is_null = metadata.file_type().is_char_device() && metadata.rdev() == null.rdev();
            let access = unsafe { fcntl(fd, F_GETFL) } & O_ACCMODE;
            let kind = if is_null { "null" } else { "other" };
            lines.push_str(&format!("{fd} {kind} {access}\n"));
        }
        fs::write(report, lines).expect("write descriptor report");
        // Raw writes, because the test harness captures print! output.
        let marker = format!("{STDIO_MARKER}\n");
        write_all_raw(1, marker.as_bytes()).expect("write marker to stdout");
        write_all_raw(2, marker.as_bytes()).expect("write marker to stderr");
    }

    #[test]
    fn barrier_holds_before_release_and_release_executes_once() {
        let _serial = serialize_launch_fixtures();
        let directory = TestDirectory::new("release");
        let effect = directory.join("effect");
        let script = format!("printf executed >> '{}'; exit 0", effect.display());
        let child = spawn_shell(&script);
        let generation = child.generation();

        // Give an incorrectly unsuspended target a real opportunity to create
        // its effect. The deadline only bounds the test; the assertion is the
        // absence of the target's filesystem effect, not elapsed time.
        let observation_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < observation_deadline && !effect.exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            fs::read(&effect)
                .expect_err("the effect must not exist")
                .kind(),
            io::ErrorKind::NotFound,
            "the suspended target produced its effect before release"
        );

        child
            .release()
            .expect("release exact generation")
            .wait()
            .expect("guardian reaps target");
        assert_eq!(
            fs::read_to_string(&effect).expect("released target wrote effect"),
            "executed"
        );
        assert_eq!(
            process_start_time(generation.pid),
            ProcessStartTime::NoSuchProcess,
            "the target was not reaped after its effect"
        );
        assert_reaped_by_launcher(generation.pid);
    }

    #[test]
    fn release_refuses_a_process_generation_that_no_longer_matches() {
        let _serial = serialize_launch_fixtures();
        let (command_read, _command_write, _response_read, response_write) = cdp_descriptors();
        let mut child = spawn_barred(
            Path::new("/bin/sleep"),
            &[OsString::from("30")],
            &[],
            command_read.as_raw_fd(),
            response_write.as_raw_fd(),
        )
        .expect("spawn suspended sleep");
        let pid = child.generation().pid;
        child.generation.start_time_micros += 1;

        assert_eq!(
            child.release().map(|_| ()),
            Err(ProcessControlError::GenerationChanged)
        );
        assert_eq!(process_start_time(pid), ProcessStartTime::NoSuchProcess);
    }

    #[test]
    fn termination_reaps_a_barred_target_without_running_it() {
        let _serial = serialize_launch_fixtures();
        let directory = TestDirectory::new("terminate");
        let effect = directory.join("effect");
        let child = spawn_shell(&format!("printf ran > '{}'; sleep 30", effect.display()));
        let generation = child.generation();

        child.terminate_and_reap().expect("terminate and reap");

        assert_eq!(
            fs::read(&effect)
                .expect_err("terminated target must not run")
                .kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            process_start_time(generation.pid),
            ProcessStartTime::NoSuchProcess
        );
        assert_reaped_by_launcher(generation.pid);
    }

    #[test]
    fn released_termination_reaps_the_target_in_the_launcher() {
        let _serial = serialize_launch_fixtures();
        let released = spawn_shell("sleep 30")
            .release()
            .expect("release exact generation");
        let generation = released.generation();

        released
            .terminate_and_reap()
            .expect("terminate and reap released target");

        assert_eq!(
            process_start_time(generation.pid),
            ProcessStartTime::NoSuchProcess
        );
        assert_reaped_by_launcher(generation.pid);
    }

    #[test]
    fn reaping_an_exited_released_target_reaps_it_in_the_launcher() {
        let _serial = serialize_launch_fixtures();
        let released = spawn_shell("exit 0")
            .release()
            .expect("release exact generation");
        let generation = released.generation();
        assert!(released
            .watch_exit()
            .expect("watch the target")
            .wait(Duration::from_secs(5))
            .expect("observe the exit"));

        released.reap_exited().expect("reap the exited target");

        assert_reaped_by_launcher(generation.pid);
    }

    /// A target that is still running is left running, not waited out and not
    /// killed by the handle's destructor, once the reap budget is spent.
    #[test]
    fn reaping_a_running_released_target_gives_up_within_the_budget() {
        let _serial = serialize_launch_fixtures();
        let released = spawn_shell("exec /bin/sleep 30")
            .release()
            .expect("release exact generation");
        let generation = released.generation();
        let started = Instant::now();

        assert_eq!(
            released.reap_exited(),
            Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
        );

        let elapsed = started.elapsed();
        assert!(
            elapsed >= RELEASED_CHILD_CLEANUP_BUDGET
                && elapsed < RELEASED_CHILD_CLEANUP_BUDGET + Duration::from_secs(3),
            "the reap took {elapsed:?}"
        );
        assert_eq!(
            process_start_time(generation.pid),
            ProcessStartTime::Started(generation.start_time_micros),
            "the handle signalled a target it was only asked to reap"
        );
        assert_eq!(
            terminate_exact_generation(generation),
            Ok(TerminationOutcome::Signalled)
        );
        waitpid_status_retry(generation.pid as c_int).expect("reap the killed target");
        assert_reaped_by_launcher(generation.pid);
    }

    #[test]
    fn dropping_a_released_target_kills_and_reaps_it() {
        let _serial = serialize_launch_fixtures();
        let released = spawn_shell("exec /bin/sleep 30")
            .release()
            .expect("release exact generation");
        let generation = released.generation();

        drop(released);

        assert_eq!(
            process_start_time(generation.pid),
            ProcessStartTime::NoSuchProcess
        );
        assert_reaped_by_launcher(generation.pid);
    }

    /// Stop a fixture's guardian and confirm the stop, so the command the
    /// launcher writes next is never read.
    fn stop_guardian(child: &BarredChild) -> (c_int, u64) {
        let guardian = child.guardian_pid;
        // Do not stop a child unless the timeout path can identify it again.
        let ProcessStartTime::Started(start) = process_start_time(guardian as u32) else {
            panic!("the fixture guardian has no readable start time");
        };
        assert_eq!(unsafe { kill(guardian, SIGSTOP) }, 0, "stop the guardian");
        let end = Instant::now() + BARRED_CLEANUP_BUDGET;
        let status = poll_by(&mut KernelTargetCalls(guardian), end, |_| {
            let mut status = 0;
            // SAFETY: this is the fixture's own child. WUNTRACED reports
            // the stop and WNOHANG keeps the setup itself bounded.
            match unsafe { waitpid(guardian, &mut status, WUNTRACED | WNOHANG) } {
                0 => Ok(None),
                pid if pid == guardian => Ok(Some(status)),
                _ => Err(io::Error::last_os_error().kind()),
            }
        })
        .expect("observe the guardian's stop before the setup deadline");
        assert_eq!(status & 0x7f, 0x7f, "the guardian is stopped");
        (guardian, start)
    }

    /// A pre-release command whose guardian is stopped gives up within one
    /// budget and fails, never runs the target, and leaves neither child
    /// waitable by the launcher.
    fn assert_a_stopped_guardian_cannot_hold(
        name: &str,
        command: fn(BarredChild) -> Result<(), ProcessControlError>,
    ) {
        let _serial = serialize_launch_fixtures();
        let directory = TestDirectory::new(name);
        let effect = directory.join("effect");
        let child = spawn_shell(&format!(
            "printf ran > '{}'; exec /bin/sleep 30",
            effect.display()
        ));
        let target = child.generation().pid;
        let (guardian, guardian_start) = stop_guardian(&child);

        let (sender, receiver) = std::sync::mpsc::channel();
        let started = Instant::now();
        let commander = std::thread::spawn(move || {
            let _ = sender.send(command(child));
        });
        let result = receiver.recv_timeout(BARRED_CLEANUP_BUDGET + Duration::from_secs(3));
        let elapsed = started.elapsed();
        if matches!(result, Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
            // A broken command can still be waiting on the stopped child.
            // A slow sender alone isn't evidence the PID still belongs to it.
            if process_start_time(guardian as u32) == ProcessStartTime::Started(guardian_start) {
                let _ = send_sigkill(guardian);
            }
        }
        // A timed-out command may still be blocked even after the rescue
        // attempt. Never wait for its thread to prove it missed the deadline.
        let result = result.expect("the command returned within its budget");
        commander.join().expect("join the command thread");

        assert_eq!(
            result,
            Err(ProcessControlError::Reap(io::ErrorKind::TimedOut)),
            "a stalled guardian must fail the command"
        );
        assert!(
            elapsed < BARRED_CLEANUP_BUDGET + Duration::from_secs(1),
            "took {elapsed:?}"
        );
        assert_eq!(
            fs::read(&effect)
                .expect_err("the target must not run")
                .kind(),
            io::ErrorKind::NotFound
        );
        assert_reaped_by_launcher(guardian as u32);
        assert_reaped_by_launcher(target);
    }

    #[test]
    fn a_stopped_guardian_cannot_hold_a_release_past_its_budget() {
        assert_a_stopped_guardian_cannot_hold("stalled-release", |child| {
            child.release().map(|_released| ())
        });
    }

    #[test]
    fn a_stopped_guardian_cannot_hold_a_termination_past_its_budget() {
        assert_a_stopped_guardian_cannot_hold("stalled-terminate", BarredChild::terminate_and_reap);
    }

    #[test]
    fn the_target_does_not_inherit_an_unintended_parent_descriptor() {
        let _serial = serialize_launch_fixtures();
        let directory = TestDirectory::new("descriptor-authority");
        let authority_path = directory.join("unintended.lock");
        let unintended = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&authority_path)
            .expect("open unintended descriptor");
        // Rust opens files close-on-exec by default. Clear that flag so this test
        // proves the spawn policy closes unspecified descriptors rather than
        // accidentally relying on the caller's descriptor hygiene.
        assert_eq!(unsafe { fcntl(unintended.as_raw_fd(), F_SETFD, 0) }, 0);
        // SAFETY: flock takes a live descriptor and an operation by value.
        assert_eq!(unsafe { flock(unintended.as_raw_fd(), 2) }, 0);
        let (command_read, _command_write, _response_read, response_write) = cdp_descriptors();
        let child = spawn_barred(
            Path::new("/bin/sleep"),
            &[OsString::from("30")],
            &[],
            command_read.as_raw_fd(),
            response_write.as_raw_fd(),
        )
        .expect("spawn suspended sleep");

        let mut descriptors =
            process_descriptors(child.generation().pid).expect("enumerate descriptors");
        descriptors.sort_unstable();
        assert_eq!(descriptors, vec![0, 1, 2, 3, 4]);
        // Descriptor numbers can be reused for intended pipes, so comparing the
        // parent's number would confuse a remapping with inheritance. Drop the
        // parent's lock-bearing descriptor and ask the kernel whether any other
        // process still carries that exact open-file authority.
        drop(unintended);
        let contender = File::open(&authority_path).expect("reopen authority file");
        // The parent can resume before the newly forked guardian is scheduled to
        // close its inherited descriptors. Wait only for that finite setup step;
        // LOCK_EX | LOCK_NB then proves neither process retains the authority.
        let deadline = Instant::now() + Duration::from_secs(2);
        let lock_result = loop {
            let result = unsafe { flock(contender.as_raw_fd(), 2 | 4) };
            if result == 0 || Instant::now() >= deadline {
                break result;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(lock_result, 0);
        child.terminate_and_reap().expect("reap descriptor fixture");
    }

    /// The pipe ends are close-on-exec from creation where macOS offers
    /// `pipe2`, so no concurrent spawn can inherit them in between. macOS 27
    /// exports `pipe2`; older systems fall back to marking each end at once.
    #[test]
    fn pipe_ends_are_close_on_exec_and_use_pipe2_where_macos_has_it() {
        const F_GETFD: c_int = 1;
        let (read_end, write_end) = create_pipe().expect("pipe");
        for end in [&read_end, &write_end] {
            let flags = unsafe { fcntl(end.as_raw_fd(), F_GETFD) };
            assert_eq!(flags & FD_CLOEXEC, FD_CLOEXEC);
        }
        if crate::macos_major_version().is_ok_and(|major| major >= 27) {
            assert!(pipe2_function().is_some(), "macOS 27 exports pipe2");
        }
    }

    /// The subc daemon hands this module its launch nonce on a pipe that is
    /// inheritable by design (it has to survive the daemon's exec). The module
    /// reads and closes it at startup, but the browser launch must not depend
    /// on that: a pipe left open without close-on-exec, on whatever number,
    /// must reach neither the browser nor its guardian. Checked by the pipe
    /// itself: once this process drops its read end, a write fails with
    /// `EPIPE` only if no other process holds a read end.
    #[test]
    fn the_target_does_not_inherit_an_inheritable_pipe() {
        let _serial = serialize_launch_fixtures();
        let (stand_in, stand_in_write) = create_pipe().expect("stand-in pipe");
        // `create_pipe` opens close-on-exec; clear it, as the daemon does for
        // the nonce pipe it hands over.
        assert_eq!(unsafe { fcntl(stand_in.as_raw_fd(), F_SETFD, 0) }, 0);
        let (command_read, _command_write, _response_read, response_write) = cdp_descriptors();
        let child = spawn_barred(
            Path::new("/bin/sleep"),
            &[OsString::from("30")],
            &[],
            command_read.as_raw_fd(),
            response_write.as_raw_fd(),
        )
        .expect("spawn suspended sleep");
        drop(stand_in);
        // The guardian is forked with every descriptor and closes them itself,
        // possibly after this resumes, so allow that finite step to finish.
        let deadline = Instant::now() + Duration::from_secs(2);
        let written = loop {
            let written = write_byte(stand_in_write.as_raw_fd(), b'x');
            if written.is_err() || Instant::now() >= deadline {
                break written;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(
            written,
            Err(io::ErrorKind::BrokenPipe),
            "a spawned process still holds the stand-in pipe's read end"
        );
        child.terminate_and_reap().expect("reap descriptor fixture");
    }

    #[test]
    fn security_framework_validates_the_running_guest_before_reading_identity() {
        let source = include_str!("launch.rs");
        let lookup_pattern = [
            "SecCodeCopyGuestWith",
            "Attributes(std::ptr::null(), attributes, 0, &mut code)",
        ]
        .concat();
        let validation_pattern = ["SecCodeCheck", "Validity(code, 0, std::ptr::null())"].concat();
        let identity_pattern = [
            "SecCodeCopySigning",
            "Information(code, SEC_CS_SIGNING_INFORMATION",
        ]
        .concat();
        let lookup = source
            .find(&lookup_pattern)
            .expect("running-guest lookup call");
        let validation = source
            .find(&validation_pattern)
            .expect("dynamic code validation call");
        let identity = source
            .find(&identity_pattern)
            .expect("validated signing-information call");
        assert!(
            lookup < validation && validation < identity,
            "running code must be looked up and dynamically validated before identity is read"
        );
    }

    #[test]
    fn security_framework_reads_the_actual_suspended_image() {
        let _serial = serialize_launch_fixtures();
        let (command_read, _command_write, _response_read, response_write) = cdp_descriptors();
        let child = spawn_barred(
            Path::new("/bin/sleep"),
            &[OsString::from("30")],
            &[],
            command_read.as_raw_fd(),
            response_write.as_raw_fd(),
        )
        .expect("spawn suspended sleep");

        let identity = executed_image_identity(child.generation().pid).expect("attest sleep image");
        assert_eq!(identity.signing_identifier, "com.apple.sleep");
        assert!(!identity.unique_code_hash.is_empty());
        child
            .terminate_and_reap()
            .expect("reap attestation fixture");
    }

    #[test]
    fn parent_death_before_release_kills_the_suspended_target() {
        let _serial = serialize_launch_fixtures();
        let directory = TestDirectory::new("parent-death");
        let report = directory.join("pid");
        let helper = std::env::current_exe().expect("test executable");
        let status = Command::new(helper)
            .arg("--ignored")
            .arg("--exact")
            .arg("launch::tests::owner_process_exits_before_release")
            .env("CEREBELLUM_BARRIER_HELPER_REPORT", &report)
            .status()
            .expect("run owner helper");
        assert_eq!(status.code(), Some(0), "owner helper failed: {status}");
        let pid: u32 = fs::read_to_string(&report)
            .expect("helper wrote target pid")
            .parse()
            .expect("numeric target pid");

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if process_start_time(pid) == ProcessStartTime::NoSuchProcess {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "target {pid} survived owner death"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "launched by parent_death_before_release_kills_the_suspended_target"]
    fn owner_process_exits_before_release() {
        let Some(report) = std::env::var_os("CEREBELLUM_BARRIER_HELPER_REPORT") else {
            return;
        };
        let child = spawn_shell("sleep 30");
        fs::write(report, child.generation().pid.to_string()).expect("write target pid");
        std::mem::forget(child);
        std::process::exit(0);
    }
}

#[cfg(test)]
mod termination_tests {
    use super::*;
    use std::process::Command;

    /// A pid alone never authorizes a signal.
    ///
    /// Pids are reused. After a crash the recorded pid may belong to an
    /// unrelated program — a shell, an editor, anything the user started since
    /// — so signalling on a pid match would let this module kill a stranger's
    /// process on a machine it does not own. Only the recorded start time
    /// distinguishes the two, and it is the single reason the generation is
    /// captured at launch.
    #[test]
    fn a_pid_whose_start_time_differs_is_never_signalled() {
        // A live process this test owns, standing in for whatever now holds a
        // recycled pid. Killing it would be the defect.
        let mut victim = Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn a process to protect");
        let pid = victim.id();
        let real_start = match process_start_time(pid) {
            ProcessStartTime::Started(start) => start,
            other => panic!("could not read a start time: {other:?}"),
        };

        // The same pid, recorded with a generation that is not this process.
        let stale = ProcessGeneration {
            pid,
            start_time_micros: real_start - 1,
        };

        let outcome = terminate_exact_generation(stale).expect("a mismatch is not a failure");

        assert_eq!(
            outcome,
            TerminationOutcome::AlreadyGoneOrReplaced,
            "a mismatched generation must report nothing was signalled"
        );
        assert!(
            matches!(process_start_time(pid), ProcessStartTime::Started(start) if start == real_start),
            "an unrelated process holding the recorded pid was killed"
        );

        let _ = victim.kill();
        let _ = victim.wait();
    }

    /// The matching generation is signalled, so the refusal above is not simply
    /// a function that never signals anything.
    #[test]
    fn the_exact_generation_is_signalled() {
        let mut target = Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn a target");
        let pid = target.id();
        let start = match process_start_time(pid) {
            ProcessStartTime::Started(start) => start,
            other => panic!("could not read a start time: {other:?}"),
        };

        let outcome = terminate_exact_generation(ProcessGeneration {
            pid,
            start_time_micros: start,
        })
        .expect("terminating the exact generation");

        assert_eq!(outcome, TerminationOutcome::Signalled);
        let _ = target.wait();
    }
}

/// The cleanup of a released child, driven through scripted kernel calls so a
/// stalled, refused or interrupted call happens on demand and every call the
/// cleanup makes can be checked.
#[cfg(test)]
mod released_reap_tests {
    use super::*;
    use crate::barred_cleanup::REAP_POLL_INTERVAL;
    use std::collections::VecDeque;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Call {
        ReadGeneration,
        Kill,
        TryReap,
        Pause(Duration),
    }

    /// Scripted answers on a clock that moves only when the cleanup looks at
    /// it or pauses: each reading advances it one millisecond, standing in for
    /// the time real calls take, and a pause advances it by the pause.
    struct ScriptedCalls {
        generation: GenerationReading,
        kill: Result<(), io::ErrorKind>,
        reaps: VecDeque<Result<bool, io::ErrorKind>>,
        /// The answer to every reap attempt after `reaps` runs out.
        then: Result<bool, io::ErrorKind>,
        start: Instant,
        elapsed: Duration,
        calls: Vec<Call>,
    }

    impl ScriptedCalls {
        /// A child that never becomes reapable unless `reaping` says so.
        fn new(generation: GenerationReading) -> Self {
            Self {
                generation,
                kill: Ok(()),
                reaps: VecDeque::new(),
                then: Ok(false),
                start: Instant::now(),
                elapsed: Duration::ZERO,
                calls: Vec::new(),
            }
        }

        fn reaping(
            mut self,
            first: impl IntoIterator<Item = Result<bool, io::ErrorKind>>,
            then: Result<bool, io::ErrorKind>,
        ) -> Self {
            self.reaps = first.into_iter().collect();
            self.then = then;
            self
        }

        fn count(&self, call: Call) -> usize {
            self.calls.iter().filter(|made| **made == call).count()
        }

        fn pauses(&self) -> Vec<Duration> {
            self.calls
                .iter()
                .filter_map(|call| match call {
                    Call::Pause(duration) => Some(*duration),
                    _ => None,
                })
                .collect()
        }
    }

    impl OwnedChildCalls for ScriptedCalls {
        fn read_generation(&mut self) -> GenerationReading {
            self.calls.push(Call::ReadGeneration);
            self.generation
        }

        fn send_kill(&mut self) -> Result<(), io::ErrorKind> {
            self.calls.push(Call::Kill);
            self.kill
        }

        fn try_reap(&mut self) -> Result<bool, io::ErrorKind> {
            self.calls.push(Call::TryReap);
            self.reaps.pop_front().unwrap_or(self.then)
        }
    }

    impl Clock for ScriptedCalls {
        fn now(&mut self) -> Instant {
            self.elapsed += Duration::from_millis(1);
            self.start + self.elapsed
        }

        fn pause(&mut self, duration: Duration) {
            self.calls.push(Call::Pause(duration));
            self.elapsed += duration;
        }
    }

    /// The whole attempt stays within one budget, give or take the last pause
    /// and the scripted clock's own millisecond steps.
    fn assert_within_one_budget(calls: &ScriptedCalls) {
        assert!(
            calls.elapsed >= RELEASED_CHILD_CLEANUP_BUDGET,
            "gave up early, after {:?}",
            calls.elapsed
        );
        assert!(
            calls.elapsed <= RELEASED_CHILD_CLEANUP_BUDGET + 2 * REAP_POLL_INTERVAL,
            "took {:?}",
            calls.elapsed
        );
        assert!(calls
            .pauses()
            .iter()
            .all(|pause| !pause.is_zero() && *pause <= REAP_POLL_INTERVAL));
    }

    #[test]
    fn a_killed_child_that_never_becomes_reapable_times_out_by_one_deadline() {
        let mut calls = ScriptedCalls::new(GenerationReading::Exact);
        let mut state = ReapState::default();

        assert_eq!(
            state.terminate(&mut calls),
            Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
        );

        assert!(!state.reaped);
        assert_eq!(calls.count(Call::ReadGeneration), 1);
        assert_eq!(calls.count(Call::Kill), 1);
        assert_eq!(calls.calls[..2], [Call::ReadGeneration, Call::Kill]);
        assert_within_one_budget(&calls);
    }

    #[test]
    fn drop_after_a_failed_or_timed_out_attempt_neither_signals_nor_waits() {
        type Attempt = fn(&mut ReapState, &mut ScriptedCalls);
        let attempts: [(&str, Attempt); 3] = [
            ("timed-out termination", |state, calls| {
                let _ = state.terminate(calls);
            }),
            ("timed-out reap", |state, calls| {
                let _ = state.reap_exited(calls);
            }),
            ("refused signal", |state, calls| {
                calls.kill = Err(io::ErrorKind::PermissionDenied);
                let _ = state.terminate(calls);
            }),
        ];
        for (name, attempt) in attempts {
            let mut state = ReapState::default();
            attempt(
                &mut state,
                &mut ScriptedCalls::new(GenerationReading::Exact),
            );
            assert!(!state.reaped, "{name}");

            let mut later = ScriptedCalls::new(GenerationReading::Exact);
            state.drop_cleanup(&mut later);

            assert!(later.calls.is_empty(), "{name}: drop ran a second cleanup");
        }
    }

    #[test]
    fn an_unreadable_generation_is_never_signalled_and_gets_one_non_blocking_reap() {
        for (reap, reaped) in [(Ok(false), false), (Ok(true), true)] {
            let mut calls = ScriptedCalls::new(GenerationReading::Unreadable).reaping([], reap);
            let mut state = ReapState::default();

            assert_eq!(
                state.terminate(&mut calls),
                Err(ProcessControlError::GenerationChanged)
            );

            assert_eq!(calls.calls, [Call::ReadGeneration, Call::TryReap]);
            assert_eq!(state.reaped, reaped);
        }

        // The destructor's own cleanup takes the same care.
        let mut calls = ScriptedCalls::new(GenerationReading::Unreadable);
        let mut state = ReapState::default();
        state.drop_cleanup(&mut calls);
        assert_eq!(calls.calls, [Call::ReadGeneration, Call::TryReap]);
    }

    #[test]
    fn a_replaced_generation_is_neither_signalled_nor_reaped() {
        let mut calls = ScriptedCalls::new(GenerationReading::Replaced).reaping([], Ok(true));
        let mut state = ReapState::default();

        assert_eq!(
            state.terminate(&mut calls),
            Err(ProcessControlError::GenerationChanged)
        );

        assert_eq!(calls.calls, [Call::ReadGeneration]);
        assert!(!state.reaped);
    }

    #[test]
    fn a_refused_signal_gets_one_non_blocking_reap_and_no_wait() {
        let mut calls = ScriptedCalls::new(GenerationReading::Exact);
        calls.kill = Err(io::ErrorKind::PermissionDenied);
        let mut state = ReapState::default();

        assert_eq!(
            state.terminate(&mut calls),
            Err(ProcessControlError::Signal(io::ErrorKind::PermissionDenied))
        );

        assert_eq!(
            calls.calls,
            [Call::ReadGeneration, Call::Kill, Call::TryReap]
        );
        assert!(!state.reaped);
    }

    #[test]
    fn an_absent_generation_is_reaped_without_a_signal() {
        let mut calls =
            ScriptedCalls::new(GenerationReading::Absent).reaping([Ok(false)], Ok(true));
        let mut state = ReapState::default();

        assert_eq!(
            state.terminate(&mut calls),
            Err(ProcessControlError::GenerationChanged)
        );

        assert_eq!(calls.count(Call::Kill), 0);
        assert_eq!(calls.count(Call::TryReap), 2);
        assert!(state.reaped);
    }

    #[test]
    fn a_killed_child_is_reaped_once_it_becomes_reapable() {
        let mut calls =
            ScriptedCalls::new(GenerationReading::Exact).reaping([Ok(false), Ok(false)], Ok(true));
        let mut state = ReapState::default();

        assert_eq!(state.terminate(&mut calls), Ok(()));

        assert!(state.reaped);
        assert_eq!(calls.count(Call::Kill), 1);
        assert_eq!(calls.count(Call::TryReap), 3);
        assert_eq!(calls.pauses(), [REAP_POLL_INTERVAL, REAP_POLL_INTERVAL]);

        let mut later = ScriptedCalls::new(GenerationReading::Exact);
        state.drop_cleanup(&mut later);
        assert!(later.calls.is_empty());
    }

    #[test]
    fn interrupted_reaps_retry_at_once_but_never_past_the_deadline() {
        let interrupted = Err(io::ErrorKind::Interrupted);
        let mut calls = ScriptedCalls::new(GenerationReading::Exact)
            .reaping([interrupted, interrupted, interrupted], Ok(true));
        let mut state = ReapState::default();

        assert_eq!(state.terminate(&mut calls), Ok(()));
        assert_eq!(calls.count(Call::TryReap), 4);
        assert!(calls.pauses().is_empty());

        // Interrupted forever: the deadline still ends it.
        let mut calls = ScriptedCalls::new(GenerationReading::Exact).reaping([], interrupted);
        let mut state = ReapState::default();

        assert_eq!(
            state.terminate(&mut calls),
            Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
        );
        assert!(!state.reaped);
        assert_within_one_budget(&calls);
    }

    #[test]
    fn a_reap_failure_other_than_an_interruption_ends_the_attempt_at_once() {
        let mut calls =
            ScriptedCalls::new(GenerationReading::Exact).reaping([], Err(io::ErrorKind::Other));
        let mut state = ReapState::default();

        assert_eq!(
            state.terminate(&mut calls),
            Err(ProcessControlError::Reap(io::ErrorKind::Other))
        );
        assert_eq!(calls.count(Call::TryReap), 1);
        assert!(calls.pauses().is_empty());
    }

    #[test]
    fn reaping_an_observed_exit_never_reads_the_generation_or_signals() {
        let mut calls = ScriptedCalls::new(GenerationReading::Exact).reaping([Ok(false)], Ok(true));
        let mut state = ReapState::default();

        assert_eq!(state.reap_exited(&mut calls), Ok(()));

        assert_eq!(
            calls.calls,
            [
                Call::TryReap,
                Call::Pause(REAP_POLL_INTERVAL),
                Call::TryReap
            ]
        );
        assert!(state.reaped);

        let mut calls = ScriptedCalls::new(GenerationReading::Exact);
        let mut state = ReapState::default();
        assert_eq!(
            state.reap_exited(&mut calls),
            Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
        );
        assert_eq!(calls.count(Call::ReadGeneration), 0);
        assert_eq!(calls.count(Call::Kill), 0);
        assert_within_one_budget(&calls);
    }

    #[test]
    fn a_drop_with_no_earlier_attempt_cleans_up_exactly_once() {
        let mut calls = ScriptedCalls::new(GenerationReading::Exact).reaping([], Ok(true));
        let mut state = ReapState::default();

        state.drop_cleanup(&mut calls);

        assert_eq!(
            calls.calls,
            [Call::ReadGeneration, Call::Kill, Call::TryReap]
        );
        assert!(state.reaped);

        // A child that is never reaped still gets only the one budget.
        let mut calls = ScriptedCalls::new(GenerationReading::Exact);
        let mut state = ReapState::default();
        state.drop_cleanup(&mut calls);
        assert_within_one_budget(&calls);
        let mut later = ScriptedCalls::new(GenerationReading::Exact);
        state.drop_cleanup(&mut later);
        assert!(later.calls.is_empty());
    }
}

/// A source scan that keeps tests from launching this crate's test binary in
/// place through `spawn_barred` or its variants.
///
/// Those launches disclaim privacy responsibility, so macOS asks for
/// permissions in the child's own name. A test binary started from the build
/// directory, which may sit on an external disk that macOS treats as
/// removable, makes macOS prompt the person at the desk about access to a
/// removable volume, once per rebuild. Tests start a copy under `/tmp`
/// instead (`relocated_test_executable` in the launch tests). Nothing at run
/// time shows the difference, so the scan reads the source.
///
/// The scan reads every file under `src/` and `tests/`, production code
/// included, because this crate never starts its own image disclaimed outside
/// tests. Comments and the contents of string literals are blanked before
/// matching. A call is flagged when its first argument mentions
/// `current_exe`, or is a single variable whose closest `let` within the
/// same function mentions it. An image reached through another function's
/// return value is not followed.
#[cfg(test)]
mod disclaimed_launch_scan_tests {
    use std::path::{Path, PathBuf};

    /// The source with comments and the contents of string and char literals
    /// replaced by spaces. Line breaks are kept, so line numbers still match.
    fn code_only(source: &str) -> String {
        let source: Vec<char> = source.chars().collect();
        let at = |index: usize| source.get(index).copied();
        let mut code = source.clone();
        let blank = |code: &mut Vec<char>, from: usize, to: usize| {
            let to = to.min(code.len());
            for c in &mut code[from..to] {
                if *c != '\n' {
                    *c = ' ';
                }
            }
        };
        let is_identifier = |c: char| c.is_alphanumeric() || c == '_';
        let mut index = 0;
        while index < source.len() {
            let c = source[index];
            if c == '/' && at(index + 1) == Some('/') {
                let end = (index..source.len())
                    .find(|&position| source[position] == '\n')
                    .unwrap_or(source.len());
                blank(&mut code, index, end);
                index = end;
            } else if c == '/' && at(index + 1) == Some('*') {
                // Block comments nest in Rust.
                let mut depth = 0;
                let mut position = index;
                while position < source.len() {
                    if source[position] == '/' && at(position + 1) == Some('*') {
                        depth += 1;
                        position += 2;
                    } else if source[position] == '*' && at(position + 1) == Some('/') {
                        depth -= 1;
                        position += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        position += 1;
                    }
                }
                blank(&mut code, index, position);
                index = position;
            } else if c == '"' {
                let mut position = index + 1;
                while position < source.len() && source[position] != '"' {
                    if source[position] == '\\' {
                        position += 1;
                    }
                    position += 1;
                }
                blank(&mut code, index, position + 1);
                index = position + 1;
            } else if c == '\'' {
                // A char literal, or else a lifetime, which is left alone.
                if at(index + 1) == Some('\\') {
                    let end = (index + 3..source.len())
                        .find(|&position| source[position] == '\'')
                        .unwrap_or(source.len());
                    blank(&mut code, index, end + 1);
                    index = end + 1;
                } else if at(index + 2) == Some('\'') {
                    blank(&mut code, index, index + 3);
                    index += 3;
                } else {
                    index += 1;
                }
            } else if is_identifier(c) {
                // Whole identifiers at a time, so only a standalone `r` or
                // `br` can open a raw string.
                let start = index;
                while index < source.len() && is_identifier(source[index]) {
                    index += 1;
                }
                let word: String = source[start..index].iter().collect();
                if word == "r" || word == "br" {
                    let hashes = (index..source.len())
                        .take_while(|&position| source[position] == '#')
                        .count();
                    if at(index + hashes) == Some('"') {
                        let mut position = index + hashes + 1;
                        while position < source.len()
                            && !(source[position] == '"'
                                && (1..=hashes).all(|offset| at(position + offset) == Some('#')))
                        {
                            position += 1;
                        }
                        let end = position + 1 + hashes;
                        blank(&mut code, start, end);
                        index = end;
                    }
                }
            } else {
                index += 1;
            }
        }
        code.into_iter().collect()
    }

    /// Identifiers, `::`, and every other non-space character on its own,
    /// each with its 1-based line number. Layout and line breaks only
    /// separate tokens, so a call split over lines reads like a one-liner.
    fn tokens(code: &str) -> Vec<(usize, &str)> {
        let is_identifier = |c: char| c.is_alphanumeric() || c == '_';
        let mut found = Vec::new();
        for (index, line) in code.lines().enumerate() {
            let mut rest = line;
            while let Some(first) = rest.chars().next() {
                let length = if first.is_whitespace() {
                    rest = &rest[first.len_utf8()..];
                    continue;
                } else if is_identifier(first) {
                    rest.find(|c: char| !is_identifier(c)).unwrap_or(rest.len())
                } else if rest.starts_with("::") {
                    2
                } else {
                    first.len_utf8()
                };
                found.push((index + 1, &rest[..length]));
                rest = &rest[length..];
            }
        }
        found
    }

    /// The tokens up to the first `,`, `;` or closing bracket at the starting
    /// depth: one argument of a call, or the rest of a `let` statement.
    fn until_separator<'a>(tokens: &[(usize, &'a str)]) -> Vec<&'a str> {
        let mut depth = 0_i32;
        let mut taken = Vec::new();
        for &(_, token) in tokens {
            match token {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" if depth == 0 => break,
                ")" | "]" | "}" => depth -= 1,
                "," | ";" if depth == 0 => break,
                _ => {}
            }
            taken.push(token);
        }
        taken
    }

    /// The initializer of the closest `let name = ..;` before the end of
    /// `before`, looking back no further than the enclosing `fn`.
    fn binding<'a>(before: &[(usize, &'a str)], name: &str) -> Option<Vec<&'a str>> {
        for index in (0..before.len()).rev() {
            match before[index].1 {
                "fn" => return None,
                "let" => {}
                _ => continue,
            }
            let mut position = index + 1;
            if before.get(position).map(|token| token.1) == Some("mut") {
                position += 1;
            }
            if before.get(position).map(|token| token.1) != Some(name) {
                continue;
            }
            let equals = (position..before.len()).find(|&next| before[next].1 == "=")?;
            return Some(until_separator(&before[equals + 1..]));
        }
        None
    }

    /// How many `spawn_barred*` calls the source makes, and the lines of those
    /// that launch the running test binary from where it was built: the
    /// executable argument mentions `current_exe`, either in the call itself
    /// or in the `let` that bound the variable passed. Such a launch disclaims
    /// responsibility for an image that may sit on a removable volume.
    fn disclaimed_test_binary_launches(source: &str) -> (usize, Vec<usize>) {
        let code = code_only(source);
        let tokens = tokens(&code);
        let mut calls = 0;
        let mut violations = Vec::new();
        for (index, &(line, word)) in tokens.iter().enumerate() {
            let is_call = word.starts_with("spawn_barred")
                && tokens.get(index + 1).map(|token| token.1) == Some("(")
                && (index == 0 || tokens[index - 1].1 != "fn");
            if !is_call {
                continue;
            }
            calls += 1;
            let argument = until_separator(&tokens[index + 2..]);
            let names_own_image = argument.contains(&"current_exe");
            let variable: Vec<&str> = argument
                .iter()
                .copied()
                .filter(|token| *token != "&")
                .collect();
            let bound_to_own_image = match variable.as_slice() {
                [name] => binding(&tokens[..index], name)
                    .is_some_and(|initializer| initializer.contains(&"current_exe")),
                _ => false,
            };
            if names_own_image || bound_to_own_image {
                violations.push(line);
            }
        }
        (calls, violations)
    }

    fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries {
            let path = entry.expect("source directory entry").path();
            if path.is_dir() {
                rust_files(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }

    #[test]
    fn no_test_launches_the_test_binary_in_place_with_responsibility_disclaimed() {
        let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        rust_files(&crate_root.join("src"), &mut files);
        rust_files(&crate_root.join("tests"), &mut files);
        let mut calls = 0;
        let mut violations = Vec::new();
        for file in &files {
            let source = std::fs::read_to_string(file).expect("read a source file");
            let (found, lines) = disclaimed_test_binary_launches(&source);
            calls += found;
            for line in lines {
                let relative = file.strip_prefix(crate_root).unwrap_or(file);
                violations.push(format!("{}:{line}", relative.display()));
            }
        }
        // An empty report means nothing if the walk found no files or the
        // matcher recognised no calls. The crate made eleven such calls when
        // this was written, eight of them in the launch tests.
        assert!(
            files.len() > 10 && calls > 5,
            "the scan read {} files and saw {calls} spawn_barred calls; it is not looking",
            files.len()
        );
        assert!(
            violations.is_empty(),
            "these launches disclaim responsibility for the test binary in its build \
             directory, which makes macOS prompt about a removable volume when that \
             directory is on an external disk; launch relocated_test_executable() \
             instead: {violations:?}"
        );
    }

    #[test]
    fn the_scan_flags_a_planted_launch_of_the_test_binary_in_place() {
        let cases: &[(&str, &str, usize)] = &[
            (
                "the image named in the call",
                "fn t() {\n    spawn_barred(&std::env::current_exe().unwrap(), &[], &[], 3, 4);\n}\n",
                2,
            ),
            (
                "the image bound to a variable first",
                "fn t() {\n    let executable = std::env::current_exe().expect(\"x\");\n    \
                 let child = spawn_barred(\n        &executable,\n        &[],\n    );\n}\n",
                3,
            ),
            (
                "a mutable binding and the responsibility variant",
                "fn t() {\n    let mut helper = current_exe().unwrap();\n    \
                 spawn_barred_with_responsibility(&helper, &[], &[], 3, 4, true);\n}\n",
                3,
            ),
            (
                "the stdin variant, split over lines",
                "fn t() {\n    spawn_barred_stdin(\n        std::env::current_exe()\n            \
                 .unwrap()\n            .as_path(),\n        &[],\n    );\n}\n",
                2,
            ),
        ];
        for (case, source, line) in cases {
            let (calls, violations) = disclaimed_test_binary_launches(source);
            assert_eq!(calls, 1, "case {case:?}: the call was not recognised");
            assert_eq!(
                violations,
                vec![*line],
                "case {case:?}: the planted launch was not flagged on its line"
            );
        }
    }

    #[test]
    fn the_scan_ignores_comments_strings_and_relocated_launches() {
        let source = r##"
// spawn_barred(&std::env::current_exe().unwrap(), &[], &[], 3, 4);
/* spawn_barred(&std::env::current_exe().unwrap()) /* nested */ still a comment */
const NOTE: &str = "spawn_barred(&std::env::current_exe().unwrap(), \" ) ";
const RAW: &str = r#"spawn_barred(&std::env::current_exe().unwrap(), "quoted")"#;
const QUOTE: char = '"';
fn relocated() {
    let executable = relocated_test_executable();
    spawn_barred(&executable, &[], &[], 3, 4);
}
fn inherited() {
    let helper = std::env::current_exe().expect("test executable");
    Command::new(&helper).status();
}
fn spawn_barred(executable: &Path) {}
fn shell() {
    let executable = std::env::current_exe().unwrap();
    drop(executable);
}
fn other() {
    spawn_barred(&executable, &[], &[], 3, 4);
}
"##;
        let (calls, violations) = disclaimed_test_binary_launches(source);
        // Two real calls: the relocated launch and the one in `other`, whose
        // `executable` is not bound in its own function.
        assert_eq!(calls, 2, "the scan miscounted calls");
        assert!(
            violations.is_empty(),
            "comments, strings or a relocated launch were flagged: {violations:?}"
        );
    }
}
#[test]
fn cursor_helper_private_reply_pipe_is_separate_from_standard_output() {
    use std::io::{Read, Write};
    let (barred, commands, replies) = spawn_barred_cursor(
        Path::new("/bin/sh"),
        &[
            "-c".into(),
            "read line; printf '%s\\n' \"$line\" >&4; printf 'must-not-reach-reply'".into(),
        ],
    )
    .unwrap();
    let child = barred.release().unwrap();
    std::fs::File::from(commands)
        .write_all(b"private-query\n")
        .unwrap();
    let mut reply = String::new();
    std::fs::File::from(replies)
        .read_to_string(&mut reply)
        .unwrap();
    child.wait().unwrap();
    assert_eq!(reply, "private-query\n");
}
