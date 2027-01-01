use super::*;
use crate::cingulate_client::{
    card::GrantCardRequest,
    desk::{ConsentDesk, Ending as CardEnding, NoCard},
    live_call::{LiveCall, NotLive},
    route::{BoxFuture, CallError, CingulateOpener, CingulateRoute},
    wire,
};
use crate::computer_grants::{
    question_body,
    tests::{stamp, CardService},
    GrantNeed, QuestionCarrier, RouteLiveness, TAKEOVER_QUESTION_DEADLINE,
};
use crate::computer_grants_wire_tests::app_request;
use cerebellum_core::dispatch::InFlightGuard;
use tokio::time::Instant;

#[test]
fn checked_mutation_past_the_cutoff_does_not_mark_the_gate() {
    let terminal = Arc::new(TerminalArbiter::new(app_request(22)));
    let call: Arc<dyn crate::ability::call::AbilityCall> = terminal.clone();
    let pending = call
        .check_mutation(Instant::now() + Duration::from_secs(60))
        .unwrap();

    assert_eq!(pending.begin(Instant::now()), Err(MutationDenied::Stopped));
    assert_eq!(terminal.gate.0.load(Ordering::SeqCst) & MUTATION_BEGUN, 0);
}

#[test]
fn discarded_checked_mutation_does_not_mark_the_gate() {
    let terminal = Arc::new(TerminalArbiter::new(app_request(22)));
    let call: Arc<dyn crate::ability::call::AbilityCall> = terminal.clone();
    let cutoff = Instant::now() + Duration::from_secs(60);
    drop(call.clone().check_mutation(cutoff).unwrap());

    assert_eq!(terminal.gate.0.load(Ordering::SeqCst) & MUTATION_BEGUN, 0);
    assert!(!terminal.gate.stopped());
    assert_eq!(call.check_mutation(cutoff).unwrap().begin(cutoff), Ok(()));
    assert_ne!(terminal.gate.0.load(Ordering::SeqCst) & MUTATION_BEGUN, 0);
}

#[tokio::test]
async fn refused_checked_mutation_only_stops_the_gate_at_begin() {
    let editor = crate::agent_grants::ChangingSigner::new();
    let terminal = Arc::new(TerminalArbiter::new(app_request(22)));
    scope_call(
        terminal.clone(),
        crate::grant_enforcement::scope(crate::CancelHandle::pending(), async {
            let call: Arc<dyn crate::ability::call::AbilityCall> = terminal.clone();
            let cutoff = Instant::now() + Duration::from_secs(60);
            editor.track();
            assert_eq!(editor.replace(), editor.id());
            drop(call.clone().check_mutation(cutoff).unwrap());
            assert!(!terminal.gate.stopped());
            let pending = call.check_mutation(cutoff).unwrap();
            assert!(!terminal.gate.stopped());
            assert_eq!(pending.begin(cutoff), Err(MutationDenied::OrdinaryGrant));
            assert!(terminal.gate.stopped());
            assert_eq!(terminal.gate.0.load(Ordering::SeqCst) & MUTATION_BEGUN, 0);
        }),
    )
    .await;
}

#[tokio::test]
async fn every_view_checks_the_same_grants_and_terminal_stop() {
    use crate::ability::call::ABILITY_CALL;
    use crate::computer_capability::call::DESKTOP_CALL;
    use crate::grant_enforcement::{self, PERMISSION_CALL};
    use crate::user_browser::call::CHROME_CALL;

    let terminal = Arc::new(TerminalArbiter::new(app_request(22)));
    scope_call(
        terminal.clone(),
        grant_enforcement::scope(crate::CancelHandle::pending(), async {
            let invocation = cerebellum_ability_service::for_tests::runtime::guard();
            grant_enforcement::track_invocation(&invocation);
            let grants = grant_enforcement::current_grants().unwrap();
            assert!(Arc::ptr_eq(
                terminal.gate.1.lock().unwrap().as_ref().unwrap(),
                &grants
            ));
            let nested = grant_enforcement::scope(crate::CancelHandle::pending(), async {
                let nested = grant_enforcement::current_grants().unwrap();
                assert!(Arc::ptr_eq(
                    terminal.gate.1.lock().unwrap().as_ref().unwrap(),
                    &grants
                ));
                grant_enforcement::track_invocation(&invocation);
                nested
            })
            .await;
            assert!(Arc::ptr_eq(
                &grant_enforcement::current_grants().unwrap(),
                &grants
            ));
            assert!(Arc::ptr_eq(
                terminal.gate.1.lock().unwrap().as_ref().unwrap(),
                &nested
            ));

            let check_views = |result| {
                CALL_TERMINAL.with(|call| assert_eq!(call.begin_mutation(), result));
                CURRENT_CALL.with(|call| assert_eq!(call.begin_mutation(), result));
                DESKTOP_CALL.with(|call| assert_eq!(call.begin_mutation(), result));
                CHROME_CALL.with(|call| assert_eq!(call.begin_mutation(), result));
                ABILITY_CALL.with(|call| assert_eq!(call.begin_mutation(), result));
                PERMISSION_CALL.with(|call| assert_eq!(call.begin_mutation(), result));
            };
            check_views(Ok(()));
            PERMISSION_CALL.with(|call| assert!(call.stop(TerminalCause::Cancelled)));
            check_views(Err(MutationDenied::Stopped));
        }),
    )
    .await;
}

