//! A pointer release whose raw echo comes late.
//!
//! When a window manager's synchronous button grab still freezes the
//! pointer as our release is posted, the server queues the release behind
//! the frozen device, and the drain right after the post has no raw echo.
//! The echo can still come once the window manager lets the device go.
//! This keeps draining the same XI2 raw stream for a short time, so a late
//! but exact echo does not cost the seat its observer.
//!
//! The call's reply does not change: the release catcher and the RECORD
//! recipient evidence were taken before the late echo and cannot say where
//! the release went, so the release stays unverified. Only the seat's
//! survival changes.
//!
//! It keeps the purpose of the single-drain rule: never trust an observer
//! whose stream may have lost events. Events queued behind the freeze,
//! including a person's real input, arrive in order after the thaw. So the
//! late echo must be the first raw event of any kind, nothing may follow it
//! in the same drain, and no keyboard or device change may come with it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cerebellum_linux::x11::{self, InputDevices, InputReading, RawInput};

use super::{Echo, Observation, ObservationFailure, Observer, Seat};

/// The longest the stream is drained for a late release echo. The posting
/// cutoff ends it sooner when it comes first.
pub(super) const LATE_RELEASE_DRAIN: Duration = Duration::from_millis(100);

/// Pause between drains, so the extended drain does not spin on the wire.
const POLL: Duration = Duration::from_millis(2);

static SEATS_KEPT: AtomicU64 = AtomicU64::new(0);

