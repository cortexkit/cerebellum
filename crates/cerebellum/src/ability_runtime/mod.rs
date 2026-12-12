//! Run computer and own-browser actions without sending a tool response frame.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

mod plane;
mod reply;

#[cfg(feature = "test-support")]
mod bridge;
#[cfg(feature = "test-support")]
mod own_browser;
#[cfg(feature = "test-support")]
mod request;
#[cfg(all(test, feature = "test-support"))]
pub(crate) mod test_guest;

// Installed WebAssembly guests cannot run until the host can check that each
// requested action and its target app or site are allowed.
#[allow(dead_code)]
mod inner;

pub(crate) use plane::CommitRefusals;
pub(super) use plane::{plane_consent_context, PlaneCall, PlaneDispatch, SeamOutcome};
pub(super) use reply::{grant_required, refusal, Failure, Progress};

#[cfg(feature = "test-support")]
pub(super) use bridge::{GuestModule, Invocation, INFLIGHT_GRACE};
#[cfg(test)]
pub(super) use reply::guest_failed;

#[cfg(test)]
mod tests;

const MODULE_INVALID: &str = "ability_module_invalid";
static MODULE_INVALIDS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn add_health_metrics(metrics: &mut serde_json::Map<String, serde_json::Value>) {
    metrics.insert(MODULE_INVALID.into(), MODULE_INVALIDS.load(Relaxed).into());
}