#[tokio::test]
async fn native_mutation_gate_rechecks_same_id_before_async_cancel_can_run() {
    let editor = crate::agent_grants::ChangingSigner::new();
    let request = subc_protocol::Frame::build(
        subc_protocol::FrameType::Request,
        subc_protocol::Flags::new(false, subc_protocol::Priority::Interactive, false),
        1,
        1,
        1,
        br#"{}"#.to_vec(),
    )
    .unwrap();
    let terminal = Arc::new(crate::TerminalArbiter::new(request));
    crate::terminal_arbiter::scope_call(
        terminal.clone(),
        crate::grant_enforcement::scope(crate::CancelHandle::pending(), async {
            editor.track();
            assert!(terminal.gate.begin_mutation());
            assert_eq!(editor.replace(), editor.id());
            assert!(!terminal.gate.begin_mutation());
            assert!(terminal.gate.stopped());
        }),
    )
    .await;
    assert!(
        !editor.in_use(),
        "completed calls are not reported as running even if their terminal is retained"
    );
}

#[tokio::test]
async fn commit_refusal_does_not_cancel_or_stop_the_outer_call() {
    use crate::{grant_enforcement, CancelHandle};

    let cancel = CancelHandle::pending();
    let calendar = crate::ability_grants::CalendarCall::new(Some(cancel.clone()));
    let request = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        1,
        1,
        1,
        b"{}".to_vec(),
    )
    .unwrap();
    let terminal = Arc::new(TerminalArbiter::new(request));
    crate::terminal_arbiter::scope_call(
        terminal.clone(),
        grant_enforcement::scope(cancel.clone(), async {
            calendar.track();
            assert!(grant_enforcement::commit_current());
            assert!(terminal.gate.begin_mutation());
            calendar.revoke();
            // Give the grant watcher a turn; ability-grant loss is not cancellation.
            tokio::task::yield_now().await;
            assert!(!grant_enforcement::commit_current());
            assert!(!terminal.gate.begin_mutation());
            assert!(!terminal.gate.stopped());
        }),
    )
    .await;
    assert!(!cancel.is_cancelled());
}

struct Fixture {
    service: Arc<CardService>,
    planes: Planes,
    guard: Arc<InFlightGuard>,
    route: Arc<dyn RouteLiveness>,
}

impl Fixture {
    fn new() -> Self {
        let planes = crate::tests::management_bound_planes(1, 1);
        let facts = planes.routes.get(1, 1).unwrap();
        let route = Arc::new(crate::BoundRoute {
            routes: planes.routes.clone(),
            channel: 1,
            epoch: 1,
            conversation_key: facts.identity.conversation_key.clone(),
        });
        Self {
            service: CardService::new(),
            guard: Arc::new(planes.health.enter_request()),
            route,
            planes,
        }
    }

    fn live(&self) -> Result<LiveCall, NotLive> {
        LiveCall::from_inbound(
            Some(&stamp("test-project")),
            &self.guard,
            self.route.clone(),
        )
    }
}

#[tokio::test]
async fn a_captured_hold_ends_when_its_arbiter_goes_away() {
    let fixture = Fixture::new();
    let terminal = Arc::new(TerminalArbiter::new(app_request(21)));
    let weak = Arc::downgrade(&terminal);
    let live = scope_call_sync(terminal.clone(), || {
        let live = fixture.live().unwrap();
        assert!(live.is_held());
        assert!(terminal.stop(TerminalCause::Cancelled));
        assert!(live.is_held(), "a stop is not a finalized reply");
        live
    });
    drop(terminal);
    assert!(weak.upgrade().is_none());
    assert!(fixture.route.route_open());
    assert!(!live.is_held());
    assert_eq!(
        live.refusal_with_existing_hold(Some(&stamp("test-project"))),
        Some(NotLive::CallEnded)
    );
    assert_eq!(
        live.refusal_with_existing_hold(None),
        Some(NotLive::Unscoped)
    );
    let mut no_agent = stamp("test-project");
    no_agent.attributes.agent_id = None;
    assert_eq!(
        live.refusal_with_existing_hold(Some(&no_agent)),
        Some(NotLive::NoAgent)
    );
    let script = crate::cingulate_client::ScriptedCingulate::new();
    let desk = ConsentDesk::new(Arc::new(script.clone()));
    assert!(matches!(desk.session(&live).await, Err(CallError::NotLive)));
    assert_eq!(script.opens(), 0);

    let standalone = fixture.live().unwrap();
    assert!(standalone.is_held());
    assert!(desk.session(&standalone).await.is_ok());
    assert_eq!(script.opens(), 1);
}

