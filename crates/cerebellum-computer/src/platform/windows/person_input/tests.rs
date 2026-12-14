use super::*;

#[test]
fn raw_input_watch_counts_unattributed_input_and_requires_the_pending_marker() {
    let stream = Stream::new();
    let first = stream.origin + Duration::from_millis(1);
    let second = stream.origin + Duration::from_millis(2);
    let input = |extra, received, mouse, marker_release| RawInputReading {
        extra,
        received,
        mouse,
        marker_release,
        probe_key_down: false,
    };
    with_test_marker(|marker| {
        stream.observe_input(input(0, first, false, true));
        assert_eq!(stream.last_input(), Some(first));
        assert_eq!(stream.echoed_at(marker as u32, second), None);
        stream.observe_input(input(stream.private, second, true, false));
        assert_eq!(stream.last_input(), Some(first));
        stream.observe_input(input(marker as u32, second, false, true));
        assert_eq!(stream.echoed_at(marker as u32, second), Some(second));
        assert_eq!(stream.last_input(), Some(first));
    });
    stream.observe(RawInputSignal::DesktopSwitch);
    assert_eq!(stream.generation.load(Acquire), 1);
    stream.observe(RawInputSignal::SessionChange(7));
    assert_eq!(stream.generation.load(Acquire), 2);
    let before_gap = stream.coverage_generation();
    note_swallowed_foreign_input();
    assert!(stream.coverage_generation() > before_gap);
    assert_eq!(stream.last_input(), Some(first));
}
