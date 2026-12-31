//! Development-only fixtures for module tests of ability service code.

#[cfg(ability_fixtures)]
pub fn fixtures_marker() -> &'static str {
    super::FIXTURES_MARKER
}
