//! Which window-server window an accessibility element sits in.
//!
//! macOS has no public call that answers this. The private
//! `_AXUIElementGetWindow` of the accessibility framework answers it with the
//! window's `CGWindowID`, the same number the window-server list and screen
//! capture name a window by. It is not in the public SDK headers, so it is
//! looked up at run time. When it is missing, fails, or reports no window, the
//! window is unknown: nothing here guesses one, because a caller uses the
//! answer to decide whether an action lands in the window a person or agent
//! was shown.

use std::time::Duration;

use crate::ax_budget::MINIMUM_MESSAGING_TIMEOUT;

/// The window number `call` reports, or `None` unless the operation was
/// found, returned success, and named a real window.
///
/// `call` returns the accessibility error code and the window number the
/// operation wrote. Zero is `kCGNullWindowID`, which names no window, so it
/// is treated like a failure.
pub(crate) fn window_number_from<T>(
    resolve: impl FnOnce() -> Option<T>,
    call: impl FnOnce(T) -> (i32, u32),
) -> Option<u32> {
    let operation = resolve()?;
    match call(operation) {
        (0, number) if number != 0 => Some(number),
        _ => None,
    }
}

/// Read a window root with a fresh timeout for each message. `outer_timeout`
/// leaves the nested budget before measuring the timeout to restore.
pub(crate) fn window_root_number_with_budget(
    mut remaining: impl FnMut() -> Option<Duration>,
    mut set_timeout: impl FnMut(Duration) -> bool,
    is_window: impl FnOnce() -> bool,
    number: impl FnOnce() -> Option<u32>,
    outer_timeout: impl FnOnce() -> Duration,
) -> Option<u32> {
    let mut arm_step = || {
        remaining()
            .is_some_and(|left| !left.is_zero() && set_timeout(left.max(MINIMUM_MESSAGING_TIMEOUT)))
    };
    if !arm_step() {
        return None;
    }
    let result = if is_window() && arm_step() {
        number()
    } else {
        None
    };
    if set_timeout(outer_timeout()) {
        result
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_missing_operation_names_no_window() {
        assert_eq!(
            window_number_from(|| None::<()>, |_| panic!("a missing operation was called")),
            None
        );
    }

    #[test]
    fn a_failed_call_names_no_window_even_when_it_wrote_one() {
        // kAXErrorIllegalArgument, with a stale number left in the output.
        assert_eq!(window_number_from(|| Some(()), |_| (-25_201, 77)), None);
    }

    #[test]
    fn a_null_window_id_names_no_window() {
        assert_eq!(window_number_from(|| Some(()), |_| (0, 0)), None);
    }

    #[test]
    fn a_successful_call_names_its_window() {
        assert_eq!(window_number_from(|| Some(()), |_| (0, 77)), Some(77));
    }

    #[test]
    fn bounded_root_number_refreshes_each_step_and_restores_the_outer_timeout() {
        let ms = Duration::from_millis;
        let time_left = Cell::new(ms(200));
        let nested = Cell::new(true);
        let mut timeouts = Vec::new();
        let result = window_root_number_with_budget(
            || Some(time_left.get()),
            |timeout| {
                timeouts.push((nested.get(), timeout));
                true
            },
            || {
                time_left.set(ms(4));
                true
            },
            || Some(77),
            || {
                nested.set(false);
                ms(804)
            },
        );
        assert_eq!(result, Some(77));
        assert_eq!(timeouts, [(true, ms(200)), (true, ms(4)), (false, ms(804))]);
    }

    #[test]
    fn bounded_root_number_stops_when_the_role_consumes_the_budget() {
        let time_left = Cell::new(Duration::from_millis(200));
        let outer = Duration::from_millis(800);
        let mut timeouts = Vec::new();
        assert_eq!(
            window_root_number_with_budget(
                || Some(time_left.get()),
                |timeout| {
                    timeouts.push(timeout);
                    true
                },
                || {
                    time_left.set(Duration::ZERO);
                    true
                },
                || panic!("a number message started after expiry"),
                || outer,
            ),
            None,
        );
        assert_eq!(timeouts, [Duration::from_millis(200), outer]);
    }

    #[test]
    fn bounded_root_number_stops_when_the_initial_timeout_setter_fails() {
        let mut setters = 0;
        assert_eq!(
            window_root_number_with_budget(
                || Some(Duration::from_micros(100)),
                |timeout| {
                    assert_eq!(timeout, Duration::from_millis(1));
                    setters += 1;
                    false
                },
                || panic!("role was read without a checked timeout"),
                || panic!("a number message started without a checked timeout"),
                || panic!("there was no timeout change to restore"),
            ),
            None,
        );
        assert_eq!(setters, 1);
    }

    #[test]
    fn bounded_root_number_does_not_follow_a_non_window_role() {
        let mut timeouts = Vec::new();
        let inner = Duration::from_millis(100);
        let outer = Duration::from_secs(2);
        assert_eq!(
            window_root_number_with_budget(
                || Some(inner),
                |timeout| {
                    timeouts.push(timeout);
                    true
                },
                || false,
                || panic!("a non-window root must not query a window number"),
                || outer,
            ),
            None,
        );
        assert_eq!(timeouts, [inner, outer]);
    }

    #[test]
    fn bounded_root_number_discards_a_successful_read_if_the_timeout_restore_fails() {
        let inner = Duration::from_millis(100);
        let outer = Duration::from_secs(2);
        let number_read = Cell::new(false);
        let mut timeouts = Vec::new();
        assert_eq!(
            window_root_number_with_budget(
                || Some(inner),
                |timeout| {
                    timeouts.push(timeout);
                    timeout != outer
                },
                || true,
                || {
                    number_read.set(true);
                    Some(77)
                },
                || outer,
            ),
            None,
        );
        assert!(number_read.get());
        assert_eq!(timeouts, [inner, inner, outer]);
    }
}
