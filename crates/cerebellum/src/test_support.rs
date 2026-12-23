mod hang_guard;
pub use hang_guard::HANG_GUARD;

pub mod mail_vectors;

#[cfg(app_commands_test_support)]
pub mod mail_privacy;

pub mod photoshop_vectors;
#[cfg(all(unix, photoshop_export_reviewed))]
pub(crate) mod pretend_photoshop;
