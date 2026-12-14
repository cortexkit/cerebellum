//! Correlation of one mouse callback with its own heartbeat batch.

pub(super) struct Window<T> {
    point: (i32, i32),
    marker_tag: usize,
    until_ms: u64,
    markers: usize,
    candidate: Option<T>,
}

impl<T> Window<T> {
    pub(super) fn new(point: (i32, i32), marker_tag: usize, until_ms: u64) -> Self {
        Self {
            point,
            marker_tag,
            until_ms,
            markers: 0,
            candidate: None,
        }
    }

    pub(super) fn marker(&mut self, tag: usize, arrived_ms: u64) {
        if tag == self.marker_tag && arrived_ms <= self.until_ms {
            self.markers += 1;
        }
    }

    pub(super) fn hold_move(
        &mut self,
        arrived_ms: u64,
        point: (i32, i32),
        candidate: impl FnOnce() -> T,
    ) -> bool {
        if point != self.point || arrived_ms > self.until_ms || self.candidate.is_some() {
            return false;
        }
        // A program can imitate a no-op move at the cursor's own pixel within the
        // heartbeat window; it can't hide a real move.
        self.candidate = Some(candidate());
        true
    }

    pub(super) fn ready(&self) -> bool {
        self.markers == 1 && self.candidate.is_some()
    }

    pub(super) fn finish(self, posted: usize) -> Option<(T, bool)> {
        let accepted = posted == 2 && self.ready();
        self.candidate.map(|candidate| (candidate, accepted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POINT: (i32, i32) = (100, -100);
    const DEADLINE: u64 = 30;
    const MARKER: usize = 0x1234;
    const PREVIOUS_MARKER: usize = 0x4321;

    fn window() -> Window<&'static str> {
        Window::new(POINT, MARKER, DEADLINE)
    }

    #[test]
    fn accepts_one_exact_move_with_its_batch_marker() {
        let mut window = window();
        assert!(window.hold_move(1, POINT, || "first"));
        assert!(!window.ready());
        window.marker(MARKER, DEADLINE);
        assert!(window.ready());
        assert_eq!(window.finish(2), Some(("first", true)));
    }

    #[test]
    fn rejects_a_move_one_pixel_away_even_with_its_batch_marker() {
        let mut window = window();
        assert!(!window.hold_move(1, (POINT.0 + 1, POINT.1), || "different"));
        window.marker(MARKER, 2);
        assert!(!window.ready());
        assert_eq!(window.finish(2), None);
    }

    #[test]
    fn rejects_a_move_after_the_deadline_even_with_its_batch_marker() {
        let mut window = window();
        window.marker(MARKER, 1);
        assert!(!window.hold_move(DEADLINE + 1, POINT, || "late"));
        assert!(!window.ready());
        assert_eq!(window.finish(2), None);
    }

    #[test]
    fn rejects_a_held_move_without_a_marker_from_its_batch() {
        let mut window = window();
        window.hold_move(1, POINT, || "unconfirmed");
        assert!(!window.ready());
        assert_eq!(window.finish(2), Some(("unconfirmed", false)));
    }

    #[test]
    fn rejects_a_marker_from_a_previous_heartbeat_batch() {
        let mut window = window();
        window.hold_move(1, POINT, || "unconfirmed");
        window.marker(PREVIOUS_MARKER, 2);
        assert!(!window.ready());
        assert_eq!(window.finish(2), Some(("unconfirmed", false)));
    }

    #[test]
    fn rejects_the_second_exact_move_in_the_same_window() {
        let mut window = window();
        window.hold_move(1, POINT, || "first");
        assert!(!window.hold_move(2, POINT, || "second"));
        window.marker(MARKER, 3);
        assert_eq!(window.finish(2), Some(("first", true)));
    }

    #[test]
    fn rejects_an_out_of_window_marker_and_an_incomplete_post() {
        let mut late = window();
        late.hold_move(1, POINT, || "unconfirmed");
        late.marker(MARKER, DEADLINE + 1);
        assert_eq!(late.finish(2), Some(("unconfirmed", false)));

        let mut incomplete = window();
        incomplete.hold_move(1, POINT, || "unconfirmed");
        incomplete.marker(MARKER, 2);
        assert_eq!(incomplete.finish(1), Some(("unconfirmed", false)));
    }
}
