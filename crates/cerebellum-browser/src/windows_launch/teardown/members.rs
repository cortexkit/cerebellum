use std::collections::{btree_map::Entry, BTreeMap};
use std::io;
use std::time::{Duration, Instant};

pub(super) struct MemberTracker<H> {
    history: Option<u32>,
    last_total: u32,
    handles: BTreeMap<u32, H>,
    #[cfg(any(test, browser_fixtures))]
    last_observation_error: Option<String>,
    #[cfg(any(test, browser_fixtures))]
    retention_errors: BTreeMap<u32, String>,
}

pub(super) struct DrainAccounting {
    pub(super) unseen: Option<u32>,
    #[cfg(any(test, browser_fixtures))]
    pub(super) diagnostic: String,
}

impl<H> MemberTracker<H> {
    pub(super) fn at_entry(total: u32, active: u32) -> Self {
        // A child that exits just before entry is history and isn't waited on.
        // A child never retained by any pass also isn't waited on. Once the job
        // reports zero active members, it has left the job and counts as unseen.
        let history = total.checked_sub(active);
        Self {
            history,
            last_total: total,
            handles: BTreeMap::new(),
            #[cfg(any(test, browser_fixtures))]
            last_observation_error: history
                .is_none()
                .then(|| format!("invalid entry counts: total={total}, active={active}")),
            #[cfg(any(test, browser_fixtures))]
            retention_errors: BTreeMap::new(),
        }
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
                        #[cfg(any(test, browser_fixtures))]
                        self.retention_errors.remove(&pid);
                    }
                    Err(_error) => {
                        #[cfg(any(test, browser_fixtures))]
                        self.retention_errors.insert(pid, _error.to_string());
                    }
                }
            }
        }
    }

    pub(super) fn note_error(&mut self, _error: impl std::fmt::Display) {
        #[cfg(any(test, browser_fixtures))]
        {
            self.last_observation_error = Some(_error.to_string());
        }
    }

    pub(super) fn record_total(&mut self, total: u32) {
        if total < self.last_total {
            #[cfg(any(test, browser_fixtures))]
            {
                self.last_observation_error = Some(format!(
                    "total decreased from {} to {total}",
                    self.last_total,
                ));
            }
            self.history = None;
        }
        self.last_total = total;
    }

    pub(super) fn len(&self) -> usize {
        self.handles.len()
    }

    pub(super) fn snapshot(&self) -> MemberSnapshot<H>
    where
        H: Clone,
    {
        MemberSnapshot {
            handles: self.handles.clone(),
        }
    }

    /// Once the snapshot has signaled, return evidence only if the final pass
    /// shows a zero-active job and did not add a handle we still need to wait on.
    pub(super) fn completion_after_wait(
        &self,
        active: u32,
        waited: &MemberSnapshot<H>,
    ) -> Option<DrainAccounting> {
        if active != 0 || self.len() != waited.len() {
            return None;
        }
        let unseen = self.history.and_then(|history| {
            self.last_total
                .checked_sub(history)?
                .checked_sub(self.len().try_into().ok()?)
        });
        Some(DrainAccounting {
            unseen,
            #[cfg(any(test, browser_fixtures))]
            diagnostic: self.count_diagnostic(unseen),
        })
    }

    #[cfg(any(test, browser_fixtures))]
    fn count_diagnostic(&self, unseen: Option<u32>) -> String {
        let show = |count: Option<u32>| count.map_or_else(|| "unknown".into(), |n| n.to_string());
        let mut detail = format!(
            "total={}, historical={}, retained={}, unseen={}",
            self.last_total,
            show(self.history),
            self.len(),
            show(unseen),
        );
        if !self.retention_errors.is_empty() {
            detail.push_str(&format!("; unretained PIDs: {:?}", self.retention_errors));
        }
        if let Some(error) = &self.last_observation_error {
            detail.push_str(&format!("; last observation error: {error}"));
        }
        detail
    }
}

pub(super) struct MemberSnapshot<H> {
    handles: BTreeMap<u32, H>,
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
        let mut tracker = MemberTracker::at_entry(2, 2);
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
        let mut tracker = MemberTracker::at_entry(4, 1);
        tracker.observe([1], |pid| Ok(pid as u64));
        tracker.observe([1, 2], |pid| {
            assert_eq!(pid, 2, "do not reopen a retained process handle");
            Ok(200_u64)
        });
        tracker.record_total(5);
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
        assert_eq!(
            tracker.completion_after_wait(0, &snapshot).unwrap().unseen,
            Some(0)
        );
    }

    #[test]
    fn windows_job_teardown_releases_and_counts_a_member_that_entered_and_left_between_passes() {
        let mut tracker = MemberTracker::at_entry(4, 1);
        tracker.observe([1], |_| Ok(()));
        tracker.observe([], |_| panic!("the late member already left"));
        tracker.record_total(5);
        let snapshot = tracker.snapshot();
        snapshot
            .prove_exit_after_zero(Instant::now() + Duration::from_secs(5), |_, _| Ok(true))
            .unwrap();
        assert!(tracker.completion_after_wait(1, &snapshot).is_none());
        let accounting = tracker
            .completion_after_wait(0, &snapshot)
            .expect("release with zero active and all seen handles signaled");
        assert_eq!(accounting.unseen, Some(1));
        assert_eq!(
            accounting.diagnostic,
            "total=5, historical=3, retained=1, unseen=1",
        );
    }

    #[test]
    fn windows_job_teardown_counts_an_unretained_pid_and_reports_its_error() {
        let mut tracker = MemberTracker::at_entry(1, 1);
        tracker.observe([1], |_| Ok(()));
        tracker.observe([2], |_| Err(io::Error::other("handle access denied")));
        tracker.record_total(2);
        let snapshot = tracker.snapshot();
        snapshot
            .prove_exit_after_zero(Instant::now() + Duration::from_secs(5), |_, _| Ok(true))
            .unwrap();
        let accounting = tracker.completion_after_wait(0, &snapshot).unwrap();
        assert_eq!(accounting.unseen, Some(1));
        assert!(accounting
            .diagnostic
            .contains("2: \"handle access denied\""));
    }

    #[test]
    fn windows_job_teardown_can_release_when_the_telemetry_total_is_invalid() {
        let mut tracker = MemberTracker::at_entry(2, 1);
        tracker.observe([1], |_| Ok(()));
        tracker.record_total(1);
        let snapshot = tracker.snapshot();
        snapshot
            .prove_exit_after_zero(Instant::now() + Duration::from_secs(5), |_, _| Ok(true))
            .unwrap();
        let accounting = tracker.completion_after_wait(0, &snapshot).unwrap();
        assert_eq!(accounting.unseen, None);
        assert!(accounting
            .diagnostic
            .contains("total decreased from 2 to 1"));
    }
}
