//! What macOS reports about its permission windows, such as "“Notes” would
//! like to access files in your Downloads folder."
//!
//! These windows belong to the process `UserNotificationCenter`. One
//! accessibility observer on that process reports each new window at once, and
//! the end of each window that it reported. It runs on the thread of
//! `window_follow`, which sleeps between events.
//!
//! The same process shows windows of other programs, too. Whether a text is a
//! sentence of macOS is not decided here. Nothing is pressed, closed or
//! written, and of a window's text only the first is read.

// The reading rule has no system calls, so its tests run on every host.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod first_text;

#[cfg(target_os = "macos")]
mod native;
#[cfg(all(target_os = "macos", feature = "desk-probe"))]
pub use native::permission_window_count_for_probe;
#[cfg(target_os = "macos")]
pub use native::{
    permission_sentences, permission_window_process, preferred_languages, watch_permission_windows,
    PermissionSentence, PermissionWindowWatch, PERMISSION_WINDOW_AGENT,
};
#[cfg(target_os = "macos")]
pub(crate) use native::{process_ended, watches};

/// What happened. It holds a text that any program may have written, so it has
/// no `Debug` form that could end up in a log.
#[cfg(target_os = "macos")]
pub enum PermissionWindowEvent {
    /// A window has appeared. The number is never used again.
    Appeared {
        window: u64,
        first_text: Option<String>,
    },
    Gone {
        window: u64,
    },
    /// The process has ended, after `Gone` for each of its windows. The watch
    /// reports nothing after this.
    Ended,
}
