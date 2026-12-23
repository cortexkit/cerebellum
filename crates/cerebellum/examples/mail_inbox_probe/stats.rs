//! Summaries of measured times and the line that says what they decide.

use std::time::Duration;

/// Below this, reading the newest 100 mails is fast enough to build on.
const GOOD: Duration = Duration::from_secs(1);
/// Above this, the watching reads new mail in another way.
const TOO_SLOW: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// The first run, when Mail may still have to load what later runs reuse.
    pub first: Duration,
    pub median: Duration,
    /// The time that at least 95 of 100 runs stay within (nearest rank).
    pub p95: Duration,
    pub worst: Duration,
}

pub fn summarize(times: &[Duration]) -> Option<Summary> {
    let first = *times.first()?;
    let mut sorted = times.to_vec();
    sorted.sort_unstable();
    let middle = sorted.len() / 2;
    let median = if sorted.len() % 2 == 1 {
        sorted[middle]
    } else {
        (sorted[middle - 1] + sorted[middle]) / 2
    };
    Some(Summary {
        first,
        median,
        p95: sorted[(sorted.len() * 95).div_ceil(100) - 1],
        worst: sorted[sorted.len() - 1],
    })
}

pub fn header() -> String {
    format!(
        "{:<58} {:>4} {:>10} {:>10} {:>10} {:>10} {:>10}  note",
        "milliseconds", "runs", "first", "median", "95%", "worst", "bytes"
    )
}

pub fn row(name: &str, times: &[Duration], bytes: usize, note: &str) -> String {
    let runs = times.len();
    let Some(summary) = summarize(times) else {
        return format!("{name:<58} {runs:>4} no run finished  {note}");
    };
    let ms = |time: Duration| format!("{:.1}", time.as_secs_f64() * 1000.0);
    format!(
        "{name:<58} {runs:>4} {:>10} {:>10} {:>10} {:>10} {bytes:>10}  {note}",
        ms(summary.first),
        ms(summary.median),
        ms(summary.p95),
        ms(summary.worst),
    )
}

/// Apply the agreed limits to the 95th percentile. `complete` is false when a
/// run failed, hit its deadline or returned something unusable.
pub fn decision(times: &[Duration], complete: bool) -> &'static str {
    match summarize(times) {
        Some(summary) if summary.p95 > TOO_SLOW => "too slow, use another way",
        Some(summary) if complete && summary.p95 < GOOD => "good",
        Some(_) if complete => "between the limits, a person decides",
        _ => "not usable, a run failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(values: &[u64]) -> Vec<Duration> {
        values.iter().copied().map(Duration::from_millis).collect()
    }

    #[test]
    fn thirty_runs_give_the_29th_as_95_percent() {
        let mut times: Vec<u64> = (1..=30).collect();
        times.swap(0, 29);
        let summary = summarize(&ms(&times)).unwrap();
        assert_eq!(summary.first, Duration::from_millis(30));
        assert_eq!(summary.median, Duration::from_micros(15_500));
        assert_eq!(summary.p95, Duration::from_millis(29));
        assert_eq!(summary.worst, Duration::from_millis(30));
        let one = summarize(&ms(&[4])).unwrap();
        assert_eq!((one.median, one.p95), (one.first, one.first));
        assert_eq!(summarize(&[]), None);
    }

    #[test]
    fn the_decision_follows_the_limits_and_needs_complete_runs() {
        assert_eq!(decision(&ms(&[999; 30]), true), "good");
        assert_eq!(
            decision(&ms(&[1000; 30]), true),
            "between the limits, a person decides"
        );
        assert_eq!(
            decision(&ms(&[3001; 30]), true),
            "too slow, use another way"
        );
        assert_eq!(decision(&ms(&[10; 30]), false), "not usable, a run failed");
        assert_eq!(
            decision(&ms(&[10_000; 3]), false),
            "too slow, use another way"
        );
        assert_eq!(decision(&[], true), "not usable, a run failed");
    }

    #[test]
    fn a_row_lines_up_with_the_header() {
        let row = row("inbox count", &ms(&[1, 2, 3]), 42, "ok");
        let name_and_runs = |line: &str| line[..63].to_owned();
        assert!(name_and_runs(&header()).ends_with("runs"));
        assert!(name_and_runs(&row).ends_with("   3"));
        assert!(row.contains("2.0") && row.ends_with("42  ok"));
    }
}
