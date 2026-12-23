//! The rules of `--front-by-keys` that need no Windows: which keys and which
//! foreground windows count as a person's, or a remote keyboard's, choice of
//! the fixture.
//!
//! Windows doesn't let a background program take the foreground. A virtual
//! machine's host can press real keys but not always click, so it brings the
//! fixture to the front with Alt+Tab. The probe itself only watches.

use std::{collections::BTreeSet, time::Duration};

/// How long the fixture must have been in front, and the keyboard at rest.
/// While Alt is still down, the next Tab can choose another window.
const SETTLED: Duration = Duration::from_millis(300);
/// How long after the last key the fixture may take to come to the front, on
/// a slow computer. A window that comes later wasn't chosen by that key.
const LATEST_ARRIVAL: Duration = Duration::from_secs(5);

/// A window and the process that owns it.
pub(super) type WindowOwner = (u32, u32);

/// One key event, as the low-level keyboard hook reports it.
#[derive(Clone, Copy)]
pub(super) struct Key {
    pub(super) code: u32,
    pub(super) up: bool,
    /// Windows marks the keys that a program sent instead of a keyboard.
    pub(super) injected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Waiting,
    /// The keys brought another window to the front. Reported once for each
    /// series of keys.
    Elsewhere,
    InFront,
}

/// One wait for a key press that brings one of the `fixtures` to the front.
/// All times count from the start of the wait.
pub(super) struct KeyWait {
    fixtures: Vec<WindowOwner>,
    held: BTreeSet<u32>,
    last_key: Option<Duration>,
    front_since: Option<(WindowOwner, Duration)>,
    judged: bool,
}

impl KeyWait {
    pub(super) fn new(fixtures: &[WindowOwner]) -> Self {
        Self {
            fixtures: fixtures.to_vec(),
            held: BTreeSet::new(),
            last_key: None,
            front_since: None,
            judged: true,
        }
    }

    pub(super) fn key(&mut self, at: Duration, key: Key) {
        if key.injected {
            return;
        }
        if key.up {
            // The release of a key that was already down when the wait began
            // isn't a press.
            if !self.held.remove(&key.code) {
                return;
            }
        } else {
            self.held.insert(key.code);
        }
        self.last_key = Some(at);
        self.judged = false;
    }

