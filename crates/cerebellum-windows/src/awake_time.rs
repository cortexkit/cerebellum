//! How long Windows has been awake since it started.

use std::time::Duration;
use windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;

/// The time since the start of Windows without the time in which the computer
/// slept or hibernated, in steps of up to 16 milliseconds. Zero if it can't be
/// read, which Windows documents only for a missing place for the answer.
pub fn unbiased_interrupt_time() -> Duration {
    let mut hundreds_of_nanoseconds = 0;
    // SAFETY: The argument is a live u64 that the call writes to and doesn't keep.
    if unsafe { QueryUnbiasedInterruptTime(&mut hundreds_of_nanoseconds) } == 0 {
        return Duration::ZERO;
    }
    Duration::from_micros(hundreds_of_nanoseconds / 10)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;

    #[test]
    fn it_advances_and_is_never_more_than_the_time_with_sleep() {
        let first = unbiased_interrupt_time();
        std::thread::sleep(Duration::from_millis(60));
        let second = unbiased_interrupt_time();
        assert!(
            second >= first + Duration::from_millis(40),
            "{first:?} {second:?}"
        );
        // SAFETY: GetTickCount64 takes no arguments and cannot fail.
        let with_sleep = Duration::from_millis(unsafe { GetTickCount64() });
        assert!(second <= with_sleep + Duration::from_secs(1));
    }
}
