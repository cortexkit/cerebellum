//! Narrow seams over Linux process primitives and the read-only EDS transport.
//!
//! This crate exists so the platform-neutral crates can keep their exact
//! `#![forbid(unsafe_code)]` boundary. It returns raw process readings and
//! performs the small ptrace barrier that requires syscalls. Its EDS transport
//! exposes raw source objects without depending on cerebellum's ability policy.
//! Callers decide what a path, digest, build ID, or missing reading means.
//!
//! The native-messaging bridge derives Linux peer and package evidence here;
//! the callers own transport, deadlines, and the admission sequence.

#[cfg(all(target_os = "linux", feature = "desk-probe", not(debug_assertions)))]
compile_error!("desk-probe requires debug assertions");

#[cfg(all(target_os = "linux", feature = "desk-probe"))]
#[macro_export]
#[doc(hidden)]
macro_rules! desk_step {
    ($function:expr, $request:expr, $result:expr) => {
        $crate::desk_trace::Step::start($function, $request).result($result)
    };
}

#[cfg(all(target_os = "linux", not(feature = "desk-probe")))]
macro_rules! desk_step {
    ($function:expr, $request:expr, $result:expr) => {
        $result
    };
}

#[cfg(target_os = "linux")]
pub mod atspi;
#[cfg(target_os = "linux")]
pub mod bridge;
#[cfg(all(target_os = "linux", feature = "desk-probe"))]
#[doc(hidden)]
pub mod desk_trace;
#[cfg(target_os = "linux")]
pub mod eds;
// The exec-stop state machine has no syscalls, so its loop and bounds remain
// testable where launching a Linux tracee is impossible.
#[cfg(any(target_os = "linux", test))]
mod exec_stop;
/// Ask glibc to give freed memory back to the system. It keeps what a finished
/// call freed for its next one, which may never come. Measured with glibc 2.41:
/// 66 MB of a freed JSON tree returned in 2 ms, and nothing if small pieces in
/// use are left on every page.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn return_freed_memory() {
    // SAFETY: malloc_trim takes the allocator's own locks and may run beside
    // allocations on other threads.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(target_os = "linux")]
pub mod identity;
#[cfg(target_os = "linux")]
pub use identity::desktop_entry;
#[cfg(target_os = "linux")]
mod launch;
// Reads a file and nothing else, so its checks run on every Unix.
#[cfg(any(target_os = "linux", all(test, unix)))]
mod machine_id;
#[cfg(target_os = "linux")]
pub use machine_id::machine_id;
#[cfg(target_os = "linux")]
pub mod session;
#[cfg(target_os = "linux")]
pub mod x11;
// Parsing procfs stays compiled under tests off Linux so the field-boundary
// checks remain exercised where launching a Linux tracee is impossible.
#[cfg(any(target_os = "linux", test))]
mod linux;

// The export gate matches the module gate. A platform-neutral parser compiled
// only for tests must keep its public surface there or deny-warnings reads it
// as unused code.
#[cfg(target_os = "linux")]
pub use launch::{
    desktop_reaper_wait_failures, executed_image_identity, open_mapped_executable,
    place_desktop_scope, process_descriptors, spawn_barred, spawn_barred_until,
    spawn_desktop_barred, terminate_exact_generation, BarredChild, DesktopBarredChild,
    DesktopChild, DesktopExit, DesktopReaper, ExecutedImageIdentity, GenerationMatch,
    ImageIdentityError, ProcessControlError, ProcessGeneration, ReleasedChild, ScopeUnavailable,
    SpawnError, TerminationOutcome,
};
#[cfg(any(target_os = "linux", all(test, unix)))]
pub use linux::process_start_time;
#[cfg(any(target_os = "linux", test))]
pub use linux::{process_generation, ProcessGenerationReading, ProcessStartTime};