    pub(super) fn observe(&mut self, at: Duration, front: Option<WindowOwner>) -> Seen {
        let fixture = front.filter(|window| self.fixtures.contains(window));
        if self.front_since.map(|(window, _)| window) != fixture {
            self.front_since = fixture.map(|window| (window, at));
        }
        let Some(last_key) = self.last_key.filter(|_| self.held.is_empty()) else {
            return Seen::Waiting;
        };
        if at.saturating_sub(last_key) < SETTLED {
            return Seen::Waiting;
        }
        match self.front_since {
            Some((_, since)) if since.saturating_sub(last_key) <= LATEST_ARRIVAL => {
                if at.saturating_sub(since) >= SETTLED {
                    Seen::InFront
                } else {
                    Seen::Waiting
                }
            }
            _ if self.judged => Seen::Waiting,
            _ => {
                self.judged = true;
                Seen::Elsewhere
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: WindowOwner = (10, 100);
    const COVER: WindowOwner = (20, 200);
    const OTHER: Option<WindowOwner> = Some((30, 300));
    const ALT: u32 = 0xa4;
    const TAB: u32 = 0x09;

    fn ms(at: u64) -> Duration {
        Duration::from_millis(at)
    }

    fn press(wait: &mut KeyWait, at: u64, code: u32, up: bool) {
        let injected = false;
        wait.key(ms(at), Key { code, up, injected });
    }

    fn alt_tab(wait: &mut KeyWait, at: u64) {
        press(wait, at, ALT, false);
        press(wait, at, TAB, false);
        press(wait, at, TAB, true);
        press(wait, at, ALT, true);
    }

    #[test]
    fn windows_desk_keys_bring_the_fixture_or_its_cover_to_the_front() {
        for fixture in [FIXTURE, COVER] {
            let mut wait = KeyWait::new(&[FIXTURE, COVER]);
            assert_eq!(wait.observe(ms(0), OTHER), Seen::Waiting);
            alt_tab(&mut wait, 1_000);
            // Windows can take a while to show the chosen window.
            assert_eq!(wait.observe(ms(1_100), OTHER), Seen::Waiting);
            assert_eq!(wait.observe(ms(1_200), Some(fixture)), Seen::Waiting);
            assert_eq!(wait.observe(ms(1_499), Some(fixture)), Seen::Waiting);
            assert_eq!(wait.observe(ms(1_500), Some(fixture)), Seen::InFront);
        }
    }

    #[test]
    fn windows_desk_keys_that_a_program_sent_never_count() {
        let mut wait = KeyWait::new(&[FIXTURE]);
        for up in [false, true] {
            for code in [ALT, TAB] {
                let injected = true;
                wait.key(ms(1_000), Key { code, up, injected });
            }
        }
        for at in (1_000..90_000).step_by(500) {
            assert_eq!(wait.observe(ms(at), Some(FIXTURE)), Seen::Waiting);
        }
    }

    #[test]
    fn windows_desk_fixture_in_front_without_a_key_keeps_waiting() {
        let mut wait = KeyWait::new(&[FIXTURE]);
        assert_eq!(wait.observe(ms(0), Some(FIXTURE)), Seen::Waiting);
        assert_eq!(wait.observe(ms(60_000), Some(FIXTURE)), Seen::Waiting);
        // Releasing a key that was held since before the wait isn't a press.
        press(&mut wait, 60_000, ALT, true);
        assert_eq!(wait.observe(ms(61_000), Some(FIXTURE)), Seen::Waiting);
    }

    #[test]
    fn windows_desk_fixture_that_comes_forward_by_itself_long_after_a_key_is_refused() {
        let mut wait = KeyWait::new(&[FIXTURE]);
        alt_tab(&mut wait, 1_000);
        assert_eq!(wait.observe(ms(1_400), OTHER), Seen::Elsewhere);
        assert_eq!(wait.observe(ms(7_000), Some(FIXTURE)), Seen::Waiting);
        assert_eq!(wait.observe(ms(80_000), Some(FIXTURE)), Seen::Waiting);
    }

    #[test]
    fn windows_desk_held_alt_can_still_choose_another_window() {
        let mut wait = KeyWait::new(&[FIXTURE]);
        assert_eq!(wait.observe(ms(0), Some(FIXTURE)), Seen::Waiting);
        press(&mut wait, 1_000, ALT, false);
        press(&mut wait, 1_000, TAB, false);
        press(&mut wait, 1_050, TAB, true);
        assert_eq!(wait.observe(ms(3_000), Some(FIXTURE)), Seen::Waiting);
        press(&mut wait, 3_100, ALT, true);
        assert_eq!(wait.observe(ms(3_500), OTHER), Seen::Elsewhere);
    }

    #[test]
    fn windows_desk_each_series_of_keys_reports_a_wrong_window_once() {
        let mut wait = KeyWait::new(&[FIXTURE]);
        for start in [1_000, 2_000] {
            alt_tab(&mut wait, start);
            assert_eq!(wait.observe(ms(start + 100), OTHER), Seen::Waiting);
            assert_eq!(wait.observe(ms(start + 400), OTHER), Seen::Elsewhere);
            assert_eq!(wait.observe(ms(start + 500), OTHER), Seen::Waiting);
        }
        // Another process can own a window with the fixture's number later.
        alt_tab(&mut wait, 3_000);
        let reused = Some((FIXTURE.0, 999));
        assert_eq!(wait.observe(ms(3_400), reused), Seen::Elsewhere);
    }
}
