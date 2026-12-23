//! Which keys the input hook has let down, and when Windows counts them as up.
//!
//! A key that stays down belongs to the whole session: it turns the person's
//! next letters into shortcuts, whichever window they type into. The hook and
//! the release path take their decisions from here, so every host can test them.

use crate::dispatch::OBSERVED_DISPATCH_IDLE_MS;
use crate::platform::process_event::HeldStateDisposition;
use crate::platform::{BookedRelease, IdleReading};
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::time::Duration;

const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MBUTTONUP: u32 = 0x0208;
const WM_XBUTTONUP: u32 = 0x020C;

/// Whether a mouse message releases a button.
pub(super) fn is_button_release(message: u32) -> bool {
    matches!(
        message,
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP
    )
}

/// The virtual keys this process pressed through the hook and hasn't released.
/// The hook thread is the only writer, and a hook may never wait for a lock.
#[derive(Default)]
pub(super) struct HeldKeys([AtomicU64; 4]);

impl HeldKeys {
    fn slot(&self, key: u32) -> Option<(&AtomicU64, u64)> {
        let word = self.0.get(usize::try_from(key / 64).ok()?)?;
        Some((word, 1 << (key % 64)))
    }

    /// Whether the hook lets one of our own key events through.
    ///
    /// A press needs `may_press`: the addressed window in front, and nothing
    /// from the person. A release needs only a press that went through before
    /// it. The window that got the press can be gone by then, because Alt+F4
    /// closes it on F4's press, and a release alone types nothing in the
    /// window that comes next. An app has to be quick for that: in 120 shortcuts
    /// on an idle machine every release still found its window in front.
    pub(super) fn let_through(&self, key: u32, up: bool, may_press: bool) -> bool {
        let Some((word, bit)) = self.slot(key) else {
            return false;
        };
        if up {
            word.fetch_and(!bit, AcqRel) & bit != 0
        } else {
            if may_press {
                word.fetch_or(bit, AcqRel);
            }
            may_press
        }
    }

    pub(super) fn holds(&self, key: u8) -> bool {
        self.slot(u32::from(key))
            .is_some_and(|(word, bit)| word.load(Acquire) & bit != 0)
    }

    pub(super) fn any(&self) -> bool {
        self.0.iter().any(|word| word.load(Acquire) != 0)
    }
}

/// The session's keyboard as Windows counts it.
pub(super) trait SessionKeys {
    /// Whether `down` can be believed right now. Windows answers "up" for every
    /// key while another desktop has the input, as on the lock screen, or while
    /// a program with more rights is in front.
    fn readable(&self) -> bool;
    fn down(&self, key: u8) -> bool;
    /// Whether the person's own input shows that they are holding `key`.
    fn person_holds(&self, key: u8) -> bool;
    /// How long ago anyone last used the keyboard, the mouse or the screen.
    fn idle(&self) -> IdleReading;
    /// The number of the session's last unlock, or `None` if someone pressed a
    /// key since, or if that can't be told.
    fn unlock_without_press(&self) -> Option<u64>;
    /// Let some time pass. False once the time for this check is over.
    fn wait(&self) -> bool;
}

/// The last unlock after which a booked key was looked at.
pub(super) struct UnlockLooks(AtomicU64);

impl UnlockLooks {
    pub(super) const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Whether this is the first look after `unlock`. Unlocks count from 1.
    fn first(&self, unlock: u64) -> bool {
        self.0.swap(unlock, AcqRel) != unlock
    }
}

/// Wait until Windows counts every key in `keys` as up, sending `release` for
/// each one that is down until a release of it is accepted. Returns how many
/// releases were accepted, or `None` if the keys could not be shown to be up.
pub(super) fn release_until_up(
    session: &impl SessionKeys,
    keys: &[u8],
    mut release: impl FnMut(u8) -> bool,
) -> Option<u64> {
    let mut released = Vec::new();
    loop {
        if session.readable() {
            let down: Vec<u8> = keys
                .iter()
                .copied()
                .filter(|key| session.down(*key))
                .collect();
            // The desktop can switch between the two calls above, and then
            // every key read as up.
            if session.readable() {
                if down.is_empty() {
                    return Some(released.len() as u64);
                }
                for key in down {
                    if !released.contains(&key) && release(key) {
                        released.push(key);
                    }
                }
            }
        }
        if !session.wait() {
            return None;
        }
    }
}

