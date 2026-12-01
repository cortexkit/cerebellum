use std::io;
use std::time::{Duration, Instant};

pub(super) struct MemberSnapshot<H> {
    total_at_start: u32,
    handles: Vec<H>,
}

impl<H> MemberSnapshot<H> {
    pub(super) fn capture(
        read_total: impl FnOnce() -> io::Result<u32>,
        retain_members: impl FnOnce() -> io::Result<Vec<H>>,
    ) -> io::Result<Self> {
        Ok(Self {
            total_at_start: read_total()?,
            handles: retain_members()?,
        })
    }

    pub(super) fn prove_exit_after_zero(
        &self,
        deadline: Instant,
        mut wait: impl FnMut(&H, Duration) -> io::Result<bool>,
        read_total: impl FnOnce() -> io::Result<u32>,
    ) -> io::Result<()> {
        for handle in &self.handles {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || !wait(handle, remaining)? {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "job member exit was not signaled before the teardown deadline",
                ));
            }
        }
        // A child could have entered and left the job after the snapshot,
        // so zero active processes does not establish that we waited on it.
        if read_total()? != self.total_at_start {
            return Err(io::Error::other(
                "the job admitted a process after the member snapshot began",
            ));
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn windows_job_teardown_rejects_an_unsignaled_member_after_zero() {
        let snapshot = MemberSnapshot::capture(|| Ok(2), || Ok(vec![true, false])).unwrap();
        let mut observed = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        let result = snapshot.prove_exit_after_zero(
            deadline,
            |signaled, remaining| {
                assert!(remaining <= Duration::from_secs(5));
                observed.push(*signaled);
                Ok(*signaled)
            },
            || Ok(2),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(observed, [true, false]);

        let result = snapshot.prove_exit_after_zero(deadline, |_, _| Ok(true), || Ok(2));
        assert!(result.is_ok());
    }

    #[test]
    fn windows_job_teardown_rejects_assignment_after_snapshot_began() {
        let total = Cell::new(1);
        let snapshot = MemberSnapshot::capture(
            || Ok(total.get()),
            || {
                total.set(2);
                Ok(vec![()])
            },
        )
        .unwrap();
        let result = snapshot.prove_exit_after_zero(
            Instant::now() + Duration::from_secs(5),
            |_, _| Ok(true),
            || Ok(total.get()),
        );
        assert!(result.is_err(), "late job assignment was not accounted for");
    }
}
