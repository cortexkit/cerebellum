//! A program that the Fonso runs in its own chat shares the chat's 30 minutes of
//! mouse control in one app. No other program does.

use super::*;
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::clock::MonotonicClock;
use cerebellum_core::consent::TakeoverAction;
use computer_grants::TakeoverDispatch;

type Moved = Result<TakeoverDispatch, ConsentRefusal>;

/// Planes with the approval for 30 minutes switched on, the chat bound at 8 and
/// its program at 9.
async fn mouse_planes(consent: &tests::ScriptedConsent) -> Planes {
    consent.script.advertise_answer_uptime();
    let planes = plain_planes(consent);
    planes
        .management
        .apps
        .computer_grants()
        .set_takeover_timed(true);
    bind_held(&planes).await;
    planes
}

async fn move_mouse(planes: &Planes, facts: &AcceptedBindFacts, channel: u16) -> Moved {
    let (tx, _rx) = mpsc::channel(1);
    let mut context = consent_context(planes, facts, &tx, channel, 3);
    context.park_limit = Duration::from_millis(5);
    planes
        .management
        .apps
        .computer_grants()
        .require_takeover_dispatch_for_process(
            TakeoverAction::Move,
            &ProcessGrant {
                pid: 70,
                bundle_identity: "com.example.Editor".into(),
                process_generation_evidence: "1000".into(),
            },
            "Example Editor".into(),
            &context,
            &CancelHandle::pending(),
            planes.lease_clock.as_ref(),
        )
        .await
}

async fn chat_moves(planes: &Planes) -> Moved {
    let facts = planes.routes.get(8, 3).unwrap();
    call_context::ROUTE_GUARD
        .scope(
            Arc::new(planes.health.enter_request()),
            with_program_detail(
                planes,
                None,
                codemode::with_card_records(planes.calls.clone(), move_mouse(planes, &facts, 8)),
            ),
        )
        .await
}

async fn program_moves(planes: &Planes, facts: &AcceptedBindFacts, key: &str) -> Moved {
    assert!(matches!(
        planes.calls.begin_scoped(
            "reserved:basal",
            key,
            "head-conversation",
            facts.scope.as_ref().map(ScopeIdentity::from_stamp),
            wall_clock_ms()
        ),
        Begin::Execute(_)
    ));
    call_context::ROUTE_GUARD
        .scope(
            Arc::new(planes.health.enter_request()),
            with_program_detail(
                planes,
                Some(json!({"action":"move"})),
                cerebellum_core::reply_notes::RESULT_BIND.scope(
                    Some(("computer_use".into(), facts.clone())),
                    codemode::with_card_records(
                        planes.calls.clone(),
                        call_context::CALL_KEY.scope(key.into(), move_mouse(planes, facts, 9)),
                    ),
                ),
            ),
        )
        .await
}

fn allowed_now(planes: &Planes) -> Value {
    answered_accepted(planes, CARD, "allow_once")
}

/// The chat asks and the person allows it while that call waits.
async fn chat_is_allowed(planes: &Planes, consent: &tests::ScriptedConsent) {
    consent.raises(CARD);
    consent
        .script
        .then(wire::CONSENT_AWAIT, Reply::Result(allowed_now(planes)));
    let moved = chat_moves(planes).await.unwrap();
    assert!(moved.admission().waited && moved.timed());
}

fn approvals(planes: &Planes) -> usize {
    planes
        .management
        .apps
        .computer_grants()
        .timed_takeover_rows(None, planes.lease_clock.suspend_inclusive_now(), |_| false)
        .len()
}

fn moves_without_asking(moved: Moved) {
    let moved = moved.unwrap();
    assert!(!moved.admission().waited && moved.timed());
}

#[tokio::test]
async fn a_program_of_the_chat_uses_the_chats_thirty_minutes() {
    let consent = tests::ScriptedConsent::new();
    let planes = mouse_planes(&consent).await;
    chat_is_allowed(&planes, &consent).await;
    let program = planes.routes.get(9, 3).unwrap();
    moves_without_asking(program_moves(&planes, &program, "first").await);
    moves_without_asking(program_moves(&planes, &program, "second").await);
    assert_eq!(consent.cards().len(), 1);
}

