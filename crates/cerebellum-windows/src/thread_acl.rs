use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::System::Threading::{
    GetCurrentThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SYNCHRONIZE,
};

use crate::spawn::security::{protected_user_dacl, Descriptor};

static FAILURES: AtomicU64 = AtomicU64::new(0);

/// Restrict future opens of the calling thread. Count any failure without
/// interrupting the thread or writing to the module's protocol streams.
pub fn restrict_current_thread() {
    if set_thread_dacl().is_err() {
        FAILURES.fetch_add(1, Ordering::Relaxed);
    }
}

/// Number of failed current-thread DACL updates since process start.
pub fn thread_acl_restriction_failures() -> u64 {
    FAILURES.load(Ordering::Relaxed)
}

fn set_thread_dacl() -> io::Result<()> {
    let user = crate::current_process_token_user_sid()?;
    let dacl = protected_user_dacl(&user, THREAD_SYNCHRONIZE | THREAD_QUERY_LIMITED_INFORMATION);
    let descriptor = Descriptor::new(&dacl)?;
    // SAFETY: The pseudo-handle refers to this live thread and needs no close.
    unsafe { descriptor.set_protected_dacl(GetCurrentThread()) }
}
