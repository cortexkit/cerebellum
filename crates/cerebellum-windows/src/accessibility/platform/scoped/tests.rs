use super::*;

#[test]
fn scoped_read_stops_waiting_for_a_worker_that_has_not_replied() {
    let (_worker, reply) = std::sync::mpsc::channel::<()>();
    let polls = std::cell::Cell::new(0);
    let stop = || {
        polls.set(polls.get() + 1);
        polls.get() == 3
    };
    let end = Instant::now() + std::time::Duration::from_secs(3);
    assert!(matches!(
        wait_for_reply(&reply, end, Some(&stop)),
        Err(Failure::RetryableDeadlineExceeded)
    ));
    assert_eq!(polls.get(), 3);
    assert!(Instant::now() < end);
}
use std::sync::mpsc::{channel, TryRecvError};

#[test]
fn scoped_uia_deadline_returns_while_the_worker_is_still_blocked() {
    let pid = std::process::id();
    let ProcessStartTime::Started(generation) = process_start_time(pid) else {
        panic!("the test process must have a creation time");
    };
    let (entered, entry) = channel();
    let (release, held) = channel();
    let (exited, exit) = channel();
    let end = Instant::now() + Duration::from_secs(4);
    let result = with_scoped_uia(pid, generation, end, move |_| {
        // Hold the real scoped callback without touching windows or a provider.
        let _ = entered.send(());
        let released = held.recv_timeout(Duration::from_secs(8));
        let _ = exited.send(released);
        Ok::<(), Failure>(())
    });
    assert_eq!(result, Err(Failure::RetryableDeadlineExceeded));
    assert_eq!(entry.try_recv(), Ok(()), "the worker must have entered");
    assert_eq!(exit.try_recv(), Err(TryRecvError::Empty));
    release.send(()).unwrap();
    assert_eq!(exit.recv_timeout(Duration::from_secs(4)), Ok(Ok(())));
}

/// A read near the end of its time has to stay possible: UI Automation itself
/// says which time limit it takes.
#[test]
fn ui_automation_takes_the_least_time_limit_we_set_and_none_below_it() {
    let pid = std::process::id();
    let ProcessStartTime::Started(generation) = process_start_time(pid) else {
        panic!("the test process must have a creation time");
    };
    let end = Instant::now() + Duration::from_secs(4);
    let taken = with_scoped_uia(pid, generation, end, move |uia| {
        let least = super::super::milliseconds(Duration::from_millis(1));
        let set = |limit| {
            UiaSource::put_uia_timeout(
                &uia.source.automation,
                super::super::UIA2_PUT_TRANSACTION_TIMEOUT,
                limit,
            )
            .is_ok()
        };
        Ok::<_, Failure>((set(least), set(least - 1)))
    });
    assert_eq!(taken, Ok((true, false)));
}
