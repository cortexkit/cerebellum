use super::fronting::*;
use cerebellum_computer::dispatch::{
    FrontingStop, HardwareInputSnapshot, HeartbeatMarker, HeartbeatObservation, HeartbeatProbe,
    IdleGateRefusal, SeizeWatcher, SourcedInputEvent, UserIdleEstimator,
};
use cerebellum_computer::fronting_clock::FakeClock;
use cerebellum_computer::platform::{FrontingSession, IdleReading, ProcessGrant};
use cerebellum_desktop::for_tests;
use std::sync::Arc;
use std::time::Duration;

const TARGET: u32 = 4242;
const PREVIOUS: u32 = 100;
const OUR_PID: i64 = 7;

fn seen(probe: HeartbeatProbe) -> HeartbeatObservation {
    HeartbeatObservation::Seen {
        marker: probe.marker,
        source_unix_process_id: OUR_PID,
        observed_at_ms: probe.posted_at_ms,
    }
}

#[allow(dead_code)]
mod support {
    use crate as cerebellum;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/it/support/computer.rs"
    ));
}

#[path = "one_way_marker_tests.rs"]
mod one_way_marker;