#[test]
fn live_call_entry_points_preserve_missing_guard_and_stamp_precedence() {
    let fixture = Fixture::new();
    let mut facts = fixture.planes.routes.get(1, 1).unwrap();
    facts.scope = None;
    let carrier = crate::RouteCarrier {
        desk: fixture.planes.consent.clone(),
        route: fixture.route.clone(),
        facts: facts.clone(),
        guard: None,
        call_key: None,
    };
    assert_eq!(carrier.live().unwrap_err(), NotLive::Unscoped);
    assert!(matches!(
        crate::browser_consent::live(&facts, &fixture.planes.routes, 1, 1),
        Err(CardEnding::NoCard(NoCard::NoAgentSession))
    ));
    assert_eq!(
        crate::consent_drain::live_call_on(&facts, &fixture.planes, (1, 1)).unwrap_err(),
        NotLive::CallEnded
    );
    crate::call_context::ROUTE_GUARD.sync_scope(fixture.guard.clone(), || {
        assert_eq!(
            crate::consent_drain::live_call_on(&facts, &fixture.planes, (1, 1)).unwrap_err(),
            NotLive::Unscoped
        );
    });
}

#[tokio::test]
async fn retained_accounting_guard_cannot_authorize_a_card_after_terminal_finalization() {
    let fixture = Fixture::new();
    let script = crate::cingulate_client::ScriptedCingulate::new();
    script.then(
        wire::CONSENT_REQUEST,
        crate::cingulate_client::Reply::Result(json!({"elicitation_id":"el_after_reply"})),
    );
    let desk = ConsentDesk::with_store(
        Arc::new(script.clone()),
        Arc::new(crate::cingulate_client::desk::FileRegistryStore::new(
            fixture.service.scratch().join("terminal.json"),
        )),
    );
    let terminal = Arc::new(crate::TerminalArbiter::new(app_request(19)));
    crate::terminal_arbiter::scope_call(terminal.clone(), async {
        let live = fixture.live().unwrap();
        let before = crate::cingulate_client::ScriptedCingulate::new();
        before.then(
            wire::CONSENT_REQUEST,
            crate::cingulate_client::Reply::Result(json!({"elicitation_id":"el_before_reply"})),
        );
        let before_desk = ConsentDesk::new(Arc::new(before.clone()));
        let card = || {
            GrantCardRequest::takeover(
                &question_body(&GrantNeed::Takeover, &["allow_once", "deny"], false, None),
                TAKEOVER_QUESTION_DEADLINE,
                None,
                None,
            )
            .unwrap()
        };
        let store = crate::agent_grants::AgentGrants::in_memory(Some("machine-test".into()));
        assert!(before_desk
            .session(&live)
            .await
            .unwrap()
            .raise_grant(card(), "before-reply", &store, false)
            .await
            .is_ok());
        let mut opened = desk.session(&live).await.unwrap();
        let retained_guard = fixture.guard.clone();
        terminal.finalize_reply_for_test();
        assert!(Arc::strong_count(&retained_guard) > 1);
        assert!(
            !live.is_held(),
            "an accounting guard is not post-reply consent authority"
        );
        assert!(matches!(desk.session(&live).await, Err(CallError::NotLive)));
        assert_eq!(
            opened
                .raise_grant(card(), "after-reply", &store, false)
                .await,
            Err(CardEnding::NoCard(NoCard::CallEnded))
        );
        assert_eq!(
            script.opens(),
            1,
            "only the route opened before finalization is allowed"
        );
        assert!(
            script.calls().is_empty(),
            "the existing route must raise no late card"
        );
    })
    .await;
}

struct FinalizingOpener(Arc<crate::cingulate_client::ScriptedCingulate>);
impl CingulateOpener for FinalizingOpener {
    fn open<'a>(
        &'a self,
        live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async move {
            crate::TerminalArbiter::current()
                .unwrap()
                .finalize_reply_for_test();
            self.0.open(live).await
        })
    }
}

#[tokio::test]
async fn a_route_open_that_outlasts_the_call_returns_not_live() {
    let fixture = Fixture::new();
    let script = crate::cingulate_client::ScriptedCingulate::new();
    let desk = ConsentDesk::with_store(
        Arc::new(FinalizingOpener(script.clone())),
        Arc::new(crate::cingulate_client::desk::FileRegistryStore::new(
            fixture.service.scratch().join("open-finalized.json"),
        )),
    );
    let terminal = Arc::new(crate::TerminalArbiter::new(app_request(20)));
    crate::terminal_arbiter::scope_call(terminal, async {
        let live = fixture.live().unwrap();
        assert!(matches!(desk.session(&live).await, Err(CallError::NotLive)));
        assert_eq!(script.opens(), 1);
        assert!(script.calls().is_empty());
    })
    .await;
}
