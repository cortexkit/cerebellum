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

#[test]
fn raw_input_desktop_switch_alone_restarts_coverage_and_missed_echo_leaves_gap() {
    let stream = Stream::new();
    let at = |ms| stream.origin + Duration::from_millis(ms);
    let mut coverage = Coverage::default();
    // Isolate the Raw Input generation from the process-wide hook counter.
    // There are no session notifications, hooks, or posted heartbeats here.
    let mut sample =
        |echo| coverage.read(stream.generation.load(Acquire), echo, stream.last_input());

    assert_eq!(sample(Some(at(1))), Some((at(1), None)));
    assert_eq!(sample(Some(at(2))), Some((at(1), None)));

    stream.observe(RawInputSignal::DesktopSwitch);
    assert_eq!(sample(Some(at(3))), Some((at(3), None)));
    assert_eq!(sample(None), None);
    assert_eq!(sample(Some(at(5))), Some((at(5), None)));
}

#[test]
fn raw_input_alone_stops_a_foreground_action_at_person_change() {
    use crate::app_state::person::{person_change, PersonChange, Reading, SeenMarks};

    let stream = Stream::new();
    let at = |ms| stream.origin + Duration::from_millis(ms);
    let seen = SeenMarks {
        focused: Reading::Read(None),
        window: Reading::Read(None),
        windows: Reading::Read(Vec::new()),
        press_reply_windows: None,
        after_agent_input: false,
        at: at(2),
    };
    let now = SeenMarks {
        at: at(5),
        ..seen.clone()
    };
    let mut coverage = Coverage::default();
    let mut foreground_change = |echo| {
        let (start, last) = coverage
            .read(
                stream.generation.load(Acquire),
                Some(echo),
                stream.last_input(),
            )
            .expect("continuous Raw Input coverage");
        assert!(start <= seen.at);
        person_change(&seen, &now, true, last)
    };
    assert_eq!(foreground_change(at(1)), None);

    stream.observe(RawInputSignal::Input(RawInputReading {
        received: at(3),
        extra: 0,
        mouse: false,
        marker_release: false,
        probe_key_down: false,
    }));
    assert_eq!(foreground_change(at(4)), Some(PersonChange::InputSeen));
}
