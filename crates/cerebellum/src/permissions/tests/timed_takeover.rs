use super::*;
use crate::{cingulate_client::ScriptedAnswer, computer_grants::ConsentRefusal};
use cerebellum_core::clock::MonotonicClock;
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

/// A yes that this computer accepts now, on the clock that measures the 30 minutes.
fn allow_once_now(planes: &Planes) -> ScriptedAnswer {
    ScriptedAnswer::Answered(json!({
        "decision": "allow_once",
        "answered_uptime_ms":
            planes.lease_clock.suspend_inclusive_now().as_nanos() / 1_000_000,
    }))
}

#[tokio::test]
async fn permissions_page_lists_and_withdraws_timed_takeover_without_a_stored_row() {
    let (planes, store, _, _) = fixture(vec![]);
    let grants = planes.management.apps.computer_grants();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let target = planes
        .management
        .apps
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
    let id = row["id"].as_str().unwrap();
    assert_eq!(
        inventory,
        json!({"grants":[{
            "id": id, "agent_id": "test-project", "holder": {"kind":"agent", "agent_id":"test-project"},
            "module":"cerebellum", "scope":"app", "group":"danger",
            "granted_at_ms":NOW, "expires_at_ms":NOW + 30 * 60 * 1000,
            "subject_label":"Mouse control in TextEdit",
            "scope_label":"Using your mouse in the app com.apple.TextEdit",
            "words":{
                "subject_label":{"code":"mouse_control_in_app","values":{"app":"TextEdit"}},
                "scope_label":{"code":"mouse_by_identifier","values":{"app":"com.apple.TextEdit"}},
            },
        }]})
    );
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
async fn timestamped_revoke_removes_a_timed_takeover_with_a_later_wall_stamp() {
    let (planes, _, _, _) = fixture(vec![]);
    let grants = planes.management.apps.computer_grants();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let target = planes
        .management
        .apps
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
        revoke_without_device_check(&planes, id, Some(NOW - 1))
            .await
            .unwrap()
            .0,
        RevokeOutcome::Revoked
    );
    assert!(timed_takeover_rows(&planes, None).is_empty());
    assert_eq!(
        revoke_without_device_check(&planes, id, Some(NOW))
            .await
            .unwrap()
            .0,
        RevokeOutcome::NotFound
    );
}

#[tokio::test]
async fn exact_timed_takeover_revoke_leaves_other_ids_alone() {
    for durable in [true, false] {
        let (planes, store, wall, _) = fixture(vec![]);
        let grants = planes.management.apps.computer_grants();
        let service = CardService::new();
        let consent = context(TestCarrier::new(&service));
        let old = planes
            .management
            .apps
            .resolve_process("com.apple.TextEdit")
            .unwrap();
        let other = ProcessGrant {
            pid: 66,
            bundle_identity: "com.apple.Preview".into(),
            process_generation_evidence: "fixture".into(),
        };
        let clock = planes.lease_clock.as_ref();
        grants.set_takeover_timed(true);
        approve(&service, grants, &consent, &old, clock).await;
        approve(&service, grants, &consent, &other, clock).await;
        let rows = || grants.timed_takeover_rows(None, clock.suspend_inclusive_now(), |_| false);
        let old_id = rows().into_iter().find(|row| row.target == old).unwrap().id;
        let other_id = rows()
            .into_iter()
            .find(|row| row.target == other)
            .unwrap()
            .id;

        // A fresh answer while remembered grants are gated renews the same row.
        store.revoke_drain.begin();
        wall.0.store(NOW + 2, Ordering::SeqCst);
        approve(&service, grants, &consent, &other, clock).await;
        let renewed = rows().into_iter().find(|row| row.target == other).unwrap();
        assert_eq!(
            (renewed.id.as_str(), renewed.granted_at_ms),
            (other_id.as_str(), NOW + 2)
        );
        if durable {
            assert_eq!(
                revoke_without_device_check(&planes, &old_id, Some(NOW + 1))
                    .await
                    .unwrap()
                    .0,
                RevokeOutcome::Revoked
            );
        } else {
            let (_, reply) = call(&planes, aggregator(), REVOKE, json!({"id":old_id})).await;
            assert_eq!(reply, json!({"outcome":"revoked"}));
        }
        let remaining = rows();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, other_id);
        assert_eq!(remaining[0].granted_at_ms, NOW + 2);
        if durable {
            assert_eq!(
                revoke_without_device_check(&planes, &other_id, Some(NOW + 1))
                    .await
                    .unwrap()
                    .0,
                RevokeOutcome::Revoked
            );
            assert!(rows().is_empty());
        }
    }
}

