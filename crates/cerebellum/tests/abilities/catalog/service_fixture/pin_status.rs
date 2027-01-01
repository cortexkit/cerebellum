//! Check both the saved installation and what an offline caller sees.

use std::sync::{atomic::Ordering::Relaxed, Arc};

use super::{
    calls::{invoke, reply},
    lookup::grant,
    planes, Home, Loaded,
};
use cerebellum_ability_service::ability_catalog::{
    reader::{CallError, CatalogOpener, OpenedRoute},
    reconcile::tests::{copy_store, grant_store, pin_status, reports_queued, ROOT},
};

const AGENT: &str = "agent";
const REVOKED: &str = "ability_version_revoked";

struct Offline;

impl CatalogOpener for Offline {
    fn open(&self) -> OpenedRoute<'_> {
        Box::pin(async { Err(CallError::Transport) })
    }
}

pub(super) async fn assert_offline_refusal(install: &Loaded) {
    let expected = if cfg!(ability_package_host_reviewed) {
        REVOKED
    } else {
        "ability_host_unavailable"
    };
    let mut planes = planes(install);
    cerebellum_ability_service::for_tests::catalog::set_opener(
        cerebellum::for_tests::abilities::unique_catalog(&mut planes),
        Arc::new(Offline),
    );
    let before = grant_store(install).snapshot(AGENT, ROOT).unwrap();
    let entry = &install.applied_snapshot().packages[ROOT];
    assert!(
        entry.revoked,
        "the pin must be marked even without host support"
    );
    let copies = copy_store(install);
    let loads = copies.applied_loads.load(Relaxed);
    assert_eq!(
        reply(&invoke(&planes, ROOT, true).await)["outcome"],
        expected
    );
    assert_eq!(
        grant(&planes, "new-agent", ROOT, &entry.reach_digest).await["outcome"],
        expected
    );
    assert_eq!(copies.applied_loads.load(Relaxed), loads);
    assert_eq!(grant_store(install).snapshot(AGENT, ROOT).unwrap(), before);
    assert!(grant_store(install)
        .snapshot("new-agent", ROOT)
        .unwrap()
        .row
        .is_none());
    assert!(install.events.drain_queued_access_changes().is_empty());
    assert_eq!(reports_queued(install), 0);
}

#[tokio::test]
async fn degraded_and_ready_blocked_keeps_the_applied_copy_and_grants_without_notices() {
    let home = Home::new();
    pin_status::blocked_replacement(&home, assert_offline_refusal).await;
}

#[tokio::test]
async fn degraded_tombstone_survives_an_active_without_status_and_a_locked_only_offline_restart() {
    let home = Home::new();
    pin_status::locked_restart(
        &home,
        assert_offline_refusal,
        cerebellum::for_tests::abilities::catalog::Publisher::drain_queued_access_changes,
    )
    .await;
}

#[tokio::test]
async fn terminal_mark_refuses_offline_use_even_when_the_applied_write_fails() {
    let home = Home::new();
    pin_status::failed_write(&home, assert_offline_refusal).await;
}

#[tokio::test]
async fn status_marks_at_the_applied_revision_even_with_a_newer_unresolved_ack() {
    let home = Home::new();
    pin_status::unresolved_ack(
        &home,
        assert_offline_refusal,
        cerebellum::for_tests::abilities::catalog::Publisher::drain_queued_access_changes,
    )
    .await;
}
