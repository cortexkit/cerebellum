//! Phase stamps for one explicitly armed picture attempt in the desk probe.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

static ACTIVE: Mutex<Option<Attempt>> = Mutex::new(None);
static NEXT_ATTEMPT: AtomicU64 = AtomicU64::new(0);

struct Attempt {
    window: u32,
    token: u64,
    stamps: Vec<(&'static str, Instant)>,
}

pub fn begin_picture_timing_for_probe(window: u32) {
    *ACTIVE.lock().unwrap() = Some(Attempt {
        window,
        token: NEXT_ATTEMPT.fetch_add(1, Ordering::Relaxed),
        stamps: Vec::with_capacity(64),
    });
}

pub fn take_picture_timing_for_probe() -> Vec<(&'static str, Instant)> {
    ACTIVE
        .lock()
        .unwrap()
        .take()
        .map_or_else(Vec::new, |a| a.stamps)
}

/// Record why the window enumeration about to run is needed, as a phase of
/// the armed attempt, so the probe's log can name the caller of each
/// `picture_sck_enumeration_started` that follows. Called by the module's
/// own callers immediately before they enumerate.
pub fn note_enumeration_purpose_for_probe(purpose: &'static str) {
    stamp(enumeration_token(), purpose);
}

pub(crate) fn token(window: u32) -> Option<u64> {
    ACTIVE
        .lock()
        .unwrap()
        .as_ref()
        .filter(|a| a.window == window)
        .map(|a| a.token)
}

pub(crate) fn enumeration_token() -> Option<u64> {
    ACTIVE.lock().unwrap().as_ref().map(|a| a.token)
}

pub(crate) fn stamp(token: Option<u64>, phase: &'static str) {
    let Some(token) = token else { return };
    let now = Instant::now();
    if let Some(attempt) = ACTIVE.lock().unwrap().as_mut().filter(|a| a.token == token) {
        attempt.stamps.push((phase, now));
    }
}

/// Pair the start with a return stamp even when the native query fails.
pub(crate) struct Step(Option<u64>, &'static str);

impl Step {
    pub(crate) fn new(token: Option<u64>, start: &'static str, end: &'static str) -> Self {
        stamp(token, start);
        Self(token, end)
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        stamp(self.0, self.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_probe_excludes_other_windows_and_late_completions() {
        begin_picture_timing_for_probe(41);
        let first = token(41);
        stamp(token(42), "other window");
        stamp(first, "first capture requested");
        assert_eq!(
            take_picture_timing_for_probe()[0].0,
            "first capture requested"
        );

        begin_picture_timing_for_probe(41);
        stamp(first, "late first completion");
        stamp(token(41), "second capture requested");
        let stamps = take_picture_timing_for_probe();
        assert_eq!(stamps.len(), 1);
        assert_eq!(stamps[0].0, "second capture requested");
    }
}
