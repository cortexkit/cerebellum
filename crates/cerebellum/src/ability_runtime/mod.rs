//! Run computer and own-browser actions without sending a tool response frame.

mod plane;

// Installed WebAssembly guests cannot run until the host can check that each
// requested action and its target app or site are allowed.
#[allow(dead_code)]
mod inner;

pub(crate) use plane::note_commit_refusal;
pub(super) use plane::{plane_consent_context, PlaneCall, PlaneDispatch, SeamOutcome};

#[cfg(test)]
mod tests;
