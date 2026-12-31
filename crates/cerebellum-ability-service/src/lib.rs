//! Ability and Mail services for the module.

#![forbid(unsafe_code)]

pub mod mail_rule_save;
#[cfg(target_os = "macos")]
pub mod mail_threads;

#[doc(hidden)]
pub mod review_flags;

#[cfg(any(test, ability_fixtures))]
#[doc(hidden)]
pub mod for_tests;

#[cfg(ability_fixtures)]
const FIXTURES_MARKER: &str = "CEREBELLUM_ABILITY_SERVICE_TEST_SUPPORT_V1";
