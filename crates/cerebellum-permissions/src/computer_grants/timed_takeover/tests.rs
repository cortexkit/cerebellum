use super::*;
use crate::computer_grants::tests::{context, CardService, TestCarrier};
use cerebellum_core::clock::FakeClock;

struct ClosedRoute;

impl RouteLiveness for ClosedRoute {
    fn route_open(&self) -> bool {
        false
    }

    fn conversation_open(&self) -> bool {
        true
    }
}

// Set up an eligible pending question, then change liveness at the commit
// boundary. The checks that run earlier while waiting may already have passed.
fn assert_remember_refuses(
    change: impl FnOnce(&mut ConsentContext, &CancelHandle, &watch::Sender<bool>),
    expected: ConsentRefusal,
) {
    let service = CardService::new();
    let mut context = context(TestCarrier::new(&service));
    let (draining, drain) = watch::channel(false);
    context.drain = drain;
    let cancel = CancelHandle::pending();
    let clock = FakeClock::new();
    let now = clock.now();
    let grants = ComputerGrants::in_memory();
    grants.set_takeover_timed(true);
    let target = ProcessGrant {
        pid: 70,
        bundle_identity: "com.example.Editor".into(),
        process_generation_evidence: "1000".into(),
    };
    let (key, scope) = approval_key(&target, &context, &cancel).unwrap();
    let id = lock(&grants.state)
        .timed_takeover
        .entry(key.clone(), &grants.takeover_reading(now), false, None)
        .unwrap()
        .id
        .clone();
    let question = Question {
        key,
        id,
        scope,
        conversation: context.caller.conversation_key.clone(),
        app: "Editor".into(),
        previous_granted_at_ms: None,
    };

    change(&mut context, &cancel, &draining);

    assert_eq!(
        grants.remember_timed_takeover(&question, &context, &cancel, None, now),
        Err(expected)
    );
    assert!(grants.timed_takeover_rows(None, now, |_| false).is_empty());
}

#[test]
fn remembering_timed_takeover_refuses_a_closed_route() {
    assert_remember_refuses(
        |context, _, _| context.route = Arc::new(ClosedRoute),
        ConsentRefusal::RouteClosed,
    );
}

#[test]
fn remembering_timed_takeover_refuses_cancellation() {
    assert_remember_refuses(|_, cancel, _| cancel.cancel(), ConsentRefusal::Cancelled);
}

#[test]
fn remembering_timed_takeover_refuses_drain() {
    assert_remember_refuses(
        |_, _, draining| {
            draining.send_replace(true);
        },
        ConsentRefusal::Cancelled,
    );
}
