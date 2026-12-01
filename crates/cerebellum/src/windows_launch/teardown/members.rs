use std::collections::{btree_map::Entry, BTreeMap};
use std::io;
use std::time::{Duration, Instant};

pub(super) struct MemberTracker<H> {
    history: u32,
    last_total: u32,
    handles: BTreeMap<u32, H>,
    last_observation_error: Option<String>,
}

impl<H> MemberTracker<H> {
    pub(super) fn at_entry(total: u32, active: u32) -> io::Result<Self> {
        // The entry accounting read separates previously absent members from
        // those we must observe. A child that exits just before entry is not
        // waited on; one still active at entry must be retained or counted missing.
        let history = total.checked_sub(active).ok_or_else(|| {
            io::Error::other(format!(
                "job process count mismatch: entry total={total}, active={active}"
            ))
        })?;
        Ok(Self {
            history,
            last_total: total,
            handles: BTreeMap::new(),
            last_observation_error: None,
        })
    }

    pub(super) fn observe(
        &mut self,
        ids: impl IntoIterator<Item = u32>,
        mut retain: impl FnMut(u32) -> io::Result<H>,
    ) {
        for pid in ids {
            if let Entry::Vacant(slot) = self.handles.entry(pid) {
                match retain(pid) {
                    Ok(handle) => {
                        slot.insert(handle);
                    }
                    Err(error) => self.last_observation_error = Some(format!("PID {pid}: {error}")),
                }
            }
        }
    }

    pub(super) fn note_error(&mut self, error: impl std::fmt::Display) {
        self.last_observation_error = Some(error.to_string());
    }

    pub(super) fn record_total(&mut self, total: u32) -> io::Result<()> {
        if total < self.last_total {
            return Err(io::Error::other(format!(
                "job process count mismatch: total decreased from {} to {total}",
                self.last_total,
            )));
        }
        self.last_total = total;
        Ok(())
    }

    pub(super) fn len(&self) -> usize {
        self.handles.len()
    }

    pub(super) fn snapshot(&self) -> MemberSnapshot<H>
    where
        H: Clone,
    {
        MemberSnapshot {
            history: self.history,
            handles: self.handles.clone(),
            last_observation_error: self.last_observation_error.clone(),
        }
    }
}

pub(super) struct MemberSnapshot<H> {
    history: u32,
    handles: BTreeMap<u32, H>,
    last_observation_error: Option<String>,
}

impl<H> MemberSnapshot<H> {
    pub(super) fn len(&self) -> usize {
        self.handles.len()
    }

    pub(super) fn contains(&self, pid: u32) -> bool {
        self.handles.contains_key(&pid)
    }

    pub(super) fn prove_exit_after_zero(
        &self,
        deadline: Instant,
        mut wait: impl FnMut(&H, Duration) -> io::Result<bool>,
    ) -> io::Result<()> {
        for handle in self.handles.values() {
            wait_for_member(handle, deadline, &mut wait)?;
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    pub(super) fn reconcile(&self, total: u32) -> io::Result<()> {
        if total.checked_sub(self.history).map(|count| count as usize) == Some(self.len()) {
            return Ok(());
        }
        let detail = self
            .last_observation_error
            .as_ref()
            .map(|error| format!("; last observation error: {error}"))
            .unwrap_or_default();
        Err(io::Error::other(format!(
            "job process count mismatch: total={total}, historical={}, retained={}{detail}",
            self.history,
            self.len(),
        )))
    }
}

pub(super) fn wait_for_member<H>(
    handle: &H,
    deadline: Instant,
    wait: impl FnOnce(&H, Duration) -> io::Result<bool>,
) -> io::Result<()> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() || !wait(handle, remaining)? || Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "job member exit was not signaled before the teardown deadline",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_job_teardown_rejects_an_unsignaled_member_after_zero() {
        let mut tracker = MemberTracker::at_entry(2, 2).unwrap();
        tracker.observe([1, 2], |pid| Ok(pid == 1));
        let snapshot = tracker.snapshot();
        let mut observed = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        let result = snapshot.prove_exit_after_zero(deadline, |signaled, remaining| {
            assert!(remaining <= Duration::from_secs(5));
            observed.push(*signaled);
            Ok(*signaled)
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(observed, [true, false]);

        let result = snapshot.prove_exit_after_zero(deadline, |_, _| Ok(true));
        assert!(result.is_ok());
    }

    #[test]
    fn windows_job_teardown_accepts_a_late_admission_that_was_retained_and_waited_on() {
        let mut tracker = MemberTracker::at_entry(4, 1).unwrap();
        tracker.observe([1], |pid| Ok(pid as u64));
        tracker.observe([1, 2], |pid| {
            assert_eq!(pid, 2, "do not reopen a retained process handle");
            Ok(200_u64)
        });
        tracker.record_total(5).unwrap();
        assert_eq!(tracker.len(), 2);
        let snapshot = tracker.snapshot();
        let mut waited = Vec::new();
        snapshot
            .prove_exit_after_zero(Instant::now() + Duration::from_secs(5), |handle, _| {
                waited.push(*handle);
                Ok(true)
            })
            .unwrap();
        assert_eq!(waited, [1, 200]);
        snapshot.reconcile(5).unwrap();
    }

    #[test]
    fn windows_job_teardown_rejects_a_member_that_entered_and_left_between_passes() {
        let mut tracker = MemberTracker::at_entry(4, 1).unwrap();
        tracker.observe([1], |_| Ok(()));
        tracker.observe([], |_| panic!("the late member already left"));
        tracker.record_total(5).unwrap();
        let snapshot = tracker.snapshot();
        snapshot
            .prove_exit_after_zero(Instant::now() + Duration::from_secs(5), |_, _| Ok(true))
            .unwrap();
        let error = snapshot.reconcile(5).unwrap_err();
        assert_eq!(
            error.to_string(),
            "job process count mismatch: total=5, historical=3, retained=1",
        );
    }
}
