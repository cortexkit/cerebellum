//! Run computer and own-browser actions without sending a tool response frame.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[cfg(any(test, ability_package_host_reviewed))]
use crate::tool_dispatch::plane;
mod reply;

#[cfg(ability_package_host_reviewed)]
mod bridge;
#[cfg(ability_package_host_reviewed)]
mod own_browser;
#[cfg(ability_package_host_reviewed)]
mod request;
#[cfg(all(test, ability_package_host_reviewed))]
pub(crate) mod test_guest;

#[cfg(any(test, ability_package_host_reviewed))]
pub(crate) mod inner;

pub(crate) use crate::ability_grants::invocation::commit::CommitRefusals;
#[cfg(test)]
use plane::PlaneCall;
#[cfg(any(test, ability_package_host_reviewed))]
use plane::SeamOutcome;
pub(crate) use reply::guest_text;
pub(super) use reply::{grant_required, refusal, Failure, Progress};

#[cfg(ability_package_host_reviewed)]
pub(crate) use bridge::BlockReply;
#[cfg(all(test, ability_package_host_reviewed, not(feature = "test-support")))]
pub(crate) use bridge::AFTER_BLOCK_REPLY;
#[cfg(ability_package_host_reviewed)]
pub(super) use bridge::{GuestModule, Invocation, InvocationServices, INFLIGHT_GRACE};
#[cfg(ability_package_host_reviewed)]
pub(crate) use own_browser::BrowserServices;
#[cfg(test)]
pub(super) use reply::guest_failed;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::guard as invocation_guard_for_test;

const MODULE_INVALID: &str = "ability_module_invalid";
static MODULE_INVALIDS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn add_health_metrics(metrics: &mut serde_json::Map<String, serde_json::Value>) {
    metrics.insert(MODULE_INVALID.into(), MODULE_INVALIDS.load(Relaxed).into());
}
