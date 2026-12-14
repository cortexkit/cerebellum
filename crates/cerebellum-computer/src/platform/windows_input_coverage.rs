//! Coverage of the Windows person-input stream between successful markers.

use std::time::Instant;

#[derive(Default)]
pub(super) struct Coverage(Option<(u64, Instant)>);

impl Coverage {
    pub(super) fn read(
        &mut self,
        generation: u64,
        echo: Option<Instant>,
        last: Option<Instant>,
    ) -> Option<(Instant, Option<Instant>)> {
        self.0 = echo.map(|echo| match self.0 {
            Some((prior, start)) if prior == generation => (prior, start),
            _ => (generation, echo),
        });
        self.0.map(|(_, start)| (start, last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn windows_coverage_after_missed_heartbeat_starts_at_next_good_echo_not_last_input() {
        let first = Instant::now();
        let input = first + Duration::from_millis(5);
        let missed = first + Duration::from_millis(10);
        let recovered = first + Duration::from_millis(15);
        let mut coverage = Coverage::default();
        assert_eq!(coverage.read(0, Some(first), None), Some((first, None)));
        assert_eq!(coverage.read(0, None, Some(input)), None);
        let reading = coverage.read(0, Some(recovered), Some(input));
        assert_eq!(reading, Some((recovered, Some(input))));
        assert!(reading.unwrap().0 > missed);
    }

    #[test]
    fn windows_coverage_continues_until_either_desktop_or_session_signal_changes_generation() {
        let first = Instant::now();
        let second = first + Duration::from_millis(5);
        let switched = first + Duration::from_millis(10);
        let mut coverage = Coverage::default();
        assert_eq!(coverage.read(0, Some(first), None), Some((first, None)));
        assert_eq!(coverage.read(0, Some(second), None), Some((first, None)));
        assert_eq!(
            coverage.read(1, Some(switched), None),
            Some((switched, None))
        );
    }
}