/// End the booking of `keys`, which an earlier batch may have left down.
///
/// Until the next batch nobody watches the keyboard, so by now the person may
/// be typing. A key that is up needs nothing. A key that they hold themselves
/// goes up when they let go of it, and releasing it under their hand would turn
/// their Ctrl+C into a typed `c`. Any other key is released once they have been
/// idle for as long as every key we press waits for.
///
/// The first look after an unlock doesn't wait. The person has just typed
/// their password or PIN, or none, so they can hardly be holding a shortcut's
/// key, and everything they type next would become a shortcut. Once they have
/// pressed a key on their desktop, the wait applies again.
pub(super) fn release_late(
    session: &impl SessionKeys,
    looks: &UnlockLooks,
    keys: &[u8],
    release: impl FnMut(u8) -> bool,
) -> BookedRelease {
    if !session.readable() {
        return BookedRelease::Unconfirmed;
    }
    let ours: Vec<u8> = keys
        .iter()
        .copied()
        .filter(|key| session.down(*key) && !session.person_holds(*key))
        .collect();
    // The desktop can switch in between, and then every key read as up.
    if !session.readable() {
        return BookedRelease::Unconfirmed;
    }
    if ours.is_empty() {
        return BookedRelease::Ended;
    }
    // Read after the keys: a key pressed since then has ended the exception.
    let just_unlocked = session
        .unlock_without_press()
        .is_some_and(|unlock| looks.first(unlock));
    if !just_unlocked {
        match session.idle() {
            IdleReading::Milliseconds(idle) if idle >= OBSERVED_DISPATCH_IDLE_MS => {}
            IdleReading::Milliseconds(idle) => {
                return BookedRelease::PersonActive(Duration::from_millis(
                    OBSERVED_DISPATCH_IDLE_MS - idle,
                ));
            }
            IdleReading::Unreadable(_) => return BookedRelease::Unconfirmed,
        }
    }
    match release_until_up(session, &ours, release) {
        Some(_) => BookedRelease::Ended,
        None => BookedRelease::Unconfirmed,
    }
}