#[tokio::test]
async fn permissions_page_identifies_a_workers_timed_takeover_as_worker_held() {
    let (planes, _, _, _) = fixture(vec![]);
    let grants = planes.management.apps.computer_grants();
    let service = CardService::new();
    let consent = holder_context(&service, worker("scope:worker-a"));
    let target = planes
        .management
        .apps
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
async fn withdrawing_timed_takeover_does_not_withdraw_another_apps_card() {
    let (planes, _, _, _) = fixture(vec![]);
    let grants = planes.management.apps.computer_grants();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let target = planes
        .management
        .apps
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
        assert!(service.answer(card.header.corr, allow_once_now(&planes)));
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
    assert!(result.unwrap().timed());
}

#[tokio::test]
async fn exact_timed_takeover_revoke_cancels_the_first_pending_card() {
    let (planes, _, _, _) = fixture(vec![]);
    let grants = planes.management.apps.computer_grants();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let target = planes
        .management
        .apps
        .resolve_process("com.apple.TextEdit")
        .unwrap();
    grants.set_takeover_timed(true);
    let cancel = crate::CancelHandle::pending();
    let withdraw_then_answer = async {
        let card = service.card(1, 1).await;
        let body: Value = serde_json::from_slice(&card.body).unwrap();
        let raised = consent
            .carrier
            .as_ref()
            .unwrap()
            .desk()
            .raised(body["id"].as_str().unwrap())
            .unwrap();
        let subject: Value = serde_json::from_str(&raised.subject).unwrap();
        assert_eq!(subject[0], "timed_takeover");
        let id = subject[1].as_str().unwrap();
        assert!(timed_takeover_rows(&planes, None).is_empty());
        let reply = operator_revoke_response(&planes, id).await;
        assert!(service.answer(card.header.corr, allow_once_now(&planes)));
        reply
    };
    let (result, reply) = tokio::join!(
        grants.require_takeover_dispatch_for_process(
            TakeoverAction::Move,
            &target,
            "TextEdit".into(),
            &consent,
            &cancel,
            planes.lease_clock.as_ref(),
        ),
        withdraw_then_answer
    );
    assert_eq!(reply, json!({"outcome":"revoked"}));
    assert!(matches!(result, Err(ConsentRefusal::GrantedNotExecuted)));
    assert!(timed_takeover_rows(&planes, None).is_empty());
}

#[tokio::test]
async fn withdrawing_timed_takeover_prevents_a_pending_answer_from_restoring_it() {
    let (planes, store, _, _) = fixture(vec![]);
    let grants = planes.management.apps.computer_grants();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let target = planes
        .management
        .apps
        .resolve_process("com.apple.TextEdit")
        .unwrap();
    grants.set_takeover_timed(true);
    let clock = planes.lease_clock.as_ref();
    approve(&service, grants, &consent, &target, clock).await;
    let rows = timed_takeover_rows(&planes, None);
    let id = rows[0]["id"].as_str().unwrap();

    // While remembered approvals are gated, the same app requires a new
    // answer. Its pending card still refers to the row being withdrawn.
    store.revoke_drain.begin();
    let cancel = crate::CancelHandle::pending();
    let withdraw_then_answer = async {
        let card = service.card(1, 1).await;
        let (_, reply) = call(&planes, aggregator(), REVOKE, json!({"id":id})).await;
        assert_eq!(reply, json!({"outcome":"revoked"}));
        assert!(service.answer(card.header.corr, allow_once_now(&planes)));
    };
    let (result, ()) = tokio::join!(
        grants.require_takeover_dispatch_for_process(
            TakeoverAction::Move,
            &target,
            "TextEdit".into(),
            &consent,
            &cancel,
            clock
        ),
        withdraw_then_answer,
    );
    assert!(matches!(result, Err(ConsentRefusal::GrantedNotExecuted)));
    assert!(timed_takeover_rows(&planes, None).is_empty());
}

async fn whole_computer_and_timed_takeover(timed_granted_at_ms: u64) -> (Planes, String) {
    let (planes, store, wall, _) = fixture(vec![]);
    let id =
        grant_whole_computer_and_timed_takeover(&planes, &store, &wall, timed_granted_at_ms).await;
    (planes, id)
}

async fn grant_whole_computer_and_timed_takeover(
    planes: &Planes,
    store: &AgentGrants,
    wall: &Clock,
    timed_granted_at_ms: u64,
) -> String {
    let grants = planes.management.apps.computer_grants();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let target = planes
        .management
        .apps
        .resolve_process("com.apple.TextEdit")
        .unwrap();
    grants.set_takeover_timed(true);
    wall.0.store(timed_granted_at_ms, Ordering::SeqCst);
    approve(
        &service,
        grants,
        &consent,
        &target,
        planes.lease_clock.as_ref(),
    )
    .await;
    let id = store
        .upsert(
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
    wall.0.store(NOW + 2, Ordering::SeqCst);
    assert_eq!(
        timed_takeover_rows(planes, None)[0]["granted_at_ms"],
        timed_granted_at_ms
    );
    id
}

#[tokio::test]
async fn timestamped_whole_computer_revoke_also_withdraws_timed_rows_at_or_before_its_stamp() {
    for granted in [NOW, NOW + 1] {
        let (planes, whole) = whole_computer_and_timed_takeover(granted).await;
        assert_eq!(
            revoke_without_device_check(&planes, &whole, Some(NOW + 1))
                .await
                .unwrap()
                .0,
            RevokeOutcome::Revoked
        );
        assert!(timed_takeover_rows(&planes, None).is_empty());
    }
}

#[tokio::test]
async fn timestamped_whole_computer_revoke_withdraws_timed_rows_with_later_wall_stamps() {
    let (planes, whole) = whole_computer_and_timed_takeover(NOW + 2).await;
    assert_eq!(
        revoke_without_device_check(&planes, &whole, Some(NOW + 1))
            .await
            .unwrap()
            .0,
        RevokeOutcome::Revoked
    );
    assert!(timed_takeover_rows(&planes, None).is_empty());
}

#[tokio::test]
async fn direct_whole_computer_revoke_withdraws_timed_rows_without_a_cutoff() {
    let (planes, whole) = whole_computer_and_timed_takeover(NOW + 2).await;
    let (_, reply) = call(&planes, aggregator(), REVOKE, json!({"id":whole})).await;
    assert_eq!(reply, json!({"outcome":"revoked"}));
    assert!(timed_takeover_rows(&planes, None).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn whole_computer_revoke_withdraws_timed_rows_even_after_a_recovered_write_error() {
    use crate::agent_grants::{fail_next_grant_directory_sync, FilesystemAgentGrantStorage};
    let scratch = cortexkit_test_support::ScratchDir::new("timed-revoke-write-failure");
    let backend = Arc::new(FilesystemAgentGrantStorage::new(
        scratch.join("grants.json"),
    ));
    let (mut planes, _, wall, _) = fixture(vec![]);
    let store =
        Arc::new(AgentGrants::open(backend, &Empty, Some(MACHINE.into())).with_clock(wall.clone()));
    planes.management =
        Arc::new(management::ManagementPlane::new(Arc::new(Apps)).with_agent_grants(store.clone()));
    let whole = grant_whole_computer_and_timed_takeover(&planes, &store, &wall, NOW).await;

    fail_next_grant_directory_sync();
    let (ty, reply) = call(&planes, aggregator(), REVOKE, json!({"id":whole})).await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "permissions_unavailable");
    assert!(store.live_rows(None, NOW + 2).unwrap().is_empty());
    assert!(timed_takeover_rows(&planes, None).is_empty());
}
