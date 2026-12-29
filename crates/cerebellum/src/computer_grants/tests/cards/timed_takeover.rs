use super::*;
use crate::browser_standing_grants::WallClock;
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::clock::{FakeClock, MonotonicClock};
use cerebellum_core::consent::TakeoverAction;
use std::sync::atomic::{AtomicU64, Ordering};

fn editor() -> ProcessGrant {
    ProcessGrant {
        pid: 70,
        bundle_identity: "com.example.Editor".into(),
        process_generation_evidence: "1000".into(),
    }
}

/// A clock just after boot. At zero it would read as one that can't be read.
fn booted() -> FakeClock {
    let mut clock = FakeClock::new();
    clock.advance(Duration::from_millis(1));
    clock
}

pub(crate) async fn approve(
    service: &CardService,
    grants: &Arc<ComputerGrants>,
    context: &ConsentContext,
    target: &ProcessGrant,
    clock: &impl MonotonicClock,
) -> Value {
    let cancel = CancelHandle::pending();
    let admission = grants.require_takeover_dispatch_for_process(
        TakeoverAction::Move,
        target,
        "Example Editor".into(),
        context,
        &cancel,
        clock,
    );
    tokio::pin!(admission);
    let card = tokio::select! {
        result = &mut admission => panic!("expected a timed card, got {:?}", result.err()),
        card = service.card(1, 1) => card,
    };
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({
            "decision": "allow_once",
            "answered_uptime_ms": clock.suspend_inclusive_now().as_nanos() / 1_000_000,
        }))
    ));
    let dispatch = tokio::time::timeout(HANG_GUARD, admission)
        .await
        .unwrap()
        .unwrap();
    assert!(dispatch.admission().waited);
    assert!(dispatch.timed());
    assert!(dispatch.into_token().admits(TakeoverAction::Move));
    serde_json::from_slice::<Value>(&card.body).unwrap()["params"].clone()
}

#[tokio::test]
async fn timed_takeover_card_discloses_the_app_and_duration_without_the_agent_id() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let card = approve(&service, &grants, &context, &editor(), &booted()).await;
    assert_eq!(
        card["title"],
        "Allow mouse control in Example Editor for 30 minutes"
    );
    assert_eq!(
        card["prompt"],
        "Allow use of your mouse in Example Editor for 30 minutes?"
    );
    assert_eq!(
        card["target"],
        json!({"kind": "app", "label": "Example Editor"})
    );
    assert_eq!(
        card["scope"],
        json!({"app": "com.example.Editor", "takeover": "mouse", "duration_ms": 1_800_000})
    );
    assert_eq!(
        publisher_and_app(&card),
        ["Fixture Publisher", "com.example.Editor"]
    );
    assert_eq!(
        card["facts"][2],
        json!({
            "label": "Covers",
            "value": "This covers the use of your mouse in Example Editor for the next 30 minutes. This app may come to the front during that time."
        })
    );
    assert_eq!(
        card["options"][0]["label"],
        "Allow in Example Editor for 30 minutes"
    );
    assert!(!card
        .to_string()
        .contains(context.caller.agent_project_id.as_str()));
}

#[tokio::test]
async fn takeover_without_advertised_elapsed_time_allows_only_one_action() {
    let service = CardService::new();
    lock(&service.state).no_answer_uptime = true;
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let target = editor();
    let clock = booted();
    let cancel = CancelHandle::pending();
    for _ in 0..2 {
        let admission = grants.require_takeover_dispatch_for_process(
            TakeoverAction::Move,
            &target,
            "Example Editor".into(),
            &context,
            &cancel,
            &clock,
        );
        tokio::pin!(admission);
        let card = tokio::select! {
            result = &mut admission => panic!("expected a once card, got {:?}", result.err()),
            card = service.card(1, 1) => card,
        };
        let body = serde_json::from_slice::<Value>(&card.body).unwrap();
        let options = body["params"]["options"].as_array().unwrap();
        assert_eq!(
            options[0]["label"],
            "Allow your mouse and keyboard once, only for this one action"
        );
        assert!(options.iter().all(|option| option["id"] != COMPUTER_30M));
        assert!(service.answer(
            card.header.corr,
            ScriptedAnswer::Answered(json!({"decision":"allow_once", "answered_uptime_ms":1})),
        ));
        let dispatch = tokio::time::timeout(HANG_GUARD, admission)
            .await
            .unwrap()
            .unwrap();
        assert!(!dispatch.timed());
        assert!(dispatch.into_token().admits(TakeoverAction::Move));
    }
}