/// How many times a late but exact pointer release echo kept a seat's
/// observer live since this process started. Only a count: nothing about
/// the call, the window or the button is kept, and nothing is logged.
pub fn late_release_seats_kept() -> u64 {
    SEATS_KEPT.load(Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    static LAST_BUTTON_READ: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static NEXT_BUTTON_MASK: std::cell::Cell<Option<Vec<u32>>> = const { std::cell::Cell::new(None) };
}

/// Override the next mask query on this thread after a raw button-up event
/// missed the first drain. Cleanup still reads the actual X server state.
#[cfg(test)]
pub(crate) fn override_next_late_release_button_mask(mask: Vec<u32>) {
    assert!(NEXT_BUTTON_MASK.replace(Some(mask)).is_none());
}

/// Whether the last button-mask query after a late echo on this thread
/// showed the released button up; `None` before any such query.
#[cfg(test)]
pub(crate) fn take_last_button_read() -> Option<bool> {
    LAST_BUTTON_READ.take()
}

impl Seat {
    /// The drain after a pointer release. Like `consume_observation`, except
    /// that a drain without the echo, and without anything else that breaks
    /// the observer's checks, is followed by more drains until `late_end`.
    pub(super) fn consume_release_observation(
        &self,
        observer: &mut Observer,
        echo: Echo,
        late_end: Instant,
    ) -> Result<Observation, ObservationFailure> {
        if !self.is_live() {
            return Err(ObservationFailure::Unavailable);
        }
        let devices = observer.devices;
        let first = match self.connection.drain_input_with_deadline() {
            Ok(readings)
                if !holds_echo(&readings, devices.pointer, echo.raw)
                    && scan_late(&readings, devices.pointer, None, &mut false) =>
            {
                readings
            }
            drained => return self.settle_observation(observer, drained, Some(echo), None),
        };
        let Some(late) = self.drain_late_release(devices, echo.raw, late_end) else {
            // As before: a release whose echo is missing retires the seat.
            return self.settle_observation(observer, Ok(first), Some(echo), None);
        };
        let mut readings = first;
        readings.extend(late);
        self.settle_observation(observer, Ok(readings), Some(echo), None)?;
        SEATS_KEPT.fetch_add(1, Ordering::Relaxed);
        Err(ObservationFailure::LateRelease)
    }

    /// Drain until exactly the expected up arrives, then confirm with a
    /// button-mask query that the button is up. `None` when the echo did not
    /// come in time, anything else came first or with it, a drain failed,
    /// or the mask still shows the button down.
    fn drain_late_release(
        &self,
        devices: InputDevices,
        up: RawInput,
        late_end: Instant,
    ) -> Option<Vec<InputReading>> {
        let RawInput::Button(button, false) = up else {
            return None;
        };
        // No server grab and no request other than the drain's own round
        // trip; the window manager stays free to let the device go.
        let _bound = x11::bracket_scope(late_end);
        let mut late = Vec::new();
        let mut seen = false;
        while !seen {
            let left = late_end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            std::thread::sleep(POLL.min(left));
            let readings = self.connection.drain_input_with_deadline().ok()?;
            if !scan_late(&readings, devices.pointer, Some(up), &mut seen) {
                return None;
            }
            late.extend(readings);
        }
        // The echo says the server processed the up. Read the button state
        // as well: if the button still shows down, the stream and the
        // device disagree, and the observer is not trusted.
        let mask = self
            .connection
            .pointer_buttons(devices.pointer_master)
            .ok()?;
        #[cfg(test)]
        let mask = NEXT_BUTTON_MASK.take().unwrap_or(mask);
        let released = button_released(&mask, button);
        #[cfg(test)]
        LAST_BUTTON_READ.set(Some(released));
        released.then_some(late)
    }
}

fn holds_echo(readings: &[InputReading], pointer: u16, raw: RawInput) -> bool {
    readings
        .iter()
        .any(|reading| matches!(*reading, InputReading::Raw(source, input, _) if source == pointer && input == raw))
}

/// Check readings of the extended drain, in order. `up` is the one raw
/// event allowed, once, from the XTEST pointer; with `None`, no raw event
/// is allowed at all. Any other raw event (a person's input, another XTEST
/// event, a second up), or a keyboard or device change, fails the check.
/// Hierarchy changes already fail the drain itself.
fn scan_late(
    readings: &[InputReading],
    pointer: u16,
    up: Option<RawInput>,
    seen: &mut bool,
) -> bool {
    for reading in readings {
        match *reading {
            InputReading::Raw(source, input, _)
                if !*seen && source == pointer && Some(input) == up =>
            {
                *seen = true;
            }
            InputReading::Raw(..)
            | InputReading::NewKeyboard { .. }
            | InputReading::KeymapChanged => return false,
            _ => {}
        }
    }
    true
}

fn button_released(mask: &[u32], button: u32) -> bool {
    let index = (button / 32) as usize;
    let bit = 1_u32 << (button % 32);
    mask.get(index).is_some_and(|word| word & bit == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const XTEST: u16 = 7;
    const PHYSICAL: u16 = 9;
    const UP: RawInput = RawInput::Button(1, false);

    fn scan(readings: &[InputReading]) -> (bool, bool) {
        let mut seen = false;
        let passed = scan_late(readings, XTEST, Some(UP), &mut seen);
        (passed, seen)
    }

    #[test]
    fn exact_late_up_after_focus_noise_passes() {
        let readings = [
            InputReading::Focus {
                window: 5,
                entered: true,
                direct: true,
                sequence: 3,
            },
            InputReading::Raw(XTEST, UP, 10),
            InputReading::Group(0),
        ];
        assert_eq!(scan(&readings), (true, true));
    }

    #[test]
    fn foreign_raw_event_before_the_up_fails() {
        let person = InputReading::Raw(PHYSICAL, RawInput::Motion(1, 0), 9);
        assert!(!scan(&[person, InputReading::Raw(XTEST, UP, 10)]).0);
        // The same physical device sending the same button is still a person.
        assert!(!scan(&[InputReading::Raw(PHYSICAL, UP, 10)]).0);
    }

    #[test]
    fn other_xtest_event_or_second_up_fails() {
        let motion = InputReading::Raw(XTEST, RawInput::Motion(2, 2), 9);
        assert!(!scan(&[motion]).0);
        let up = InputReading::Raw(XTEST, UP, 10);
        assert!(!scan(&[up, up]).0);
        let mut seen = false;
        assert!(scan_late(&[up], XTEST, Some(UP), &mut seen));
        assert!(!scan_late(&[up], XTEST, Some(UP), &mut seen));
    }

    #[test]
    fn keyboard_or_device_change_fails() {
        let change = InputReading::NewKeyboard {
            sequence: 4,
            destination: 3,
        };
        assert!(!scan(&[change, InputReading::Raw(XTEST, UP, 10)]).0);
        assert!(!scan(&[InputReading::KeymapChanged]).0);
    }

    #[test]
    fn first_drain_allows_no_raw_event_at_all() {
        let up = InputReading::Raw(XTEST, UP, 10);
        assert!(!scan_late(&[up], XTEST, None, &mut false));
        assert!(scan_late(
            &[InputReading::Destroyed(4)],
            XTEST,
            None,
            &mut false
        ));
    }

    #[test]
    fn button_mask_must_show_the_button_up() {
        assert!(button_released(&[0], 1));
        assert!(!button_released(&[1 << 1], 1));
        assert!(button_released(&[1 << 2], 1));
        assert!(!button_released(&[], 1));
    }
}
