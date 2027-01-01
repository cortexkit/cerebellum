//! Run computer and own-browser actions without sending a tool response frame.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

mod dispatch_reply;
pub(crate) mod reply;

#[cfg(ability_package_host_reviewed)]
pub(crate) mod bridge;
#[cfg(ability_package_host_reviewed)]
pub(crate) mod own_browser;
#[cfg(ability_package_host_reviewed)]
mod request;
#[cfg(all(any(test, ability_fixtures), ability_package_host_reviewed))]
pub mod test_guest;

#[cfg(any(test, ability_fixtures, ability_package_host_reviewed))]
pub mod inner;

pub use dispatch_reply::{SeamOutcome, SeamResult};
pub use reply::guest_text;
pub(crate) use reply::{grant_required, refusal};
pub use reply::{Failure, Progress};

#[cfg(ability_package_host_reviewed)]
pub use bridge::BlockReply;
#[cfg(ability_package_host_reviewed)]
pub use bridge::InvocationServices;
#[cfg(ability_package_host_reviewed)]
pub use bridge::INFLIGHT_GRACE;
#[cfg(ability_package_host_reviewed)]
pub(crate) use bridge::{GuestModule, Invocation};
#[cfg(ability_package_host_reviewed)]
pub use own_browser::BrowserServices;

#[cfg(any(test, ability_fixtures))]
pub(crate) mod for_tests;

const MODULE_INVALID: &str = "ability_module_invalid";
static MODULE_INVALIDS: AtomicU64 = AtomicU64::new(0);

pub fn add_health_metrics(metrics: &mut serde_json::Map<String, serde_json::Value>) {
    metrics.insert(MODULE_INVALID.into(), MODULE_INVALIDS.load(Relaxed).into());
}
