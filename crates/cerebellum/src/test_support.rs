mod hang_guard;
pub use hang_guard::HANG_GUARD;

pub(crate) mod mail_vectors;
#[cfg(test)]
pub(crate) mod organizer_vectors;

#[cfg(app_commands_test_support)]
pub mod mail_privacy;
