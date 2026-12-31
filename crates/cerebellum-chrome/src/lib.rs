//! The policy and authenticated native-messaging bridge for the person's Chrome.

#![forbid(unsafe_code)]

mod user_browser;
pub mod user_browser_bridge;

pub use user_browser::{
    budgets, call, opened_tab, register, serve, BoundRoutes, RequestCancel, Services,
    SiteCardHolders, RELEASE_TAB_STATUS_REMEDY,
};

#[cfg(any(test, chrome_fixtures))]
pub mod for_tests;

#[cfg(chrome_fixtures)]
const FIXTURES_MARKER: &str = "CEREBELLUM_CHROME_TEST_SUPPORT_V1";

use cerebellum_core::identity::AcceptedBindFacts;
use cerebellum_permissions::cancel_handle::CancelHandle;
