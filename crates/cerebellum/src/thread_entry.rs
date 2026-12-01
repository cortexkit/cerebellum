//! Entry wrapper for module-owned threads shared across platforms.

#[cfg(windows)]
pub(crate) fn protect<F, T>(entry: F) -> impl FnOnce() -> T
where
    F: FnOnce() -> T,
{
    move || {
        cerebellum_windows::restrict_current_thread();
        entry()
    }
}

#[cfg(not(windows))]
pub(crate) fn protect<F>(entry: F) -> F {
    entry
}
