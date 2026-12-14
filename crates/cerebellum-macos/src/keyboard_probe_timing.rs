//! Keyboard posting timings for the process selected by the attended app-use probe.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static CAPTURE: Mutex<Option<Capture>> = Mutex::new(None);
static NEXT_CAPTURE: AtomicU64 = AtomicU64::new(0);

struct Capture {
    pid: u32,
    token: u64,
    started: Instant,
    attempts: Vec<PostTiming>,
}

#[derive(Debug, Default)]
pub struct PostTiming {
    pub recovery: bool,
    pub returned: bool,
    pub offset: Duration,
    pub generation_reads: [Option<Duration>; 2],
    pub enumerate_windows: Option<Duration>,
    /// Full private wrapper, including authentication and the native call.
    pub private_wrapper: Option<Duration>,
    /// Time in `SLEventPostToPid` alone, not evidence of delivery.
    pub skylight_post: Option<Duration>,
    pub elapsed: Duration,
}

thread_local! {
    // The routing attempt and all its reads and calls run synchronously on one
    // thread, although the probe that drains them may run on another thread.
    static ATTEMPT: RefCell<Option<PostTiming>> = const { RefCell::new(None) };
}

pub fn begin(pid: u32) {
    *CAPTURE.lock().unwrap() = Some(Capture {
        pid,
        token: NEXT_CAPTURE.fetch_add(1, Ordering::Relaxed),
        started: Instant::now(),
        attempts: Vec::new(),
    });
}

pub fn take() -> Vec<PostTiming> {
    CAPTURE
        .lock()
        .unwrap()
        .take()
        .map_or_else(Vec::new, |capture| capture.attempts)
}

pub fn attempt<T, E>(
    pid: u32,
    recovery: bool,
    route: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let active = CAPTURE
        .lock()
        .unwrap()
        .as_ref()
        .filter(|capture| capture.pid == pid)
        .map(|capture| (capture.token, capture.started));
    let Some((token, capture_started)) = active else {
        return route();
    };

    struct ClearAttempt;
    impl Drop for ClearAttempt {
        fn drop(&mut self) {
            ATTEMPT.take();
        }
    }
    ATTEMPT.set(Some(PostTiming {
        recovery,
        ..PostTiming::default()
    }));
    let _clear = ClearAttempt;
    let started = Instant::now();
    let result = route();
    let elapsed = started.elapsed();
    if let Some(mut timing) = ATTEMPT.take() {
        timing.offset = started.duration_since(capture_started);
        timing.elapsed = elapsed;
        timing.returned = result.is_ok();
        if let Some(capture) = CAPTURE
            .lock()
            .unwrap()
            .as_mut()
            .filter(|c| c.token == token)
        {
            capture.attempts.push(timing);
        }
    }
    result
}

#[derive(Clone, Copy)]
pub enum Phase {
    GenerationRead,
    EnumerateWindows,
    PrivateWrapper,
    SkyLightPost,
}

pub fn measure<T>(phase: Phase, operation: impl FnOnce() -> T) -> T {
    let started = ATTEMPT.with(|attempt| attempt.borrow().is_some().then(Instant::now));
    let result = operation();
    if let Some(started) = started {
        let duration = started.elapsed();
        ATTEMPT.with_borrow_mut(|attempt| {
            if let Some(timing) = attempt {
                match phase {
                    Phase::GenerationRead => {
                        if let Some(slot) = timing.generation_reads.iter_mut().find(|r| r.is_none())
                        {
                            *slot = Some(duration);
                        }
                    }
                    Phase::EnumerateWindows => timing.enumerate_windows = Some(duration),
                    Phase::PrivateWrapper => timing.private_wrapper = Some(duration),
                    Phase::SkyLightPost => timing.skylight_post = Some(duration),
                }
            }
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_timing_records_reads_misses_posts_and_refusals_separately() {
        let pid = std::process::id();
        begin(pid);
        assert_eq!(
            attempt(pid.wrapping_add(1), false, || Ok::<_, ()>(7)),
            Ok(7)
        );
        let expected = crate::process_start_time_micros(pid).expect("can inspect own process");
        let read = || {
            assert_eq!(
                measure(Phase::GenerationRead, || crate::process_start_time_micros(
                    pid
                )),
                Some(expected)
            );
        };
        for index in 0..26 {
            attempt(pid, false, || {
                read();
                if index == 0 {
                    // This is a fake window list; the unit test never uses the window server.
                    measure(Phase::EnumerateWindows, || ());
                }
                read();
                measure(Phase::PrivateWrapper, || {
                    measure(Phase::SkyLightPost, || ())
                });
                Ok::<_, ()>(())
            })
            .unwrap();
        }
        assert_eq!(
            attempt(pid, true, || Err::<(), _>("refused")),
            Err("refused")
        );

        let records = take();
        assert_eq!(records.len(), 27);
        assert!(records[0].enumerate_windows.is_some());
        assert!(records[1..]
            .iter()
            .all(|record| record.enumerate_windows.is_none()));
        assert!(records[..26].iter().all(|record| record.returned
            && !record.recovery
            && record.skylight_post.is_some()
            && record.private_wrapper >= record.skylight_post));
        assert!(!records[26].returned);
        assert!(records[26].recovery);
        assert!(records[26].skylight_post.is_none());
        let generation: Vec<_> = records
            .iter()
            .flat_map(|record| record.generation_reads)
            .flatten()
            .collect();
        assert_eq!(generation.len(), 52);
        let total: Duration = generation.iter().sum();
        println!(
            "own-process generation: {} reads, {total:?} total, {:?} max",
            generation.len(),
            generation.iter().max().unwrap()
        );
    }
}
