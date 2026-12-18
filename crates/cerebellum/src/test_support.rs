/// A generous real-clock bound for tests to detect a wait that never finishes.
/// This is a hang detector, not a claim about how quickly work should complete;
/// timing claims belong in tests with a simulated or injected clock.
pub const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

// Explicit paths, because tests/ability_helper_signing.rs includes this file
// through `#[path]`, and there a bare `mod` would look for siblings in src/.
#[path = "test_support/mail_vectors.rs"]
pub(crate) mod mail_vectors;

#[cfg(app_commands_test_support)]
#[path = "test_support/mail_privacy.rs"]
pub mod mail_privacy;
