//! Entry wrapper for module-owned threads shared across platforms.

#[cfg(windows)]
pub fn protect<F, T>(entry: F) -> impl FnOnce() -> T
where
    F: FnOnce() -> T,
{
    move || {
        subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
        entry()
    }
}

#[cfg(not(windows))]
pub fn protect<F>(entry: F) -> F {
    entry
}

pub fn discard_panic(payload: Box<dyn std::any::Any + Send>) {
    // A panic payload can itself have a panicking destructor. Do not let
    // disposal of an already caught panic interrupt cleanup.
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload))) {
        std::mem::forget(payload);
    }
}
