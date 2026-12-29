mod hang_guard;
pub use hang_guard::HANG_GUARD;

#[cfg(test)]
pub(crate) mod cause_samples;
#[cfg(test)]
pub(crate) mod live_call;
#[cfg(test)]
pub(crate) mod mail_address_samples;
pub(crate) mod mail_vectors;

#[cfg(app_commands_test_support)]
pub mod mail_privacy;

#[cfg(test)]
mod permission;
#[cfg(test)]
pub(crate) use permission::{contains_uuid, head_website_facts};