#[tokio::test]
async fn a_different_app_requires_its_own_takeover_approval() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let clock = booted();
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
    let clock = booted();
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
    let mut clock = booted();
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

const APPROVED_AT_MS: u64 = 10_000_000;

struct TestWallClock(AtomicU64);

impl WallClock for TestWallClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

fn wall_clock_grants() -> (Arc<ComputerGrants>, Arc<TestWallClock>) {
    let wall = Arc::new(TestWallClock(AtomicU64::new(APPROVED_AT_MS)));
    let store = crate::agent_grants::AgentGrants::in_memory(Some("fixture".into()))
        .with_clock(wall.clone());
    let grants = Arc::new(ComputerGrants::in_memory().with_agent_grants(Arc::new(store)));
    grants.set_takeover_timed(true);
    (grants, wall)
}

#[tokio::test]
async fn wall_deadline_expires_takeover_even_if_the_lease_clock_pauses() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let (grants, wall) = wall_clock_grants();
    let clock = booted();
    let target = editor();
    approve(&service, &grants, &context, &target, &clock).await;
    let deadline = APPROVED_AT_MS + 1_800_000;
    wall.0.store(deadline - 1, Ordering::Relaxed);
    let rows = grants.timed_takeover_rows(None, clock.now(), |_| false);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].granted_at_ms, APPROVED_AT_MS);
    assert_eq!(rows[0].expires_at_ms, deadline);
    wall.0.store(deadline, Ordering::Relaxed);
    approve(&service, &grants, &context, &target, &clock).await;
    wall.0.store(deadline + 1_800_001, Ordering::Relaxed);
    assert!(grants
        .timed_takeover_rows(None, clock.now(), |_| false)
        .is_empty());
}

#[tokio::test]
async fn moving_the_wall_clock_before_approval_expires_it() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let (grants, wall) = wall_clock_grants();
    let clock = booted();
    let target = editor();
    approve(&service, &grants, &context, &target, &clock).await;
    wall.0.store(APPROVED_AT_MS - 1, Ordering::Relaxed);
    approve(&service, &grants, &context, &target, &clock).await;
}

