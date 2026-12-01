//! Entry wrapper for module-owned threads shared across platforms.

#[cfg(windows)]
pub(crate) fn protect<F, T>(entry: F) -> impl FnOnce() -> T
where
    F: FnOnce() -> T,
{
    move || {
        subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
        entry()
    }
}

#[cfg(not(windows))]
pub(crate) fn protect<F>(entry: F) -> F {
    entry
}
