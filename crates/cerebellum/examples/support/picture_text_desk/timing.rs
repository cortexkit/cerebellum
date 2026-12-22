//! macOS timing record for one picture read: when the driver brought the test
//! app forward, what the read's fronting bracket reported, and when each
//! ScreenCaptureKit phase ran. Every instant is written as milliseconds from
//! the start of the read call, so a slow phase can be found in the log
//! without a debugger. Reading these records samples nothing on screen.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Milliseconds from `origin` to `at`; negative when `at` came first.
pub fn offset_ms(origin: Instant, at: Instant) -> f64 {
    match at.checked_duration_since(origin) {
        Some(after) => millis(after),
        None => -millis(origin.duration_since(at)),
    }
}

/// Whole microseconds as milliseconds, so whole milliseconds stay exact.
fn millis(duration: Duration) -> f64 {
    duration.as_micros() as f64 / 1000.0
}

/// What the product's own probe hooks reported for one read, with the
/// read's start as the origin of every time.
pub struct PictureTiming<'a> {
    pub origin: Instant,
    /// How long the driver's own front took before the read began.
    pub driver_front: Option<Duration>,
    pub bound_ms: u64,
    pub previous_frontmost: Option<u32>,
    pub longest_fronted_interval_ms: Option<u64>,
    pub restore: Option<String>,
    pub stop: Option<String>,
    pub restore_started_by_cutoff: Option<bool>,
    /// The pixel cutoff and the deadline of the bracket's front.
    pub cutoff: Option<Instant>,
    pub deadline: Option<Instant>,
    /// The product's front request, and its confirmations counted from it.
    pub front_requested_at: Option<Instant>,
    pub confirmed_front_ms: Option<f64>,
    pub restore_confirmed_ms: Option<f64>,
    /// ScreenCaptureKit and visibility phases, in the order they ran.
    pub stamps: &'a [(&'static str, Instant)],
}

impl PictureTiming<'_> {
    pub fn json(&self) -> Value {
        let at = |instant: Option<Instant>| instant.map(|at| offset_ms(self.origin, at));
        let front_requested_ms = at(self.front_requested_at);
        let from_request = |ms: Option<f64>| front_requested_ms.zip(ms).map(|(a, b)| a + b);
        json!({
            "driver_front_ms": self.driver_front.map(millis),
            "bound_ms": self.bound_ms,
            "previous_frontmost": self.previous_frontmost,
            "longest_fronted_interval_ms": self.longest_fronted_interval_ms,
            "restore": self.restore,
            "stop": self.stop,
            "restore_started_by_cutoff": self.restore_started_by_cutoff,
            "front_requested_ms": front_requested_ms,
            "front_confirmed_ms": from_request(self.confirmed_front_ms),
            "restore_confirmed_ms": from_request(self.restore_confirmed_ms),
            "pixel_cutoff_ms": at(self.cutoff),
            "deadline_ms": at(self.deadline),
            "phases": self
                .stamps
                .iter()
                .map(|(phase, instant)| json!({"phase": phase, "at_ms": offset_ms(self.origin, *instant)}))
                .collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_time_counts_from_the_read_start() {
        let origin = Instant::now() + Duration::from_secs(1);
        let ms = Duration::from_millis;
        let stamps = [
            ("picture_sck_capture_started", origin + ms(40)),
            ("picture_sck_capture_returned", origin + ms(90)),
        ];
        let timing = PictureTiming {
            origin,
            driver_front: Some(ms(120)),
            bound_ms: 200,
            previous_frontmost: Some(7),
            longest_fronted_interval_ms: Some(0),
            restore: Some("NotNeeded".into()),
            stop: None,
            restore_started_by_cutoff: Some(false),
            cutoff: Some(origin + ms(210)),
            deadline: Some(origin + ms(210)),
            front_requested_at: Some(origin + ms(10)),
            confirmed_front_ms: Some(30.0),
            restore_confirmed_ms: None,
            stamps: &stamps,
        }
        .json();
        assert_eq!(timing["driver_front_ms"], 120.0);
        assert_eq!(timing["front_requested_ms"], 10.0);
        assert_eq!(timing["front_confirmed_ms"], 40.0);
        assert_eq!(timing["restore_confirmed_ms"], Value::Null);
        assert_eq!(timing["pixel_cutoff_ms"], 210.0);
        assert_eq!(timing["phases"][0]["at_ms"], 40.0);
        assert_eq!(timing["phases"][1]["phase"], "picture_sck_capture_returned");
        assert_eq!(timing["phases"][1]["at_ms"], 90.0);
    }

    #[test]
    fn an_instant_before_the_read_start_is_negative() {
        let origin = Instant::now() + Duration::from_secs(1);
        assert_eq!(offset_ms(origin, origin - Duration::from_millis(25)), -25.0);
        assert_eq!(offset_ms(origin, origin), 0.0);
    }
}
