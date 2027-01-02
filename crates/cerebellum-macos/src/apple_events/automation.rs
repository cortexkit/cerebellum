use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::{events_open, native, RunningProcess};

const MAX_READ_TIME: Duration = Duration::from_secs(5);
const EVENT_NOT_PERMITTED: i32 = -1743;
const EVENT_WOULD_REQUIRE_CONSENT: i32 = -1744;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomationState {
    Allowed,
    Refused,
    Undecided,
    /// The passive query did not answer before its deadline.
    TimedOut,
    Failed(Option<i32>),
}

/// Read Automation permission without prompting, using the earlier of the
/// caller's deadline and the read's own five-second limit.
pub(crate) fn read(process: RunningProcess, deadline: Instant) -> AutomationState {
    if !events_open() {
        return AutomationState::Failed(None);
    }
    read_until(deadline, move |deadline| {
        if process.same_process().is_err() {
            return AutomationState::Failed(None);
        }
        state(native::automation_status(process.pid(), deadline))
    })
}

pub(crate) fn state(status: Result<i32, Option<i32>>) -> AutomationState {
    match status {
        Ok(0) => AutomationState::Allowed,
        Ok(EVENT_NOT_PERMITTED) => AutomationState::Refused,
        Ok(EVENT_WOULD_REQUIRE_CONSENT) => AutomationState::Undecided,
        Ok(n) => AutomationState::Failed(Some(n)),
        Err(n) => AutomationState::Failed(n),
    }
}

fn read_until(
    deadline: Instant,
    read: impl FnOnce(Instant) -> AutomationState + Send + 'static,
) -> AutomationState {
    let now = Instant::now();
    let deadline = deadline.min(now + MAX_READ_TIME);
    if deadline <= now {
        return AutomationState::TimedOut;
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    // Drop the thread handle rather than joining it: a stuck system call must
    // not delay either the caller beyond its deadline or the runtime's shutdown.
    if std::thread::Builder::new()
        .name("apple-events-permission".to_owned())
        .spawn(move || {
            if Instant::now() < deadline {
                let _ = sender.send(read(deadline));
            }
        })
        .is_err()
    {
        return AutomationState::Failed(None);
    }
    let answer = receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    match answer {
        Ok(state) if Instant::now() < deadline => state,
        Err(mpsc::RecvTimeoutError::Disconnected) if Instant::now() < deadline => {
            AutomationState::Failed(None)
        }
        _ => AutomationState::TimedOut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_consent_required_status_means_undecided() {
        assert_eq!(state(Ok(0)), AutomationState::Allowed);
        assert_eq!(state(Ok(-1743)), AutomationState::Refused);
        assert_eq!(state(Ok(-1744)), AutomationState::Undecided);
        assert_eq!(state(Ok(-600)), AutomationState::Failed(Some(-600)));
        assert_eq!(state(Err(Some(-50))), AutomationState::Failed(Some(-50)));
        assert_eq!(state(Err(None)), AutomationState::Failed(None));
    }

    #[test]
    fn automation_reads_start_closed_in_tests() {
        let process = RunningProcess::fixture("test.automation", std::process::id() as i32, 0);
        let deadline = Instant::now() + MAX_READ_TIME;
        assert_eq!(read(process, deadline), AutomationState::Failed(None));
        assert_eq!(
            native::automation_status(process.pid(), deadline),
            Err(None)
        );
    }

    #[test]
    fn expired_read_does_not_start_the_worker() {
        assert_eq!(
            read_until(Instant::now(), |_| panic!(
                "a read started after its deadline"
            )),
            AutomationState::TimedOut
        );
    }

    #[test]
    fn a_read_can_time_out_before_the_system_call_returns() {
        let (entered, started) = mpsc::sync_channel(1);
        let (release, blocked) = mpsc::channel::<()>();
        let (answer, result) = mpsc::sync_channel(1);
        let caller = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_millis(250);
            let state = read_until(deadline, move |cutoff| {
                assert_eq!(cutoff, deadline);
                entered.send(()).unwrap();
                let _ = blocked.recv();
                AutomationState::Allowed
            });
            answer.send(state).unwrap();
        });
        let began = started.recv_timeout(Duration::from_secs(2));
        let while_blocked = result.recv_timeout(Duration::from_secs(2));
        drop(release);
        caller.join().unwrap();
        began.expect("the fake system call ran");
        assert_eq!(while_blocked, Ok(AutomationState::TimedOut));
    }
}