#[tokio::test]
async fn posting_wall_clock_refusal_requires_a_new_timed_approval() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let (grants, wall) = wall_clock_grants();
    let clock = booted();
    let target = editor();
    approve(&service, &grants, &context, &target, &clock).await;
    let dispatch = tokio::time::timeout(
        HANG_GUARD,
        grants.require_takeover_dispatch_for_process(
            TakeoverAction::Move,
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
    let (_, approval) = dispatch.into_timed_parts();
    let approval = approval.expect("cached timed approval");

    wall.0.store(APPROVED_AT_MS - 1, Ordering::Relaxed);
    assert_eq!(approval.begin_posting(&grants, &clock, None, || ()), None);

    // Correct the wall clock before any other path can prune the approval.
    wall.0.store(APPROVED_AT_MS, Ordering::Relaxed);
    approve(&service, &grants, &context, &target, &clock).await;
}

#[tokio::test]
async fn sleep_then_an_in_window_wall_clock_rollback_cannot_extend_takeover() {
    use cerebellum_core::clock::MonoInstant;

    struct SuspendClock {
        awake: FakeClock,
        since_boot: FakeClock,
    }

    impl MonotonicClock for SuspendClock {
        fn now(&self) -> MonoInstant {
            self.awake.now()
        }

        fn suspend_inclusive_now(&self) -> MonoInstant {
            self.since_boot.now()
        }
    }

    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let (grants, wall) = wall_clock_grants();
    let mut clock = SuspendClock {
        awake: booted(),
        since_boot: booted(),
    };
    let target = editor();
    approve(&service, &grants, &context, &target, &clock).await;

    // Five minutes awake and forty suspended, with no expiry read before the
    // wall clock is set back to twenty minutes after the approval.
    clock.awake.advance(Duration::from_secs(5 * 60));
    clock.since_boot.advance(Duration::from_secs(45 * 60));
    wall.0
        .store(APPROVED_AT_MS + 20 * 60 * 1000, Ordering::Relaxed);
    approve(&service, &grants, &context, &target, &clock).await;
}

pub(crate) fn holder_context(service: &Arc<CardService>, holder: GrantHolder) -> ConsentContext {
    holder_context_at_epoch(service, holder, 1)
}

pub(crate) fn holder_context_at_epoch(
    service: &Arc<CardService>,
    holder: GrantHolder,
    epoch: u64,
) -> ConsentContext {
    let agent = holder.agent_id();
    let mut stamp = stamp(agent);
    stamp.scope_epoch = epoch;
    if let GrantHolder::Worker { scope_ref, .. } = &holder {
        stamp.kind = ScopeKind::Worker;
        stamp.scope_ref = scope_ref.clone();
    }
    let mut context = context(TestCarrier::with_scope(service, stamp.clone()));
    context.caller.agent_project_id = agent.into();
    context.caller.scope = Some(crate::permission_scope::ScopeKey::from_stamp(&stamp));
    context.caller.holder = Some(holder);
    context
}

fn head(agent_id: &str) -> GrantHolder {
    GrantHolder::Head {
        agent_id: agent_id.into(),
    }
}

fn worker(scope_ref: &str) -> GrantHolder {
    GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: scope_ref.into(),
    }
}

#[tokio::test]
async fn a_different_agent_requires_its_own_timed_takeover_approval() {
    let service = CardService::new();
    let grants = grants();
    grants.set_takeover_timed(true);
    let target = editor();
    let clock = booted();
    for holder in [head("head"), head("another-head")] {
        let context = holder_context(&service, holder);
        approve(&service, &grants, &context, &target, &clock).await;
    }
}

#[tokio::test]
async fn heads_workers_and_siblings_cannot_share_timed_takeover_approval() {
    for (first, second) in [
        (head("head"), worker("worker-a")),
        (worker("worker-a"), head("head")),
        (worker("worker-a"), worker("worker-b")),
    ] {
        let service = CardService::new();
        let grants = grants();
        grants.set_takeover_timed(true);
        let target = editor();
        let clock = booted();
        for holder in [first, second] {
            let context = holder_context(&service, holder);
            approve(&service, &grants, &context, &target, &clock).await;
        }
        assert_eq!(
            grants
                .timed_takeover_rows(None, clock.now(), |_| false)
                .len(),
            2
        );
    }
}

#[tokio::test]
async fn same_epoch_worker_reconnect_keeps_approval_but_task_end_removes_it() {
    let service = CardService::new();
    let grants = grants();
    grants.set_takeover_timed(true);
    let target = editor();
    let clock = booted();
    let head_context = holder_context(&service, head("head"));
    let worker_context = holder_context(&service, worker("worker-a"));
    for context in [&head_context, &worker_context] {
        approve(&service, &grants, context, &target, &clock).await;
    }
    let revived = holder_context(&service, worker("worker-a"));
    let dispatch = tokio::time::timeout(
        HANG_GUARD,
        grants.require_takeover_dispatch_for_process(
            TakeoverAction::Move,
            &target,
            "Editor".into(),
            &revived,
            &CancelHandle::pending(),
            &clock,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(dispatch.timed());
    assert!(!dispatch.admission().waited);
    grants
        .revoke_timed_takeover_scopes(|scope| Some(scope) == worker_context.caller.scope.as_ref());
    let rows = grants.timed_takeover_rows(None, clock.now(), |_| false);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].holder, head("head"));
    let successor = holder_context_at_epoch(&service, worker("worker-a"), 2);
    approve(&service, &grants, &successor, &target, &clock).await;
}

