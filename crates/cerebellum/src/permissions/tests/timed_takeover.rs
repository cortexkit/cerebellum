use super::*;
use crate::cingulate_client::ScriptedAnswer;
use crate::computer_grants::ConsentRefusal;
use cerebellum_core::consent::TakeoverAction;

#[cfg(target_os = "linux")]
#[test]
fn linux_inventory_distinguishes_exit_evidence_from_an_unreadable_generation() {
    let same_boot = [1; 16];
    let evidence = "atspi:{\"epoch\":1,\"peer\":\":1.42\",\"generation\":\"01010101010101010101010101010101:42:2:7\"}";
    assert!(!linux_target_generation_changed(evidence, same_boot, 42));
    assert!(linux_target_generation_changed(evidence, same_boot, 43));
    assert!(linux_target_generation_changed(evidence, [2; 16], 42));
    assert!(!linux_target_generation_changed("unknown", same_boot, 42));
}
use crate::computer_grants::tests::{
    cards::timed_takeover::{approve, holder_context},
    context, CardService, TestCarrier,
};

#[tokio::test]
async fn permissions_page_lists_and_withdraws_timed_takeover_without_a_stored_row() {
    let (planes, store, _, _) = fixture(vec![]);
    let grants = planes.management.computer_grants();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let target = planes
        .management
        .resolve_process("com.apple.TextEdit")
        .unwrap();
    grants.set_takeover_timed(true);
    approve(
        &service,
        grants,
        &consent,
        &target,
        planes.lease_clock.as_ref(),
    )
    .await;

    assert!(store.live_rows(None, NOW).unwrap().is_empty());
    let (_, inventory) = call(
        &planes,
        aggregator(),
        LIST,
        json!({"agent_id":"test-project"}),
    )
    .await;
    let row = &inventory["grants"][0];
    assert_eq!(row["subject_label"], "Takeover in TextEdit");
    assert_eq!(row["expires_at_ms"], NOW + 30 * 60 * 1000);
    let id = row["id"].as_str().unwrap();
    let (_, reply) = call(&planes, aggregator(), REVOKE, json!({"id":id})).await;
    assert_eq!(reply, json!({"outcome":"revoked"}));
    let (_, withdrawn) = call(&planes, aggregator(), LIST, json!({})).await;
    assert_eq!(withdrawn["grants"], json!([]));
    approve(
        &service,
        grants,
        &consent,
        &target,
        planes.lease_clock.as_ref(),
    )
    .await;
}

#[tokio::test]
async fn durable_revoke_checks_timed_takeover_wall_time() {
    let (planes, _, _, _) = fixture(vec![]);
    let grants = planes.management.computer_grants();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let target = planes
        .management
        .resolve_process("com.apple.TextEdit")
        .unwrap();
    grants.set_takeover_timed(true);
    approve(
        &service,
        grants,
        &consent,
        &target,
        planes.lease_clock.as_ref(),
    )
    .await;
    let listed = timed_takeover_rows(&planes, None);
    let id = listed[0]["id"].as_str().unwrap();
    assert_eq!(listed[0]["granted_at_ms"], NOW);
    assert_eq!(
        revoke(&planes, id, Some(NOW - 1)).unwrap().0,
        RevokeOutcome::KeptRegranted
    );
    assert_eq!(timed_takeover_rows(&planes, None), listed);
    assert_eq!(
        revoke(&planes, id, Some(NOW)).unwrap().0,
        RevokeOutcome::Revoked
    );
    assert!(timed_takeover_rows(&planes, None).is_empty());
    assert_eq!(
        revoke(&planes, id, Some(NOW)).unwrap().0,
        RevokeOutcome::NotFound
    );
}

#[tokio::test]
async fn permissions_page_identifies_a_workers_timed_takeover_as_worker_held() {
    let (planes, _, _, _) = fixture(vec![]);
    let grants = planes.management.computer_grants();
    let service = CardService::new();
    let consent = holder_context(&service, worker("scope:worker-a"));
    let target = planes
        .management
        .resolve_process("com.apple.TextEdit")
        .unwrap();
    grants.set_takeover_timed(true);
    approve(
        &service,
        grants,
        &consent,
        &target,
        planes.lease_clock.as_ref(),
    )
    .await;

    let (_, inventory) = call(&planes, aggregator(), LIST, json!({"agent_id":"agent-alf"})).await;
    assert_eq!(
        inventory["grants"][0]["holder"],
        json!({
            "kind":"worker", "agent_id":"agent-alf", "scope_ref":"scope:worker-a"
        })
    );
}

#[tokio::test]
async fn withdrawing_timed_takeover_prevents_a_pending_answer_from_restoring_it() {
    let (planes, _, _, _) = fixture(vec![]);
    let grants = planes.management.computer_grants();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let target = planes
        .management
        .resolve_process("com.apple.TextEdit")
        .unwrap();
    grants.set_takeover_timed(true);
    let clock = planes.lease_clock.as_ref();
    approve(&service, grants, &consent, &target, clock).await;
    let (_, inventory) = call(&planes, aggregator(), LIST, json!({})).await;
    let id = inventory["grants"][0]["id"].as_str().unwrap();

    let other = ProcessGrant {
        pid: 66,
        bundle_identity: "com.apple.Preview".into(),
        process_generation_evidence: "fixture".into(),
    };
    let cancel = crate::CancelHandle::pending();
    let withdraw_then_answer = async {
        let card = service.card(1, 1).await;
        let (_, reply) = call(&planes, aggregator(), REVOKE, json!({"id":id})).await;
        assert_eq!(reply, json!({"outcome":"revoked"}));
        assert!(service.answer(
            card.header.corr,
            ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
        ));
    };
    let (result, ()) = tokio::join!(
        grants.require_takeover_dispatch_for_process(
            TakeoverAction::Move,
            &other,
            "Preview".into(),
            &consent,
            &cancel,
            clock,
        ),
        withdraw_then_answer
    );
    assert!(matches!(result, Err(ConsentRefusal::GrantedNotExecuted)));
}

#[tokio::test]
async fn withdrawing_whole_computer_permission_also_removes_timed_takeover_for_that_agent() {
    let (planes, store, _, _) = fixture(vec![]);
    let grants = planes.management.computer_grants();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let target = planes
        .management
        .resolve_process("com.apple.TextEdit")
        .unwrap();
    grants.set_takeover_timed(true);
    approve(
        &service,
        grants,
        &consent,
        &target,
        planes.lease_clock.as_ref(),
    )
    .await;

    store
        .upsert_app_answer(
            row(
                "",
                head("test-project"),
                GrantSubject::WholeComputer,
                None,
                "el_whole",
            ),
            NOW,
        )
        .unwrap();
    let stored = store.live_rows(None, NOW).unwrap();
    assert_eq!(stored.len(), 1);
    let (_, reply) = call(&planes, aggregator(), REVOKE, json!({"id":stored[0].id})).await;
    assert_eq!(reply, json!({"outcome":"revoked"}));
    let (_, withdrawn) = call(&planes, aggregator(), LIST, json!({})).await;
    assert_eq!(withdrawn["grants"], json!([]));
    approve(
        &service,
        grants,
        &consent,
        &target,
        planes.lease_clock.as_ref(),
    )
    .await;
}
