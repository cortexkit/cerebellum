use crate::ability_grants::{
    turn_on::AbilityVersion, AbilityGrants, GrantRow, InvocationGuard, Picks, Reach,
};
use std::sync::Arc;

#[cfg(ability_package_host_reviewed)]
pub mod bridge {
    pub use super::super::bridge::for_tests::{
        finish_unanswered_acting_block, BrowserFixture, FakeBlock, ObservedBrowser, TestAnswer,
        TestEnding, FAKE_WINDOWS_LAUNCH, OBSERVE_JOB,
    };
    pub use super::super::bridge::Invocation;
    pub use super::super::bridge::AFTER_BLOCK_REPLY;
}

pub mod inner;

pub const ORIGIN: &str = "https://example.com";
pub const UNPICKED_SITE: &str = "https://example.net";

pub fn guard() -> Arc<InvocationGuard> {
    guard_with_store().0
}

pub fn guard_with_store() -> (Arc<InvocationGuard>, Arc<AbilityGrants>) {
    let store = Arc::new(AbilityGrants::in_memory());
    (bind_site_guard(&store, None), store)
}

pub fn bind_site_guard(
    store: &Arc<AbilityGrants>,
    deadline: Option<tokio::time::Instant>,
) -> Arc<InvocationGuard> {
    let row = GrantRow {
        agent_id: "fixture-ability-agent".into(),
        ability: "@fixture/read-test".into(),
        reach: Reach {
            app_commands: vec![],
            apps: vec![],
            sites: vec![ORIGIN.into(), UNPICKED_SITE.into()],
            stores: vec![],
        },
        reach_digest: "sha256:test".into(),
        acts_allowed: true,
        picks: Picks {
            apps: vec![],
            sites: vec![ORIGIN.into()],
            stores: Default::default(),
        },
        granted_at_ms: 1,
        machine_uuid: None,
    };
    let snapshot = || store.snapshot(&row.agent_id, &row.ability).unwrap();
    store
        .compare_and_write(row.clone(), snapshot().stamp)
        .unwrap()
        .unwrap();
    let version = AbilityVersion {
        ability: row.ability.clone(),
        reach: row.reach.clone(),
        reach_digest: row.reach_digest.clone(),
        acts: row.acts_allowed,
    };
    InvocationGuard::bind(store, &row, snapshot().stamp, version, deadline, None).unwrap()
}