#[tokio::test]
async fn turning_on_device_checks_requires_a_new_timed_approval() {
    let service = CardService::new();
    service.enable_card_picks();
    let mut context = context(TestCarrier::new(&service));
    context.approvals.device_check = false;
    let grants = grants();
    grants.set_takeover_timed(true);
    let target = editor();
    let clock = booted();
    approve(&service, &grants, &context, &target, &clock).await;
    context.approvals.device_check = true;
    let card = approve(&service, &grants, &context, &target, &clock).await;
    assert_eq!(card["require_presence"], true);
}

#[tokio::test]
async fn timed_takeover_cards_leave_the_device_check_to_approvals_when_it_decides() {
    let mut plain = None;
    for (approvals_decides, setting, member) in [
        (false, false, None),
        (false, true, Some("require_presence")),
        (true, false, Some("everyday")),
        (true, true, Some("everyday")),
    ] {
        let service = CardService::new();
        service.enable_card_picks();
        if approvals_decides {
            service.enable_card_check_setting();
        }
        let mut context = context(TestCarrier::new(&service));
        context.approvals.device_check = setting;
        let grants = grants();
        grants.set_takeover_timed(true);
        let card = approve(&service, &grants, &context, &editor(), &booted()).await;
        let mut expected = plain.get_or_insert_with(|| card.clone()).clone();
        if let Some(member) = member {
            expected[member] = json!(true);
        } else {
            assert!(card.get("everyday").is_none(), "{card}");
            assert!(card.get("require_presence").is_none(), "{card}");
        }
        assert_eq!(card, expected);
    }
}

/// Our setting says nothing about a check on which Approvals decides, so
/// switching it on neither replaces the open card nor ends the approval
/// before its 30 minutes are over.
#[tokio::test]
async fn our_device_check_setting_never_ends_a_timed_approval_that_approvals_decided_on() {
    let service = CardService::new();
    service.enable_card_check_setting();
    let mut context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let target = editor();
    let mut clock = booted();

    context.approvals.device_check = false;
    let waiting = context.clone().with_park_limit(Duration::from_millis(5));
    let cancel = CancelHandle::pending();
    let pending = grants
        .require_takeover_dispatch_for_process(
            TakeoverAction::Move,
            &target,
            "Example Editor".into(),
            &waiting,
            &cancel,
            &clock,
        )
        .await
        .err();
    assert!(matches!(pending, Some(ConsentRefusal::Pending { .. })));
    let card = service.card(1, 1).await;

    context.approvals.device_check = true;
    let joined = grants.require_takeover_dispatch_for_process(
        TakeoverAction::Move,
        &target,
        "Example Editor".into(),
        &context,
        &cancel,
        &clock,
    );
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
    ));
    let joined = tokio::time::timeout(HANG_GUARD, joined)
        .await
        .unwrap()
        .unwrap();
    assert!(joined.admission().waited && joined.timed());

    clock.advance(Duration::from_secs(1799));
    let covered = tokio::time::timeout(
        HANG_GUARD,
        grants.require_takeover_dispatch_for_process(
            TakeoverAction::Move,
            &target,
            "Example Editor".into(),
            &context,
            &cancel,
            &clock,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!covered.admission().waited);
    let cards = service
        .calls()
        .iter()
        .filter(|(method, _)| method == wire::CONSENT_REQUEST)
        .count();
    assert_eq!(cards, 1);

    clock.advance(Duration::from_secs(1));
    approve(&service, &grants, &context, &target, &clock).await;
}

