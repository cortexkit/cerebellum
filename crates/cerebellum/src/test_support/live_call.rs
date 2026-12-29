use std::sync::Arc;

use cerebellum_core::clock::FakeClock;
use cerebellum_core::dispatch::{DispatchTimingState, InFlightGuard};
use subc_protocol::scope::ScopeStamp;

use crate::cingulate_client::live_call::LiveCall;
use crate::computer_grants::AlwaysOpenRoute;

pub(crate) type InboundCallFixture = (LiveCall, Arc<InFlightGuard>);

/// Bind the guard alongside the call: the call itself only holds a weak reference.
pub(crate) fn inbound_call(stamp: Option<&ScopeStamp>) -> InboundCallFixture {
    let clock = FakeClock::default();
    let timing = Arc::new(DispatchTimingState::new(&clock));
    let guard = Arc::new(timing.enter(&clock));
    let live = LiveCall::from_inbound(stamp, &guard, Arc::new(AlwaysOpenRoute)).unwrap();
    (live, guard)
}

#[test]
fn dropping_the_in_flight_guard_ends_the_live_call() {
    let stamp = crate::computer_grants::tests::stamp("test-agent");
    let (live, guard) = inbound_call(Some(&stamp));
    assert!(live.is_held());

    drop(guard);

    assert!(!live.is_held());
}
