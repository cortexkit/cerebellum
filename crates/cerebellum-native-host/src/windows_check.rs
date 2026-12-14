use std::io;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub(super) enum IdentityCheck {
    Parent,
    Peer,
}

impl IdentityCheck {
    fn deadline(self, started: Instant) -> Instant {
        started
            + match self {
                // With cold Windows signature caches, verifying the launcher
                // and Chrome signatures can take more than a second.
                Self::Parent => Duration::from_secs(3),
                Self::Peer => Duration::from_secs(1),
            }
    }

    #[cfg(windows)]
    pub(super) fn on_worker<T: Send + 'static>(
        self,
        check: impl FnOnce() -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let (result, wait) = mpsc::sync_channel(1);
        let deadline = self.deadline(Instant::now());
        std::thread::Builder::new()
            .name("native-messaging-identity".into())
            .spawn(move || {
                let _ = result.send(check());
            })?;
        // The worker owns its handles, but cannot connect or send frames. A late
        // verdict has no receiver and does not delay exit from main.
        receive_before(deadline, Instant::now, |remaining| {
            wait.recv_timeout(remaining)
        })
    }
}

fn receive_before<T>(
    deadline: Instant,
    now: impl Fn() -> Instant,
    receive: impl FnOnce(Duration) -> Result<io::Result<T>, mpsc::RecvTimeoutError>,
) -> io::Result<T> {
    let result =
        receive(deadline.saturating_duration_since(now())).map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => timed_out(),
            mpsc::RecvTimeoutError::Disconnected => {
                io::Error::other("native messaging identity check stopped")
            }
        })?;
    if now() >= deadline {
        return Err(timed_out());
    }
    result
}

fn timed_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "native messaging identity check timed out",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn ready_verdict(check: IdentityCheck, at: Duration) -> io::Result<&'static str> {
        let started = Instant::now();
        let now = Cell::new(started);
        receive_before(
            check.deadline(started),
            || now.get(),
            |_| {
                // A verdict can be ready by the time a delayed waiter runs.
                now.set(started + at);
                Ok(Ok("verified"))
            },
        )
    }

    #[test]
    fn windows_parent_uses_a_verdict_ready_before_three_seconds() {
        assert_eq!(
            ready_verdict(IdentityCheck::Parent, Duration::from_millis(2_999)).unwrap(),
            "verified"
        );
    }

    #[test]
    fn windows_parent_discards_a_verdict_at_the_deadline() {
        assert_eq!(
            ready_verdict(IdentityCheck::Parent, Duration::from_secs(3))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn windows_peer_still_discards_a_verdict_after_one_second() {
        assert_eq!(
            ready_verdict(IdentityCheck::Peer, Duration::from_millis(1_001))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
    }
}