#[tokio::test]
async fn whole_computer_permission_keeps_its_own_enforcement_without_seeding_timed_takeover() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let clock = booted();
    let target = editor();
    approve(&service, &grants, &context, &target, &clock).await;
    let whole_card = AnsweredQuestion {
        process_code: None,
        holder: context.caller.holder.clone(),
        card_ref: "whole-computer-card".into(),
        subject: Subject::Takeover {
            conversation_key: context.caller.conversation_key.clone(),
        },
        offered: vec![COMPUTER_30M],
        identity: None,
        restored: false,
    };
    assert!(matches!(
        grants.apply_answer(
            &whole_card,
            &CardEnding::Granted {
                choice_id: COMPUTER_30M.into()
            }
        ),
        Settlement::Allowed { .. }
    ));
    let other = ProcessGrant {
        pid: target.pid + 1,
        bundle_identity: "com.example.Other".into(),
        ..target.clone()
    };
    for process in [&target, &other] {
        let dispatch = tokio::time::timeout(
            HANG_GUARD,
            grants.require_takeover_dispatch_for_process(
                TakeoverAction::Move,
                process,
                "Editor".into(),
                &context,
                &CancelHandle::pending(),
                &clock,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            dispatch.admission().row.is_some(),
            "a held whole-computer permission must be enforced"
        );
        assert!(!dispatch.timed());
    }
    let rows = grants.timed_takeover_rows(None, clock.now(), |_| false);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target, target);
}

#[tokio::test]
async fn an_exited_process_loses_its_permission_and_inventory_entry() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let clock = booted();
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
    let clock = booted();
    let prior = open();
    prior.set_takeover_timed(true);
    approve(&service, &prior, &context, &target, &clock).await;
    drop(prior);
    let reopened = open();
    reopened.set_takeover_timed(true);
    approve(&service, &reopened, &context, &target, &clock).await;
}

#[tokio::test]
async fn a_deleted_fonso_loses_its_timed_takeover_before_it_is_removed() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let grants = grants();
    grants.set_takeover_timed(true);
    let clock = booted();
    approve(&service, &grants, &context, &editor(), &clock).await;
    let dispatch = grants
        .require_takeover_dispatch_for_process(
            TakeoverAction::Move,
            &editor(),
            "Example Editor".into(),
            &context,
            &CancelHandle::pending(),
            &clock,
        )
        .await
        .unwrap();
    let approval = dispatch.into_timed_parts().1.unwrap();
    let begins = || {
        approval
            .begin_posting(&grants, &clock, None, || ())
            .is_some()
    };
    assert!(begins());

    grants
        .agent_grants()
        .end_for_test(context.caller.holder.as_ref().unwrap().agent_id());

    assert!(!begins(), "what is under way posts no more");
    assert!(grants
        .timed_takeover_rows(None, clock.suspend_inclusive_now(), |_| false)
        .is_empty());
}

/// Ask for the timed takeover and let `before_answer` run while the card is open.
async fn answer_after(
    (service, grants, context): (&Arc<CardService>, &Arc<ComputerGrants>, &ConsentContext),
    clock: &impl MonotonicClock,
    before_answer: impl FnOnce() -> Value,
) -> Result<TakeoverDispatch, ConsentRefusal> {
    let (target, cancel) = (editor(), CancelHandle::pending());
    let call = grants.require_takeover_dispatch_for_process(
        TakeoverAction::Move,
        &target,
        "Example Editor".into(),
        context,
        &cancel,
        clock,
    );
    let answer = async {
        let card = service.card(1, 1).await;
        let answer = ScriptedAnswer::Answered(before_answer());
        assert!(service.answer(card.header.corr, answer));
    };
    let (dispatch, ()) = tokio::join!(tokio::time::timeout(HANG_GUARD, call), answer);
    dispatch.unwrap()
}

