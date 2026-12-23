//! When the person last used the computer, although our own marker came after.
//!
//! Before an action in an app that is in front, the watch sends a marker key to
//! prove that it hears the keyboard. Windows counts that key as input, so the
//! idle time starts again. The same action then asks how long the person has
//! been away, and without this it would take our own marker for the person.
//!
//! The rule for telling the two apart is the one of [`InputTrail`]: Windows'
//! last-input time must lie within our own `SendInput` call, which may last one
//! step of the clock. On top of that, neither Raw Input nor the counters for
//! touch, pen and unseen input may have noticed anyone since. Anything less,
//! and Windows' own time stands.

use super::input_trail::InputTrail;
use super::person_input_reading::{InputTimes, UnseenInput};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The last marker of the watch. All times are `GetTickCount` times.
pub(super) struct OwnMarker(Mutex<Option<Sent>>);

struct Sent {
    trail: InputTrail,
    /// The last input before this marker that wasn't a marker as well.
    persons_last: u32,
    /// What Raw Input and the counters said before the marker.
    seen: Option<u32>,
    unseen: u64,
    /// Raw Input reported the marker, so it would have reported a key or the
    /// mouse too.
    echoed: bool,
}

impl OwnMarker {
    pub(super) const fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn sent(&self) -> MutexGuard<'_, Option<Sent>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Send the marker with `post`, which returns how many events went out.
    pub(super) fn send(
        &self,
        times: &impl InputTimes,
        unseen: &UnseenInput,
        post: impl FnOnce() -> usize,
    ) -> usize {
        // Read before the last input: what arrives in between then shows as a
        // difference later on.
        let (seen, count) = (times.last_seen(), unseen.count());
        let last = times.last_input();
        let persons_last = self.persons_last(last, times, unseen);
        let mut trail = InputTrail::new(last);
        trail.before_marker(times.last_input(), times.now());
        let posted = unseen.account_for_post(times, post);
        trail.marker_seen(times.now());
        *self.sent() = persons_last
            .filter(|_| posted == 1)
            .map(|persons_last| Sent {
                trail,
                persons_last,
                seen,
                unseen: count,
                echoed: false,
            });
        posted
    }

    pub(super) fn echoed(&self) {
        if let Some(sent) = self.sent().as_mut() {
            sent.echoed = true;
        }
    }

    /// When someone else than our marker last used the computer. `last` is
    /// Windows' last-input time, read just now, and the answer if it isn't
    /// certain that this was our marker.
    pub(super) fn persons_last(
        &self,
        last: Option<u32>,
        times: &impl InputTimes,
        unseen: &UnseenInput,
    ) -> Option<u32> {
        let ours = self.sent().as_ref().and_then(|sent| {
            (sent.echoed
                && sent.seen == times.last_seen()
                && sent.unseen == unseen.count()
                && sent.trail.others_idle_ms(last, times.now()).is_some())
            .then_some(sent.persons_last)
        });
        ours.or(last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A desk whose clock starts shortly before it wraps.
    struct Desk {
        now: Cell<u32>,
        last: Cell<Option<u32>>,
        seen: Cell<Option<u32>>,
        unseen: UnseenInput,
        marker: OwnMarker,
    }

    impl InputTimes for Desk {
        fn last_input(&self) -> Option<u32> {
            self.last.get()
        }
        fn last_seen(&self) -> Option<u32> {
            self.seen.get()
        }
        fn now(&self) -> u32 {
            self.now.get()
        }
    }

    const START: u32 = u32::MAX - 1_000;

    impl Desk {
        /// The person pressed a key at `START` and left.
        fn new() -> Self {
            Self {
                now: Cell::new(START),
                last: Cell::new(Some(START)),
                seen: Cell::new(Some(START)),
                unseen: UnseenInput::new(),
                marker: OwnMarker::new(),
            }
        }

        fn pass(&self, ms: u32) {
            self.now.set(self.now.get().wrapping_add(ms));
        }

        fn input(&self) {
            self.last.set(Some(self.now.get()));
        }

        /// The marker, for which `SendInput` takes `takes` ms.
        fn send(&self, takes: u32) {
            let posted = self.marker.send(self, &self.unseen, || {
                self.pass(takes);
                self.input();
                1
            });
            assert_eq!(posted, 1);
        }

        fn persons_idle(&self) -> Option<u32> {
            self.marker
                .persons_last(self.last_input(), self, &self.unseen)
                .map(|last| self.now().wrapping_sub(last))
        }
    }

    #[test]
    fn windows_watch_marker_is_not_the_person_in_the_same_action() {
        let desk = Desk::new();
        desk.pass(1_250);
        desk.send(0);
        assert_eq!(desk.persons_idle(), Some(0), "without its echo it may be");
        desk.marker.echoed();
        // The action asks a quarter of a second later.
        desk.pass(250);
        assert_eq!(desk.persons_idle(), Some(1_500));
        // The next action follows at once and sends a marker of its own.
        desk.send(16);
        desk.marker.echoed();
        desk.pass(250);
        assert_eq!(desk.persons_idle(), Some(1_766));
    }

    #[test]
    fn windows_input_around_the_watch_marker_ends_the_persons_idle_time() {
        type Act = fn(&Desk);
        let touch_after: Act = |desk| {
            desk.pass(40);
            desk.input();
        };
        let key_within_the_same_step: Act = |desk| desk.seen.set(Some(desk.now()));
        let touch_that_only_the_counter_shows: Act = |desk| {
            desk.pass(100);
            desk.input();
            desk.unseen.look(desk, || false);
            // Windows' time would fit the marker again.
            desk.last.set(Some(desk.now().wrapping_sub(100)));
        };
        let swallowed: Act = |desk| desk.unseen.note_swallowed();
        for (what, act) in [
            ("a touch after it", touch_after),
            ("a key in the same clock step", key_within_the_same_step),
            ("a counted touch", touch_that_only_the_counter_shows),
            ("input a hook kept back", swallowed),
        ] {
            let desk = Desk::new();
            desk.pass(1_250);
            desk.send(0);
            desk.marker.echoed();
            assert_eq!(desk.persons_idle(), Some(1_250));
            act(&desk);
            let last = desk.last.get().unwrap();
            assert_eq!(
                desk.persons_idle(),
                Some(desk.now().wrapping_sub(last)),
                "{what}"
            );
        }
    }

    #[test]
    fn windows_slow_failed_or_unreadable_marker_leaves_windows_own_time() {
        let desk = Desk::new();
        desk.pass(1_250);
        desk.send(17);
        desk.marker.echoed();
        assert_eq!(desk.persons_idle(), Some(0), "longer than one clock step");

        let desk = Desk::new();
        desk.pass(1_250);
        assert_eq!(desk.marker.send(&desk, &desk.unseen, || 0), 0);
        desk.marker.echoed();
        desk.input();
        assert_eq!(desk.persons_idle(), Some(0), "nothing was sent");

        let desk = Desk::new();
        desk.pass(1_250);
        desk.last.set(None);
        desk.send(0);
        desk.marker.echoed();
        assert_eq!(desk.persons_idle(), Some(0), "no time before the marker");
        desk.last.set(None);
        assert_eq!(desk.persons_idle(), None, "no time after it");
    }
}
