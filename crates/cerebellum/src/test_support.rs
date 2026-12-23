mod hang_guard;
pub use hang_guard::HANG_GUARD;

#[cfg(test)]
pub(crate) mod mail_address_samples;
pub(crate) mod mail_vectors;

#[cfg(app_commands_test_support)]
pub mod mail_privacy;