/// What a batch left held. `confirmed_up` runs only when nothing else already
/// says that a key may be down.
pub(super) fn held_after_batch(
    accepted: usize,
    fenced: bool,
    still_held: bool,
    releases_sent: usize,
    confirmed_up: impl FnOnce() -> bool,
) -> HeldStateDisposition {
    if accepted == 0 {
        HeldStateDisposition::NoneHeld
    } else if !fenced || still_held || !confirmed_up() {
        HeldStateDisposition::Unknown
    } else if releases_sent != 0 {
        HeldStateDisposition::Released {
            posts_returned: releases_sent as u64,
        }
    } else {
        HeldStateDisposition::NoneHeld
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const ALT: u8 = 0xA4;
    const F4: u8 = 0x73;

    #[test]
    fn windows_hook_lets_a_release_through_after_the_shortcut_closed_its_window() {
        let held = HeldKeys::default();
        assert!(held.let_through(u32::from(ALT), false, true));
        assert!(held.let_through(u32::from(F4), false, true));
        // F4's press closed the window, so nothing may be pressed any more.
        assert!(held.let_through(u32::from(F4), true, false));
        assert!(held.holds(ALT) && !held.holds(F4) && held.any());
        assert!(held.let_through(u32::from(ALT), true, false));
        assert!(!held.any());
    }

    #[test]
    fn windows_hook_swallows_the_release_of_a_press_it_swallowed() {
        let held = HeldKeys::default();
        assert!(!held.let_through(u32::from(F4), false, false));
        assert!(!held.any());
        assert!(!held.let_through(u32::from(F4), true, true));
        // No such virtual key exists.
        assert!(!held.let_through(256, false, true));
    }

    #[test]
    fn windows_every_mouse_button_release_is_recognized_and_nothing_else() {
        for up in [0x0202, 0x0205, 0x0208, 0x020C] {
            assert!(is_button_release(up));
        }
        // Move, the button presses, and both wheels.
        for other in [
            0x0200, 0x0201, 0x0204, 0x0207, 0x020B, 0x020A, 0x020E, 0x0203,
        ] {
            assert!(!is_button_release(other));
        }
    }

    /// A keyboard whose desktop is taken away for the first `away` readings.
    struct Keyboard {
        down: RefCell<Vec<u8>>,
        away: Cell<u32>,
        rounds: Cell<u32>,
        person: Vec<u8>,
        idle: IdleReading,
        unlock: Option<u64>,
        looks: UnlockLooks,
    }

    impl Keyboard {
        fn new(down: &[u8], away: u32) -> Self {
            Self {
                down: RefCell::new(down.to_vec()),
                away: Cell::new(away),
                rounds: Cell::new(5),
                person: Vec::new(),
                idle: IdleReading::Milliseconds(OBSERVED_DISPATCH_IDLE_MS),
                unlock: None,
                looks: UnlockLooks::new(),
            }
        }

        fn lift(&self, key: u8) {
            self.down.borrow_mut().retain(|down| *down != key);
        }
    }

    impl SessionKeys for Keyboard {
        fn readable(&self) -> bool {
            let away = self.away.get();
            self.away.set(away.saturating_sub(1));
            away == 0
        }
        fn down(&self, key: u8) -> bool {
            self.away.get() == 0 && self.down.borrow().contains(&key)
        }
        fn person_holds(&self, key: u8) -> bool {
            self.person.contains(&key)
        }
        fn idle(&self) -> IdleReading {
            self.idle
        }
        fn unlock_without_press(&self) -> Option<u64> {
            self.unlock
        }
        fn wait(&self) -> bool {
            self.rounds.set(self.rounds.get() - 1);
            self.rounds.get() != 0
        }
    }

    #[test]
    fn windows_release_is_sent_only_for_keys_that_are_down_and_then_checked() {
        let keyboard = Keyboard::new(&[ALT], 0);
        let mut sent = Vec::new();
        let released = release_until_up(&keyboard, &[ALT, F4], |key| {
            sent.push(key);
            keyboard.lift(key);
            true
        });
        assert_eq!((released, sent), (Some(1), vec![ALT]));
    }

    #[test]
    fn windows_accepted_release_that_changes_nothing_is_not_confirmed() {
        let keyboard = Keyboard::new(&[ALT], 0);
        let mut sent = 0;
        let released = release_until_up(&keyboard, &[ALT], |_| {
            sent += 1;
            true
        });
        assert_eq!((released, sent), (None, 1));
    }

    #[test]
    fn windows_refused_release_is_sent_again() {
        let keyboard = Keyboard::new(&[ALT], 0);
        let mut tries = 0;
        let released = release_until_up(&keyboard, &[ALT], |key| {
            tries += 1;
            if tries == 2 {
                keyboard.lift(key);
            }
            tries == 2
        });
        assert_eq!((released, tries), (Some(1), 2));
    }

    #[test]
    fn windows_lock_screen_never_confirms_a_key_as_up() {
        let locked = Keyboard::new(&[ALT], u32::MAX);
        assert_eq!(
            release_until_up(&locked, &[ALT], |_| panic!("sent to the lock screen")),
            None
        );
        // Unlocked again: the key is still down, so its release goes out now.
        let unlocked = Keyboard::new(&[ALT], 2);
        let released = release_until_up(&unlocked, &[ALT], |key| {
            unlocked.lift(key);
            true
        });
        assert_eq!(released, Some(1));
    }

    /// Try to end a booking of Alt+F4 and return the releases it sent.
    fn late(keyboard: &Keyboard) -> (BookedRelease, Vec<u8>) {
        let mut sent = Vec::new();
        let ended = release_late(keyboard, &keyboard.looks, &[ALT, F4], |key| {
            sent.push(key);
            keyboard.lift(key);
            true
        });
        (ended, sent)
    }

    #[test]
    fn windows_booked_key_is_released_once_the_person_is_idle() {
        assert_eq!(
            late(&Keyboard::new(&[ALT], 0)),
            (BookedRelease::Ended, vec![ALT])
        );
        let mut busy = Keyboard::new(&[ALT], 0);
        for (idle, wait) in [(0, 1_000), (999, 1)] {
            busy.idle = IdleReading::Milliseconds(idle);
            assert_eq!(
                late(&busy),
                (
                    BookedRelease::PersonActive(Duration::from_millis(wait)),
                    vec![]
                )
            );
        }
        // Not knowing how long they have been idle is no permission.
        busy.idle = IdleReading::Unreadable(crate::platform::IdleUnreadable::TableUnavailable);
        assert_eq!(late(&busy), (BookedRelease::Unconfirmed, vec![]));
    }

    #[test]
    fn windows_first_look_after_an_unlock_releases_the_key_without_a_wait() {
        let busy = IdleReading::Milliseconds(0);
        let wait = BookedRelease::PersonActive(Duration::from_millis(1_000));
        let mut keyboard = Keyboard::new(&[ALT], 0);
        keyboard.idle = busy;
        keyboard.unlock = Some(1);
        assert_eq!(late(&keyboard), (BookedRelease::Ended, vec![ALT]));
        // Only the first look: a key that is down again waits.
        keyboard.down.borrow_mut().push(ALT);
        assert_eq!(late(&keyboard), (wait, vec![]));
        // The next unlock has a first look of its own.
        keyboard.unlock = Some(2);
        assert_eq!(late(&keyboard), (BookedRelease::Ended, vec![ALT]));
        // Someone pressed a key since the unlock, or that can't be told.
        let mut keyboard = Keyboard::new(&[ALT], 0);
        keyboard.idle = busy;
        assert_eq!(late(&keyboard), (wait, vec![]));
        // The person holds the key: an unlock doesn't take it from them.
        keyboard.unlock = Some(1);
        keyboard.person = vec![ALT];
        assert_eq!(late(&keyboard), (BookedRelease::Ended, vec![]));
    }

    #[test]
    fn windows_look_at_the_lock_screen_is_not_the_first_look_after_the_unlock() {
        // The person's desktop isn't back yet at the first two looks.
        let mut keyboard = Keyboard::new(&[ALT], 2);
        keyboard.idle = IdleReading::Milliseconds(0);
        keyboard.unlock = Some(1);
        for _ in 0..2 {
            assert_eq!(late(&keyboard), (BookedRelease::Unconfirmed, vec![]));
        }
        assert_eq!(late(&keyboard), (BookedRelease::Ended, vec![ALT]));
    }

    #[test]
    fn windows_booking_of_a_key_that_is_up_ends_without_a_release() {
        let mut keyboard = Keyboard::new(&[], 0);
        // Nothing is sent, so nobody has to be idle for it.
        keyboard.idle = IdleReading::Milliseconds(0);
        assert_eq!(late(&keyboard), (BookedRelease::Ended, vec![]));
    }

    #[test]
    fn windows_booked_key_that_the_person_holds_is_left_to_them() {
        let mut keyboard = Keyboard::new(&[ALT], 0);
        keyboard.person = vec![ALT];
        assert_eq!(late(&keyboard), (BookedRelease::Ended, vec![]));
        // Another key of the same shortcut is still ours to release.
        let mut keyboard = Keyboard::new(&[ALT, F4], 0);
        keyboard.person = vec![ALT];
        assert_eq!(late(&keyboard), (BookedRelease::Ended, vec![F4]));
        assert_eq!(*keyboard.down.borrow(), [ALT]);
    }

    #[test]
    fn windows_booking_stays_open_while_the_screen_is_locked_or_the_key_stays_down() {
        assert_eq!(
            late(&Keyboard::new(&[ALT], u32::MAX)),
            (BookedRelease::Unconfirmed, vec![])
        );
        // The desktop goes away between asking for it and asking for the key.
        struct Switching(Cell<bool>);
        impl SessionKeys for Switching {
            fn readable(&self) -> bool {
                self.0.replace(false)
            }
            fn down(&self, _: u8) -> bool {
                false
            }
            fn person_holds(&self, _: u8) -> bool {
                false
            }
            fn idle(&self) -> IdleReading {
                IdleReading::Milliseconds(OBSERVED_DISPATCH_IDLE_MS)
            }
            fn unlock_without_press(&self) -> Option<u64> {
                Some(1)
            }
            fn wait(&self) -> bool {
                false
            }
        }
        assert_eq!(
            release_late(
                &Switching(Cell::new(true)),
                &UnlockLooks::new(),
                &[ALT],
                |_| true
            ),
            BookedRelease::Unconfirmed
        );
        // Windows takes the release, but another program keeps the key down.
        assert_eq!(
            release_late(
                &Keyboard::new(&[ALT], 0),
                &UnlockLooks::new(),
                &[ALT],
                |_| true
            ),
            BookedRelease::Unconfirmed
        );
    }

    #[test]
    fn windows_batch_counts_as_released_only_when_windows_confirms_it() {
        use HeldStateDisposition::*;
        let unasked = || panic!("an open question needs no reading");
        assert_eq!(held_after_batch(0, false, false, 0, unasked), NoneHeld);
        assert_eq!(held_after_batch(4, false, false, 0, unasked), Unknown);
        assert_eq!(held_after_batch(4, true, true, 0, unasked), Unknown);
        assert_eq!(held_after_batch(4, true, false, 0, || false), Unknown);
        assert_eq!(held_after_batch(4, true, false, 0, || true), NoneHeld);
        assert_eq!(
            held_after_batch(2, true, false, 1, || true),
            Released { posts_returned: 1 }
        );
    }
}
