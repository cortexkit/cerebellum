//! Computer-plane crate. Platform-specific code is kept behind the bounded
//! [`platform`] seam so the shared cerebellum substrate remains plane-agnostic.

#![forbid(unsafe_code)]

pub mod app_state;
pub mod capability;
pub mod capture;
pub mod cursor;
mod cursor_timeline;
pub mod dispatch;
#[cfg(not(feature = "test-support"))]
mod fronting_clock;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod fronting_clock;
pub mod grounding;
pub mod platform;
pub mod preview_layout;

pub use platform::SEMANTIC_PRESS_ACTION;
pub mod pointer_query;
