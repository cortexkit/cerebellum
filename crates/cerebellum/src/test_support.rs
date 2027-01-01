pub use cerebellum_permissions::test_support::HANG_GUARD;

#[cfg(any(test, module_fixtures))]
pub(crate) mod cause_samples;
#[cfg(any(test, module_fixtures))]
pub(crate) mod live_call;
#[cfg(any(test, module_fixtures))]
pub(crate) mod mail_source_vectors;
pub(crate) mod mail_vectors;
#[cfg(any(test, module_fixtures))]
pub(crate) mod organizer_vectors;

#[cfg(app_commands_test_support)]
pub mod mail_privacy;

#[cfg(test)]
pub(crate) use cerebellum_permissions::test_support::contains_uuid;
#[cfg(any(test, module_fixtures))]
pub(crate) use cerebellum_permissions::test_support::head_website_facts;
pub mod photoshop_vectors;
#[cfg(all(unix, photoshop_export_reviewed, any(test, app_commands_test_support)))]
pub(crate) mod pretend_photoshop;
