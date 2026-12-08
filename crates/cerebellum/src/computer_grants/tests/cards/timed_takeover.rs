use super::*;
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::clock::{FakeClock, MonotonicClock};
use cerebellum_core::consent::TakeoverAction;

fn editor() -> ProcessGrant {
    ProcessGrant {
        pid: 70,
        bundle_identity: "com.example.Editor".into(),
        process_generation_evidence: "1000".into(),
    }
}

pub(crate) async fn approve(
    service: &CardService,
    grants: &Arc<ComputerGrants>,
    context: &ConsentContext,
    target: &ProcessGrant,
    clock: &impl MonotonicClock,
) -> Value {
    let cancel = CancelHandle::pending();
    let answer = async {
        let card = service.card(1, 1).await;
        assert!(service.answer(
            card.header.corr,
            ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
        ));
        serde_json::from_slice::<Value>(&card.body).unwrap()["params"].clone()
    };
    let (result, params) = tokio::join!(
        grants.require_takeover_dispatch_for_process(
            TakeoverAction::Move,
            target,
            "Example Editor".into(),
            context,
            &cancel,
            clock,
        ),
        answer,
    );
    let dispatch = result.unwrap();
    assert!(dispatch.admission().waited);
    assert!(dispatch.into_token().admits(TakeoverAction::Move));
    params
}

#[tokio::test]
async fn timed_takeover_card_discloses_the_app_and_duration_without_the_agent_id() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let card = approve(&service, &grants, &context, &editor(), &FakeClock::new()).await;
    assert_eq!(
        card["facts"][0],
        json!({
            "label": "Covers",
            "value": "This covers the use of your mouse in Example Editor for the next 30 minutes."
        })
    );
    assert_eq!(card["options"][0]["label"], "Allow for 30 minutes");
    assert!(!card
        .to_string()
        .contains(context.caller.agent_project_id.as_str()));
}

#[tokio::test]
async fn a_different_app_requires_its_own_takeover_approval() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let clock = FakeClock::new();
    let mut target = editor();
    approve(&service, &grants, &context, &target, &clock).await;
    target.bundle_identity = "com.example.Mail".into();
    approve(&service, &grants, &context, &target, &clock).await;
}

#[tokio::test]
async fn a_restarted_app_requires_approval_even_if_it_keeps_its_pid() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let clock = FakeClock::new();
    let mut target = editor();
    approve(&service, &grants, &context, &target, &clock).await;
    target.process_generation_evidence = "2000".into();
    approve(&service, &grants, &context, &target, &clock).await;
    assert!(grants
        .agent_grants()
        .live_rows(None, grants.agent_grants().now_ms())
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn expiry_is_thirty_minutes_from_approval_and_use_does_not_extend_it() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let target = editor();
    let mut clock = FakeClock::new();
    clock.advance(Duration::from_secs(900));
    approve(&service, &grants, &context, &target, &clock).await;
    clock.advance(Duration::from_secs(1799));
    let dispatch = tokio::time::timeout(
        HANG_GUARD,
        grants.require_takeover_dispatch_for_process(
            TakeoverAction::Drag,
            &target,
            "Example Editor".into(),
            &context,
            &CancelHandle::pending(),
            &clock,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!dispatch.admission().waited);
    assert!(dispatch.into_token().admits(TakeoverAction::Drag));
    clock.advance(Duration::from_secs(1));
    approve(&service, &grants, &context, &target, &clock).await;
}

#[tokio::test]
async fn an_exited_process_loses_its_permission_and_inventory_entry() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let clock = FakeClock::new();
    let target = editor();
    approve(&service, &grants, &context, &target, &clock).await;
    assert_eq!(
        grants
            .timed_takeover_rows(None, clock.now(), |_| false)
            .len(),
        1
    );
    assert!(grants
        .timed_takeover_rows(None, clock.now(), |_| true)
        .is_empty());
    assert!(grants
        .timed_takeover_rows(None, clock.now(), |_| false)
        .is_empty());
}

#[tokio::test]
async fn reopening_the_same_grant_store_cannot_restore_timed_takeover() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let store = std::sync::Arc::new(crate::agent_grants::AgentGrants::in_memory(Some(
        "fixture".into(),
    )));
    let open = || Arc::new(ComputerGrants::in_memory().with_agent_grants(Arc::clone(&store)));
    let target = editor();
    let clock = FakeClock::new();
    let prior = open();
    prior.set_takeover_timed(true);
    approve(&service, &prior, &context, &target, &clock).await;
    drop(prior);
    let reopened = open();
    reopened.set_takeover_timed(true);
    approve(&service, &reopened, &context, &target, &clock).await;
}
