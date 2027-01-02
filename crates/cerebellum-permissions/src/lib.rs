//! The rules, stores and cards by which a Fonso is allowed to use a browser,
//! another program or an ability. `cerebellum` supplies the screens, the
//! transports and the calls that these rules decide about.
#![forbid(unsafe_code)]
#![cfg_attr(
    any(test, permission_fixtures),
    allow(
        clippy::new_without_default,
        reason = "a fixture opens stores, so nobody should get one by default"
    )
)]

#[cfg(test)]
use cerebellum_core::health::HealthState;
use cerebellum_core::identity::AcceptedBindFacts;
use cerebellum_core::runtime::clock::wall_clock_ms;
use cerebellum_core::{blocking_permits, thread_entry};
#[cfg(any(test, permission_fixtures))]
use subc_protocol::{Frame, FrameType};

/// Every program that has the fixtures for the tests of other crates contains these
/// bytes, so that a release can be searched for them. They are read where each
/// service opens its permissions.
#[cfg(permission_fixtures)]
pub(crate) const FIXTURES_MARKER: &str = "CEREBELLUM_PERMISSIONS_TEST_SUPPORT_V1";

pub mod ability_catalog {
    pub mod copy_store;
    pub mod module_load;
    mod package_health;
    pub mod reader;
    pub mod reconcile;
    mod report_intent;
    #[cfg(any(test, permission_fixtures))]
    pub mod test_packages;
    pub mod verify;
    pub mod wording;
}
#[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
mod ability_changes;
pub mod ability_grants;
pub mod agent_grants;
mod app_names;
pub mod authorization;
pub mod browser_signed_in;
pub mod browser_standing_grants;
pub mod bus_health;
pub mod cancel_handle;
pub mod shared_bus;
use cancel_handle::CancelHandle;
pub mod causes;
mod chat_services;
pub mod cingulate_client {
    pub mod answer_time;
    pub mod card;
    pub mod desk;
    pub mod double;
    pub mod features;
    pub mod live_call;
    #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
    pub mod preview_card;
    pub mod route;
    pub mod subject;
    pub mod wire;
    pub use double::{vector, Reply, ScriptedAnswer, ScriptedCingulate};
}
pub mod classification;
pub mod computer_grants;
pub mod consent_card;
pub mod consent_drain {
    mod answers;
    pub use answers::{AppliedSettlement, ConsentDrain, ConsentEffects};
}
pub mod deleted_fonso {
    pub mod ended;
    pub use ended::{Counts, EndedAgents, FILE as ENDED_FILE, FORMAT as ENDED_FORMAT};
}
pub mod email_rules;
pub mod fleet_permissions;
pub mod grant_enforcement;
pub mod grant_revokes;
pub mod health_sentences;
pub mod mail_handoffs;
pub mod mail_leftovers;
pub mod mail_replies;
pub mod mail_restart;
pub mod permission_cards;
pub mod permission_files;
#[path = "permissions/revoke.rs"]
pub mod permission_revoke;
pub mod permission_scope;
pub mod public_suffix;
pub mod removal_reports;
pub mod retained_browser_ops;
pub mod website_access;
pub mod website_grants;

#[cfg(any(test, permission_fixtures))]
pub mod test_support {
    mod hang_guard;
    mod permission;
    pub use hang_guard::HANG_GUARD;
    pub use permission::{contains_uuid, head_website_facts};
}