#[tokio::test]
async fn a_programs_card_starts_thirty_minutes_for_the_program_and_the_chat() {
    let consent = tests::ScriptedConsent::new();
    let planes = mouse_planes(&consent).await;
    let program = planes.routes.get(9, 3).unwrap();
    consent.raises(CARD);
    assert!(matches!(
        program_moves(&planes, &program, "asked").await,
        Err(ConsentRefusal::Pending { .. })
    ));
    assert_eq!(
        consent.cards()[0]["title"],
        "Let this Fonso use your mouse in Example Editor for 30 minutes?"
    );
    assert_eq!(
        approvals(&planes),
        0,
        "nothing is allowed before the answer"
    );

    consent.feed(json!([allowed_now(&planes)]));
    let entries = late(&planes, 9).await;
    assert_eq!(only_entry(&entries)["detail"]["consent"], "approved");
    assert_eq!(approvals(&planes), 1);
    assert!(
        planes
            .consent
            .raised(CARD)
            .is_none_or(|card| card.lifecycle.final_report.is_none()),
        "the program hasn't used the answer yet, so nothing is reported"
    );
    moves_without_asking(program_moves(&planes, &program, "repeated").await);
    moves_without_asking(chat_moves(&planes).await);
    assert_eq!(consent.cards().len(), 1);
}

/// The approval can be taken back while the program's card is still open. Its
/// answer then allows nothing.
#[tokio::test]
async fn a_withdrawn_approval_is_not_started_by_the_programs_answer() {
    let consent = tests::ScriptedConsent::new();
    let planes = mouse_planes(&consent).await;
    let program = planes.routes.get(9, 3).unwrap();
    consent.raises(CARD);
    assert!(program_moves(&planes, &program, "asked").await.is_err());
    planes
        .management
        .apps
        .computer_grants()
        .revoke_timed_takeover_for_agent("test-project");
    consent.feed(json!([allowed_now(&planes)]));
    late(&planes, 9).await;
    assert_eq!(approvals(&planes), 0);
}

/// Nobody waits for the chat's own card any more, and no program asked with it,
/// so its answer allows no later call.
#[tokio::test]
async fn a_late_answer_to_the_chats_own_card_starts_nothing() {
    let consent = tests::ScriptedConsent::new();
    let planes = mouse_planes(&consent).await;
    consent.raises(CARD);
    consent.unanswered(CARD);
    assert!(matches!(
        chat_moves(&planes).await,
        Err(ConsentRefusal::Pending { .. })
    ));
    consent.feed(json!([allowed_now(&planes)]));
    late(&planes, 9).await;
    assert_eq!(approvals(&planes), 0);
}

/// The chat's approval is running, but it isn't theirs: an automation and its
/// program, a worker's program and a program outside of any chat.
#[tokio::test]
async fn no_other_program_gets_the_chats_thirty_minutes() {
    let consent = tests::ScriptedConsent::new();
    let planes = mouse_planes(&consent).await;
    chat_is_allowed(&planes, &consent).await;
    let program = planes.routes.get(9, 3).unwrap();
    let (tx, _rx) = mpsc::channel(1);
    let chat = |facts: &AcceptedBindFacts| consent_context(&planes, facts, &tx, 9, 3).program_chat;
    assert!(chat(&program).is_some());

    let mut automation = program.clone();
    automation.flow_id = Some("fixture-flow".into());
    let mut worker = program.clone();
    worker
        .codemode_head
        .as_mut()
        .unwrap()
        .scope
        .as_mut()
        .unwrap()
        .kind = subc_protocol::scope::ScopeKind::Worker;
    let mut no_chat = program.clone();
    no_chat.codemode_head = None;
    for (who, facts) in [
        ("automation", automation),
        ("worker", worker),
        ("no chat", no_chat),
    ] {
        assert_eq!(chat(&facts), None, "{who}");
        consent.raises("ordinary-card");
        let moved = program_moves(&planes, &facts, who).await;
        assert!(moved.is_err(), "{who} may not move the mouse unasked");
    }
    for card in &consent.cards()[1..] {
        assert_eq!(
            card["title"], "Let this Fonso use your mouse and keyboard?",
            "{card}"
        );
    }
    assert_eq!(approvals(&planes), 1);
}