/// The computer sleeps after the person answered and before the call goes on.
#[tokio::test]
async fn a_timed_takeover_runs_from_the_answer() {
    const MINUTE: u64 = 60_000;
    for slept in [4, 30] {
        let service = CardService::new();
        let context = context(TestCarrier::new(&service));
        let (grants, wall) = wall_clock_grants();
        let clock = crate::agent_grants::TestWebsiteClock::new();
        let dispatch = answer_after((&service, &grants, &context), &*clock, || {
            let answer = json!({
                "decision": "allow_once",
                "answered_at_ms": APPROVED_AT_MS,
                "answered_uptime_ms": clock.now_ms(),
            });
            clock.advance_ms(slept * MINUTE);
            wall.0.fetch_add(slept * MINUTE, Ordering::Relaxed);
            answer
        })
        .await;
        let rows = || grants.timed_takeover_rows(None, clock.suspend_inclusive_now(), |_| false);
        if slept == 30 {
            assert!(matches!(
                dispatch.err(),
                Some(ConsentRefusal::Unavailable {
                    reason: "grant_not_recorded",
                    ..
                })
            ));
            assert!(rows().is_empty());
            continue;
        }
        assert!(dispatch.unwrap().timed());
        assert_eq!(rows()[0].granted_at_ms, APPROVED_AT_MS);
        assert_eq!(rows()[0].expires_at_ms, APPROVED_AT_MS + 30 * MINUTE);
        clock.advance_ms(26 * MINUTE - 1);
        assert_eq!(rows().len(), 1);
        clock.advance_ms(1);
        assert!(
            rows().is_empty(),
            "the elapsed clock counts from the answer"
        );
    }
}

/// The computer's own clock can be set, so without the elapsed reading nobody
/// knows when the 30 minutes began.
#[tokio::test]
async fn an_answer_without_its_elapsed_time_starts_no_timed_takeover() {
    let service = CardService::new();
    let context = context(TestCarrier::new(&service));
    let (grants, _) = wall_clock_grants();
    let clock = booted();
    let dispatch = answer_after((&service, &grants, &context), &clock, || {
        json!({
            "decision": "allow_once",
            "answered_at_ms": APPROVED_AT_MS,
            "answered_uptime_ms": null,
        })
    })
    .await;
    assert!(matches!(
        dispatch.err(),
        Some(ConsentRefusal::Unavailable {
            reason: "grant_not_recorded",
            ..
        })
    ));
    assert!(grants
        .timed_takeover_rows(None, clock.now(), |_| false)
        .is_empty());
    approve(&service, &grants, &context, &editor(), &clock).await;
}

/// Two conversations ask for the same approval. The person allows it in one,
/// removes it, and only then the other's answer is applied.
#[tokio::test]
async fn an_older_card_does_not_bring_a_removed_timed_takeover_back() {
    let service = CardService::new();
    let first = context(TestCarrier::new(&service));
    let mut second = first.clone();
    second.caller.conversation_key = "another conversation".into();
    let (grants, _) = wall_clock_grants();
    let clock = booted();
    let rows = || grants.timed_takeover_rows(None, clock.now(), |_| false);

    let (target, cancel) = (editor(), CancelHandle::pending());
    let waiting = grants.require_takeover_dispatch_for_process(
        TakeoverAction::Move,
        &target,
        "Example Editor".into(),
        &first,
        &cancel,
        &clock,
    );
    let person = async {
        let older = service.card(1, 1).await;
        approve(&service, &grants, &second, &target, &clock).await;
        let id = rows()[0].id.clone();
        assert_eq!(
            grants.revoke_timed_takeover(&id, clock.now()),
            crate::permission_revoke::RevokeOutcome::Revoked
        );
        assert!(service.answer(
            older.header.corr,
            ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
        ));
    };
    let (refused, ()) = tokio::join!(tokio::time::timeout(HANG_GUARD, waiting), person);
    assert_eq!(
        refused.unwrap().err(),
        Some(ConsentRefusal::GrantedNotExecuted)
    );
    assert!(rows().is_empty());
}
