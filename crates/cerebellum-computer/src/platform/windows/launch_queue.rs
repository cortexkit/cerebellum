use std::collections::VecDeque;

pub(super) struct VerifyQueue<T> {
    ordinary: VecDeque<T>,
    priority: VecDeque<T>,
    capacity: usize,
    in_flight: bool,
    prefer_priority: bool,
}

impl<T> VerifyQueue<T> {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            ordinary: VecDeque::new(),
            priority: VecDeque::new(),
            capacity,
            in_flight: false,
            prefer_priority: true,
        }
    }

    pub(super) fn push(&mut self, work: T, priority: bool) -> bool {
        // Reserve room for the running slice so a full queue cannot lose its continuation.
        if self.ordinary.len() + self.priority.len() + usize::from(self.in_flight) >= self.capacity
        {
            return false;
        }
        if priority {
            self.priority.push_back(work);
        } else {
            self.ordinary.push_back(work);
        }
        true
    }

    pub(super) fn promote(&mut self, matches_key: impl FnMut(&T) -> bool) {
        if let Some(position) = self.ordinary.iter().position(matches_key) {
            self.priority
                .push_back(self.ordinary.remove(position).unwrap());
        }
    }

    pub(super) fn start(&mut self) -> Option<T> {
        if self.in_flight {
            return None;
        }
        let priority =
            !self.priority.is_empty() && (self.prefer_priority || self.ordinary.is_empty());
        let next = if priority {
            self.priority.pop_front()
        } else {
            self.ordinary.pop_front()
        }?;
        self.in_flight = true;
        self.prefer_priority = !priority;
        Some(next)
    }

    pub(super) fn finish(&mut self, continuation: Option<T>) {
        debug_assert!(self.in_flight);
        self.in_flight = false;
        if let Some(work) = continuation {
            self.ordinary.push_back(work);
        }
    }
}

// Reusing the queue is only safe if this slice saved a longer verified prefix.
pub(super) fn advanced_on_deadline(timed_out: bool, resume_offset: u64, offset: u64) -> bool {
    timed_out && offset > resume_offset
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_verifier_hint_runs_at_the_next_boundary_then_ordinary_work_runs() {
        let mut queue = VerifyQueue::new(4);
        assert!(queue.push(0, false));
        assert_eq!(queue.start(), Some(0));
        assert!(queue.push(1, false));
        assert!(queue.push(2, false));
        // Prefer an already queued hint; a second sighting of its key does not copy it.
        queue.promote(|&key| key == 2);
        queue.promote(|&key| key == 2);
        assert!(queue.push(3, true));
        assert!(!queue.push(4, true), "both lanes share the same bound");
        assert_eq!(queue.start(), None, "no interruption of the in-flight job");
        queue.finish(None);
        assert_eq!(queue.start(), Some(2), "queued hint was not promoted");
        queue.finish(None);
        assert_eq!(queue.start(), Some(1), "ordinary lane must not starve");
        queue.finish(None);
        assert_eq!(queue.start(), Some(3));
        queue.finish(None);
        assert_eq!(queue.start(), None, "promotion duplicated the pending job");
    }

    #[test]
    fn windows_verifier_rotates_an_advancing_slice_without_another_read() {
        let mut queue = VerifyQueue::new(2);
        assert!(queue.push(("large", 0), true));
        let (key, offset) = queue.start().unwrap();
        assert!(queue.push(("ordinary", 0), false));
        assert!(!queue.push(("overflow", 0), false));
        queue.finish(advanced_on_deadline(true, offset, 64).then_some((key, 64)));
        assert_eq!(queue.start(), Some(("ordinary", 0)));
        queue.finish(None);
        let (key, offset) = queue.start().expect("continuation needs no new read");
        assert_eq!((key, offset), ("large", 64));
        queue.finish(advanced_on_deadline(true, offset, 128).then_some((key, 128)));
        assert_eq!(queue.start(), Some(("large", 128)));
        queue.finish(None);
        assert_eq!(queue.start(), None);
    }

    #[test]
    fn windows_verifier_does_not_rotate_without_progress_or_a_deadline() {
        assert!(!advanced_on_deadline(true, 0, 0));
        assert!(!advanced_on_deadline(true, 64, 64));
        assert!(!advanced_on_deadline(true, 64, 0));
        assert!(!advanced_on_deadline(false, 0, 64));
    }
}
