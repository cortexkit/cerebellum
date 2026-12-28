//! An application's state as a compact text tree, with element ids that stay
//! attached to their elements across reads and a diff between reads.
//!
//! [`source`] is the seam a platform reads through, [`render`] turns elements
//! into lines, [`session`] numbers elements and diffs reads, [`person`] tells
//! whether the person used an application since the agent last saw it, and
//! [`image`] carries the optional window image through custody.

#[cfg(any(windows, test))]
pub(crate) mod daemon_launch;
pub mod handover;
pub mod image;
mod launch_latch;
pub use launch_latch::{LaunchLatch, ResumeCompletion};
pub mod menu;
#[cfg(target_os = "macos")]
pub mod native;
pub mod person;
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    test,
    feature = "test-support"
))]
pub mod picture_text;
pub mod pointer_sensitivity;
pub mod render;
pub mod session;
pub mod source;
#[cfg(any(windows, test))]
pub(crate) mod suspended_launch;
#[cfg(test)]
mod tests;
