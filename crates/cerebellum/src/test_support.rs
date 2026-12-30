pub use cerebellum_permissions::test_support::HANG_GUARD;

#[cfg(test)]
pub(crate) mod cause_samples;
#[cfg(test)]
pub(crate) mod live_call;
#[cfg(test)]
pub(crate) mod mail_address_samples;
pub(crate) mod mail_vectors;
#[cfg(test)]
pub(crate) mod organizer_vectors;

#[cfg(app_commands_test_support)]
pub mod mail_privacy;

#[cfg(test)]
pub(crate) use cerebellum_permissions::test_support::{contains_uuid, head_website_facts};
pub mod photoshop_vectors;
#[cfg(all(unix, photoshop_export_reviewed))]
pub(crate) mod pretend_photoshop;
