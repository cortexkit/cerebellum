//! The checkpoint and mark stores, without the module's admission or framing.

#![forbid(unsafe_code)]

pub mod agent_data;
pub mod private_content;

use cerebellum_core::runtime::clock::wall_clock_ms;

#[cfg(any(test, agent_data_fixtures))]
use cerebellum_permissions::test_support;

#[cfg(any(test, agent_data_fixtures))]
#[doc(hidden)]
pub mod for_tests;

#[cfg(agent_data_fixtures)]
fn keep_fixture_marker() {
    // Both stores can be used without the other in tests. Reference the marker
    // when either store is constructed so stripping cannot hide fixture code.
    std::hint::black_box("CEREBELLUM_AGENT_DATA_TEST_SUPPORT_V1");
}
