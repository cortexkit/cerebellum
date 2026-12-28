use super::*;
use crate::platform::windows::held_keys::HeldKeys;
use crate::platform::windows::typed_text::{
    tests::{German, GERMAN, PLAIN},
    PIECE_MAX_UTF16,
};
use std::cell::{Cell, RefCell};

fn typing(text: &str) -> Plan {
    Plan::new(&SyntheticAction::type_text(text), false).unwrap()
}

#[test]
fn windows_line_break_is_confirmed_as_cr_or_crlf_and_then_expected_so() {
    let text = TextLength {
        body: 2,
        newline: true,
    };
    for width in [1, 2] {
        assert_eq!(matches_advance(12 + width, 10, text, None), Some(width));
        assert_eq!(
            matches_advance(12 + width, 10, text, Some(width)),
            Some(width)
        );
        assert_eq!(matches_advance(15 - width, 10, text, Some(width)), None);
        assert_eq!(matches_advance(12, 10, text, None), None);
    }
}

/// An app that shows its focus only on the third look after it came forward.
struct SlowApp {
    start: Instant,
    at: std::cell::Cell<u64>,
    shows_focus: bool,
    reads: std::cell::Cell<usize>,
}

impl SlowApp {
    fn come_forward(shows_focus: bool) -> Self {
        Self {
            start: Instant::now(),
            at: Default::default(),
            shows_focus,
            reads: Default::default(),
        }
    }

    /// How a piece finds the focus, and how long it waited for that.
    fn asked_by(&self, input: &mut Input) -> (Result<(), ProcessEventRefusal>, u64) {
        let found = input.find_focus(self, self.start + Duration::from_millis(400));
        (found.map_err(|failure| failure.refusal), self.at.get())
    }
}

impl FrontedApp for SlowApp {
    type Reading = InputFocus;

    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.at.get())
    }
    fn pause(&self) {
        self.at.set(self.at.get() + 1);
    }
    fn undisturbed(&self) -> Result<(), front_focus::Refusal> {
        Ok(())
    }
    fn focus_window(&self) -> Option<u32> {
        (self.shows_focus && self.at.get() >= 2).then_some(9)
    }
    fn read(&self) -> Result<(ElementHandle, InputFocus), &'static str> {
        self.reads.set(self.reads.get() + 1);
        let element = crate::app_state::source::RawElement::fixture(1, "AXTextField").handle;
        let caret = Some((0, 0));
        Ok((element.clone(), InputFocus { element, caret }))
    }
}

#[test]
fn windows_later_piece_waits_for_the_focus_of_an_app_that_comes_forward_again() {
    let mut input = Input::behind(typing(&"a".repeat(40)), None);
    assert_eq!(input.pieces(), 1, "a text has a first piece");
    let app = SlowApp::come_forward(true);
    assert_eq!(app.asked_by(&mut input), (Ok(()), 4));
    assert_eq!((app.reads.get(), input.sent().is_some()), (1, true));

    // The second piece: the app went back and comes forward once more.
    let app = SlowApp::come_forward(true);
    assert_eq!(app.asked_by(&mut input), (Ok(()), 4));
    assert_eq!(app.reads.get(), 0, "the field is chosen only once");
    let (found, _) = SlowApp::come_forward(false).asked_by(&mut input);
    assert_eq!(found, Err(failure("focus_unreadable").refusal));

    // An app that was in front stays there, so nothing cleared its focus.
    input.comes_forward = false;
    assert_eq!(
        SlowApp::come_forward(false).asked_by(&mut input),
        (Ok(()), 0)
    );
}

#[test]
fn each_key_of_an_action_has_one_release_with_the_code_windows_reports() {
    let chord = chord_events(
        SyntheticKey::KeypadEnter,
        SyntheticKeyModifiers {
            control: true,
            ..SyntheticKeyModifiers::NONE
        },
    )
    .unwrap();
    assert_eq!(
        key_releases(&chord),
        [(0x0D, vk(0x0D, true, true)), (0xA2, vk(0xA2, true, false))]
    );
    let typed = paired_releases(&SyntheticAction::type_text("ab\n")).unwrap();
    for release in [
        (b'A', vk(0x41, true, false)),
        (0x0D, vk(0x0D, true, false)),
        (VK_PACKET, RawInputPost::Unicode { unit: 0, up: true }),
    ] {
        assert!(typed.contains(&release), "{release:?}");
    }
    let keys: std::collections::BTreeSet<_> = typed.iter().map(|(key, _)| *key).collect();
    assert_eq!(keys.len(), typed.len(), "one release for each key");
}

#[test]
fn windows_asks_for_the_very_keys_that_the_shortcut_sends() {
    let asked = |key, control, option, shift| {
        let modifiers = SyntheticKeyModifiers {
            control,
            option,
            shift,
            ..SyntheticKeyModifiers::NONE
        };
        hot_key(&chord_events(key, modifiers).unwrap()).unwrap()
    };
    let expected = |key, control, alt, shift| HotKey {
        key,
        control,
        alt,
        shift,
    };
    for (control, option, shift) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
        (true, true, true),
    ] {
        assert_eq!(
            asked(SyntheticKey::F9, control, option, shift),
            expected(0x78, control, option, shift)
        );
        assert_eq!(
            asked(SyntheticKey::LeftArrow, control, option, shift),
            expected(0x25, control, option, shift)
        );
    }
    let packet = Stroke::Unit {
        unit: 97,
        up: false,
    };
    assert_eq!(hot_key(&[post_for(packet)]), None);
}

#[test]
fn windows_shortcut_leaves_the_app_exactly_while_a_program_has_it() {
    let ctrl_alt_shift = SyntheticKeyModifiers {
        control: true,
        option: true,
        shift: true,
        ..SyntheticKeyModifiers::NONE
    };
    let leaves = || chord_leaves_app(SyntheticKey::F19, ctrl_alt_shift);
    let held = cerebellum_windows::RegisteredHotKey::register(HotKey {
        key: 0x82,
        control: true,
        alt: true,
        shift: true,
    });
    const ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION: i32 = 1459;
    let held = match held {
        // A build machine without a desktop can't say who has a shortcut.
        Err(error) if error.raw_os_error() == Some(ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION) => {
            assert!(leaves(), "an unknown answer counts as taken");
            eprintln!("only the unknown answer was checked: no interactive window station here");
            return;
        }
        held => held.unwrap(),
    };
    assert!(leaves());
    held.release().unwrap();
    assert!(!leaves());
}

#[test]
fn a_release_is_refused_for_an_action_without_keys() {
    assert_eq!(
        release_held(&SyntheticAction::ClickPointer {
            point: crate::platform::SyntheticPoint { x: 1.0, y: 1.0 },
        }),
        Err(DriverError::Unsupported("paired release of held input"))
    );
    assert_eq!(
        release_booked(&SyntheticAction::ClickPointer {
            point: crate::platform::SyntheticPoint { x: 1.0, y: 1.0 },
        }),
        BookedRelease::Unconfirmed
    );
}

#[test]
fn a_short_chord_post_releases_only_its_still_down_prefix() {
    let chord = chord_piece(
        SyntheticKey::A,
        SyntheticKeyModifiers {
            control: true,
            shift: true,
            ..SyntheticKeyModifiers::NONE
        },
        false,
    )
    .unwrap();
    let events = &chord.steps[0].events;
    assert_eq!(
        releases(&events[..3]),
        [
            vk(0x41, true, false),
            vk(0xA0, true, false),
            vk(0xA2, true, false),
        ]
    );
    assert_eq!(
        releases(&events[..4]),
        [vk(0xA0, true, false), vk(0xA2, true, false)]
    );
    assert!(releases(events).is_empty());
}

/// Runs at each thing the sequence asks, with how often it asked that by now.
type AtStep = fn(&FakeDesk, &'static str, usize);
type StepCallback = dyn Fn(&FakeDesk, &'static str, usize);

/// A desk with one app in front. `at_step` lets something happen while the
/// sequence asks or sends.
struct FakeDesk {
    field: Cell<u64>,
    unreadable: Cell<bool>,
    caret: Cell<Option<(usize, usize)>>,
    person: Cell<bool>,
    touched: Cell<bool>,
    cancelled: Cell<bool>,
    window_changed: Cell<bool>,
    tracking: Cell<bool>,
    route_changed: Cell<bool>,
    keyboard: Cell<Keyboard>,
    /// A key was down when the observer started.
    held_before: Cell<bool>,
    /// What Windows takes of the next batch.
    takes: Cell<usize>,
    sees_batch: Cell<bool>,
    /// The person presses a key when our hook has seen this many of our events.
    person_after: Cell<usize>,
    /// The app keeps the first half of a character to itself.
    hides_halves: Cell<bool>,
    /// Like an app translating a whole batch of Unicode packets late.
    repeats_last_packet: Cell<bool>,
    /// How many readings of the caret it takes until it has moved.
    lag: Cell<usize>,
    reads_until_shown: Cell<usize>,
    /// Units that the app has and the caret doesn't show yet.
    unshown: Cell<usize>,
    hook: HeldKeys,
    /// How many further steps fit into the time in front.
    steps_left: Cell<usize>,
    time: Cell<Instant>,
    post_end: Cell<Instant>,
    confirm_until: Cell<Option<Instant>>,
    counts: Cell<(usize, usize)>,
    steps: RefCell<Vec<&'static str>>,
    sent: RefCell<Vec<RawInputPost>>,
    at_step: Box<StepCallback>,
}

const NAME: u64 = 1;
const PASSWORD: u64 = 2;

impl FakeDesk {
    fn new(at_step: impl Fn(&FakeDesk, &'static str, usize) + 'static) -> Self {
        let now = Instant::now();
        Self {
            field: Cell::new(NAME),
            unreadable: Default::default(),
            caret: Cell::new(Some((0, 0))),
            person: Default::default(),
            touched: Default::default(),
            cancelled: Default::default(),
            window_changed: Default::default(),
            tracking: Default::default(),
            route_changed: Default::default(),
            keyboard: Cell::new(PLAIN),
            held_before: Default::default(),
            takes: Cell::new(usize::MAX),
            sees_batch: Cell::new(true),
            person_after: Cell::new(usize::MAX),
            hides_halves: Default::default(),
            repeats_last_packet: Default::default(),
            lag: Default::default(),
            reads_until_shown: Default::default(),
            unshown: Default::default(),
            hook: Default::default(),
            steps_left: Cell::new(usize::MAX),
            time: Cell::new(now),
            post_end: Cell::new(now + Duration::from_millis(500)),
            confirm_until: Default::default(),
            counts: Default::default(),
            steps: Default::default(),
            sent: Default::default(),
            at_step: Box::new(at_step),
        }
    }

    /// Note this step and let happen what happens at its `nth` time.
    fn step(&self, name: &'static str) {
        self.steps.borrow_mut().push(name);
        let nth = self.steps.borrow().iter().filter(|s| **s == name).count();
        (self.at_step)(self, name, nth);
    }

    /// The app gives another field the focus, and Windows tells of it.
    fn move_focus(&self, to: u64) {
        self.field.set(to);
        self.route_changed
            .set(self.route_changed.get() || self.tracking.get());
    }

    fn focus(&self) -> InputFocus {
        InputFocus {
            element: crate::app_state::source::RawElement::fixture(self.field.get(), "AXTextField")
                .handle,
            caret: self.caret.get(),
        }
    }

    /// A sequence of `text`, aimed at the field that has the focus now.
    fn aim(&self, text: &str) -> Sequence {
        typing(text).aimed_at(self.focus())
    }

    fn next_front(&self) {
        self.post_end.set(self.now() + Duration::from_millis(500));
        self.confirm_until.set(None);
    }

    /// Deliver all pieces, and say how many there were.
    fn deliver_all(&self, sequence: &mut Sequence) -> usize {
        let mut index = 0;
        while index == 0 || index < sequence.pieces.len() {
            assert_eq!(self.deliver(sequence, index), Ok(()), "piece {index}");
            index += 1;
            self.next_front();
        }
        index
    }

    /// How often the field was read between each post and the next.
    fn reads_between_posts(&self) -> Vec<usize> {
        let steps = self.steps.borrow();
        let mut parts: Vec<usize> = steps
            .split(|step| *step == "post")
            .map(|part| part.iter().filter(|step| **step == "read").count())
            .collect();
        parts.pop();
        parts.remove(0);
        parts
    }

    /// Deliver one piece and name the reason when it is refused.
    fn deliver(&self, sequence: &mut Sequence, index: usize) -> Result<(), String> {
        match sequence.deliver(index, self, &Cell::new(0)) {
            Ok(_) => Ok(()),
            Err(failure) => match failure.refusal {
                ProcessEventRefusal::WindowServerUnreadable { reason } => Err(reason),
                other => panic!("{other:?}"),
            },
        }
    }

    /// The text that an app makes of what the hook let through, without line
    /// breaks.
    fn typed(&self) -> String {
        let mut units = Vec::new();
        for event in self.sent.borrow().iter() {
            match *event {
                RawInputPost::VirtualKey { key, up: false, .. } => {
                    units.extend(German.character(GERMAN, key as u8))
                }
                RawInputPost::Unicode { unit, up: false } => units.push(unit),
                _ => {}
            }
        }
        String::from_utf16(&units).unwrap()
    }

    /// How many characters went out without a key of their own.
    fn packets(&self) -> usize {
        self.sent
            .borrow()
            .iter()
            .filter(|event| matches!(event, RawInputPost::Unicode { up: false, .. }))
            .count()
    }

    /// One of our events reaches the hook, and the app if the hook lets it.
    fn route(&self, event: RawInputPost) {
        let (key, up, half) = match event {
            RawInputPost::VirtualKey { key, up, .. } => (u32::from(key), up, false),
            RawInputPost::Unicode { unit, up } => {
                let half = self.hides_halves.get() && (0xD800..0xDC00).contains(&unit);
                (u32::from(VK_PACKET), up, half)
            }
            other => panic!("{other:?}"),
        };
        let (markers, payload) = self.counts.get();
        self.counts.set((markers, payload + 1));
        if payload >= self.person_after.get() {
            self.person.set(true);
        }
        if !self.hook.let_through(key, up, !self.person.get()) {
            return;
        }
        self.sent.borrow_mut().push(event);
        if !up {
            self.unshown.set(self.unshown.get() + 1);
            self.reads_until_shown
                .set(if half { usize::MAX } else { self.lag.get() });
        }
    }
}

impl LayoutKeys for FakeDesk {
    fn key_for(&self, layout: usize, unit: u16) -> Option<(u8, u8)> {
        German.key_for(layout, unit)
    }
    fn character(&self, layout: usize, key: u8) -> Option<u16> {
        German.character(layout, key)
    }
}

impl PieceDesk for FakeDesk {
    fn recipient(&self) -> Result<(), &'static str> {
        self.step("recipient");
        Ok(())
    }
    fn read_focus(&self, _: FocusNeed) -> Result<InputFocus, &'static str> {
        self.step("read");
        if self.unreadable.get() {
            return Err("focus_unreadable");
        }
        match self.reads_until_shown.get() {
            0 => {
                let shown = self.unshown.take();
                self.caret
                    .set(self.caret.get().map(|(at, length)| match shown {
                        0 => (at, length),
                        shown => (at + shown, 0),
                    }));
            }
            usize::MAX => {}
            reads => self.reads_until_shown.set(reads - 1),
        }
        Ok(self.focus())
    }
    fn read_confirmation(&self, need: FocusNeed, end: Instant) -> Result<InputFocus, &'static str> {
        self.confirm_until.set(Some(end));
        let focus = self.read_focus(need)?;
        self.recipient()?;
        Ok(focus)
    }
    fn window_changed(&self) -> bool {
        self.window_changed.get()
    }
    fn now(&self) -> Instant {
        self.time.get()
    }
    fn pause(&self) {
        self.time.set(self.now() + Duration::from_millis(1));
    }
    fn post_end(&self) -> Instant {
        self.post_end.get()
    }
    fn begin_confirmation(&self, _: Duration) -> bool {
        self.step("extend_confirmation");
        true
    }
    fn keyboard(&self) -> Keyboard {
        self.step("keyboard");
        self.keyboard.get()
    }
    fn person(&self) -> bool {
        self.person.get()
    }
    fn touched(&self) -> bool {
        self.touched.get()
    }
    fn held(&self) -> bool {
        self.held_before.get()
    }
    fn lost(&self) -> bool {
        false
    }
    fn cancelled(&self) -> bool {
        self.cancelled.get()
    }
    fn has_time_for(&self, step: Duration) -> bool {
        let left = self.steps_left.get();
        self.steps_left.set(left.saturating_sub(1));
        left != 0 && self.now() + step < self.post_end()
    }
    fn begin_post(&self) -> bool {
        self.step("begin_post");
        true
    }
    fn track_route(&self) {
        self.step("track");
        self.tracking.set(true);
        self.route_changed.set(false);
    }
    fn route_changed(&self) -> bool {
        self.steps.borrow_mut().push("route");
        self.route_changed.get()
    }
    fn stop_tracking_route(&self) {
        self.tracking.set(false);
    }
    fn counts(&self) -> (usize, usize) {
        self.counts.get()
    }
    fn post(&self, events: &[RawInputPost]) -> usize {
        let taken = events.len().min(self.takes.replace(usize::MAX));
        let last_packet = if self.repeats_last_packet.get() {
            events[..taken].iter().rev().find_map(|event| match event {
                RawInputPost::Unicode { unit, .. } => Some(*unit),
                _ => None,
            })
        } else {
            None
        };
        for event in &events[..taken] {
            if *event == super::super::observer::MARKER {
                let (markers, payload) = self.counts.get();
                self.counts.set((markers + 1, payload));
            } else {
                self.route(match (last_packet, event) {
                    (Some(unit), RawInputPost::Unicode { up, .. }) => {
                        RawInputPost::Unicode { unit, up: *up }
                    }
                    _ => *event,
                });
            }
        }
        self.step("post");
        taken
    }
    fn fence(&self, before: (usize, usize), posted: usize) -> bool {
        self.sees_batch.get() && self.counts.get() == (before.0 + 1, before.1 + posted)
    }
    fn holds(&self, key: u8) -> bool {
        self.hook.holds(key)
    }
    fn holds_any(&self) -> bool {
        self.hook.any()
    }
    fn counted_up(&self, keys: &[u8]) -> bool {
        !keys.iter().any(|key| self.hook.holds(*key))
    }
}

#[test]
fn windows_text_goes_out_piece_by_piece_into_the_field_that_was_read() {
    let desk = FakeDesk::new(|_, _, _| ());
    let text = "a".repeat(40);
    let mut sequence = desk.aim(&text);
    assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
    assert_eq!(desk.typed().len(), PIECE_MAX_UTF16);
    assert_eq!(desk.deliver(&mut sequence, 1), Ok(()));
    assert_eq!(desk.typed(), text);
    assert_eq!((sequence.confirmed, sequence.uncertain), (2, None));
    assert!(!desk.tracking.get());
}

/// Two reads come before a piece. One that fails after it is repeated, and one
/// that fails before it sends nothing.
#[test]
fn windows_sent_piece_is_confirmed_although_a_read_after_it_fails() {
    let desk = FakeDesk::new(|desk, step, nth| {
        if step == "read" {
            desk.unreadable.set((3..=5).contains(&nth));
        }
    });
    let mut sequence = desk.aim("word");
    assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
    assert_eq!((sequence.confirmed, sequence.uncertain), (1, None));
    assert_eq!(desk.typed(), "word");

    let desk = FakeDesk::new(|desk, step, nth| {
        desk.unreadable.set((step, nth) == ("read", 2));
    });
    let mut sequence = desk.aim("word");
    assert_eq!(
        desk.deliver(&mut sequence, 0),
        Err("focus_unreadable".to_owned())
    );
    assert!(desk.sent.borrow().is_empty());
}

#[test]
fn windows_piece_is_not_sent_into_another_field_than_the_first_one() {
    let desk = FakeDesk::new(|_, _, _| ());
    let mut sequence = desk.aim("secret");
    desk.move_focus(PASSWORD);
    assert_eq!(
        desk.deliver(&mut sequence, 0),
        Err("focus_changed".to_owned())
    );
    assert!(desk.sent.borrow().is_empty());
    assert_eq!(sequence.uncertain, None);
}

#[test]
fn windows_next_piece_needs_the_caret_where_the_last_one_left_it() {
    let desk = FakeDesk::new(|_, _, _| ());
    let mut sequence = desk.aim(&"a".repeat(40));
    assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
    for caret in [(3, 0), (30, 2)] {
        desk.caret.set(Some(caret));
        assert_eq!(
            desk.deliver(&mut sequence, 1),
            Err("caret_changed".to_owned()),
            "{caret:?}"
        );
    }
    assert_eq!(desk.typed().len(), PIECE_MAX_UTF16);
}

#[test]
fn windows_last_look_finds_the_person_and_a_touch_that_came_during_the_read() {
    let cases: [AtStep; 2] = [
        |desk, step, nth| {
            if (step, nth) == ("read", 2) {
                desk.person.set(true);
            }
        },
        |desk, step, nth| {
            if (step, nth) == ("read", 2) {
                desk.touched.set(true);
            }
        },
    ];
    for at_step in cases {
        let desk = FakeDesk::new(at_step);
        let mut sequence = desk.aim("secret");
        assert_eq!(
            desk.deliver(&mut sequence, 0),
            Err("person_active".to_owned())
        );
        assert!(desk.sent.borrow().is_empty());
    }
}

#[test]
fn windows_focus_events_count_from_before_the_last_look_until_the_sending() {
    let desk = FakeDesk::new(|_, _, _| ());
    let mut sequence = desk.aim("user");
    assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
    let steps = desk.steps.borrow();
    let sent = steps.iter().position(|step| *step == "post").unwrap();
    assert_eq!(
        steps[..sent],
        [
            "recipient",
            "read",
            "track",
            "read",
            "keyboard",
            "recipient",
            "begin_post",
            "route"
        ]
    );
}

#[test]
fn windows_focus_that_moves_after_the_last_look_gets_nothing() {
    let cases: [AtStep; 3] = [
        // While the field is read for the last time, and back again.
        |desk, step, nth| {
            if (step, nth) == ("read", 2) {
                desk.move_focus(PASSWORD);
                desk.move_focus(NAME);
            }
        },
        // After that read, when no other check looks at the field again.
        |desk, step, nth| {
            if (step, nth) == ("recipient", 2) {
                desk.move_focus(PASSWORD);
            }
        },
        |desk, step, _| {
            if step == "begin_post" {
                desk.move_focus(PASSWORD);
            }
        },
    ];
    for at_step in cases {
        let desk = FakeDesk::new(at_step);
        let mut sequence = desk.aim("secret");
        assert_eq!(
            desk.deliver(&mut sequence, 0),
            Err("focus_changed".to_owned())
        );
        assert!(desk.sent.borrow().is_empty(), "{}", desk.typed());
        assert!(!desk.tracking.get());
        assert_eq!(sequence.uncertain, None);
    }
}

#[test]
fn windows_text_ends_where_its_own_tab_or_return_moved_the_focus() {
    for (text, first) in [("user\tsecret", "user\t"), ("user\rsecret", "user")] {
        // Windows tells of the move while the piece is checked.
        let desk = FakeDesk::new(|desk, step, _| {
            let moved = |event: &RawInputPost| {
                matches!(
                    event,
                    RawInputPost::Unicode { unit: 9, .. }
                        | RawInputPost::VirtualKey { key: 0x0D, .. }
                )
            };
            if step == "post" && desk.sent.borrow().iter().any(moved) {
                desk.move_focus(PASSWORD);
            }
        });
        let mut sequence = desk.aim(text);
        assert_eq!(
            desk.deliver(&mut sequence, 0),
            Err("piece_uncertain".to_owned())
        );
        assert_eq!((sequence.confirmed, sequence.uncertain), (0, Some(1)));
        assert_eq!(desk.typed(), first);

        // The app takes the key only after the piece was confirmed.
        let desk = FakeDesk::new(|_, _, _| ());
        let mut sequence = desk.aim(text);
        assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
        desk.move_focus(PASSWORD);
        assert_eq!(
            desk.deliver(&mut sequence, 1),
            Err("focus_changed".to_owned())
        );
        assert_eq!(desk.typed(), first);
    }
}

#[test]
fn windows_each_step_waits_until_the_app_has_shown_the_one_before() {
    let text = "Ab ä€ é C!\nd";
    let desk = FakeDesk::new(|_, _, _| ());
    desk.lag.set(3);
    let mut sequence = desk.aim(text);
    assert_eq!(desk.deliver_all(&mut sequence), 2);
    assert_eq!(desk.typed(), text.replace('\n', ""));
    assert_eq!(desk.packets(), 5);
    let shift = |event: &RawInputPost| {
        matches!(
            event,
            RawInputPost::VirtualKey {
                key: 0x10 | 0xA0 | 0xA1,
                ..
            }
        )
    };
    assert!(!desk.sent.borrow().iter().any(shift));
    // Three readings show the old caret and one the new one. The next piece
    // adds the two before its first step.
    let mut expected = vec![4; 9];
    expected[8] += 2;
    assert_eq!(desk.reads_between_posts(), expected);
}

#[test]
fn windows_piece_ends_between_two_steps_when_its_time_is_over() {
    let desk = FakeDesk::new(|_, _, _| ());
    // A, "b ", ü | C, d
    desk.steps_left.set(2);
    let mut sequence = desk.aim("Ab üCd");
    assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
    assert_eq!(desk.typed(), "Ab ü");
    assert_eq!((sequence.confirmed, sequence.uncertain), (1, None));
    assert_eq!(sequence.pieces.len(), 2, "the rest is a new piece");
    desk.steps_left.set(usize::MAX);
    assert_eq!(desk.deliver(&mut sequence, 1), Ok(()));
    assert_eq!((desk.typed().as_str(), sequence.confirmed), ("Ab üCd", 2));
    assert_eq!(sequence.pieces.len(), 2);

    // Not in the middle of a character.
    let desk = FakeDesk::new(|_, _, _| ());
    desk.steps_left.set(1);
    let mut sequence = desk.aim("a😀");
    assert_eq!(
        desk.deliver(&mut sequence, 0),
        Err("piece_uncertain".to_owned())
    );
    assert_eq!((sequence.confirmed, sequence.uncertain), (0, Some(1)));
}

#[test]
fn windows_late_caret_confirms_the_piece_and_the_rest_goes_in_a_new_front() {
    let desk = FakeDesk::new(|_, _, _| ());
    let mut sequence = desk.aim("Ab");
    desk.lag.set(650);
    let began = desk.now();
    let wait = Cell::new(0);
    assert!(sequence.deliver(0, &desk, &wait).is_ok());
    assert_eq!(desk.now(), began + Duration::from_millis(650));
    assert_eq!(
        desk.confirm_until.get(),
        Some(began + Duration::from_secs(2))
    );
    assert_eq!(wait.get(), 650);
    assert_eq!(desk.typed(), "A");
    assert_eq!((sequence.confirmed, sequence.uncertain), (1, None));
    assert_eq!(sequence.pieces.len(), 2);

    desk.next_front();
    desk.lag.set(0);
    assert_eq!(desk.deliver(&mut sequence, 1), Ok(()));
    assert_eq!(desk.typed(), "Ab");
    assert_eq!((sequence.confirmed, sequence.uncertain), (2, None));
}

#[test]
fn windows_missing_late_caret_keeps_the_uncertain_piece_and_post_counts() {
    let desk = FakeDesk::new(|_, _, _| ());
    let mut sequence = desk.aim("Ab");
    desk.lag.set(2_001);
    let began = desk.now();
    let mut expected = failure("piece_uncertain");
    expected.posts_returned = 2;
    assert_eq!(
        sequence.deliver(0, &desk, &Cell::new(0)).unwrap_err(),
        expected,
    );
    assert_eq!(desk.now(), began + Duration::from_secs(2));
    assert_eq!(desk.typed(), "A");
    assert_eq!(
        (sequence.confirmed, sequence.unverified, sequence.uncertain),
        (0, 0, Some(1))
    );
}

#[test]
fn windows_person_cancel_and_route_changes_stop_a_late_confirmation() {
    type Interrupt = fn(&FakeDesk);
    let cases: [(Interrupt, &str); 5] = [
        (|desk| desk.person.set(true), "person_active"),
        (|desk| desk.touched.set(true), "person_active"),
        (|desk| desk.cancelled.set(true), "piece_uncertain"),
        (|desk| desk.move_focus(PASSWORD), "piece_uncertain"),
        (|desk| desk.window_changed.set(true), "piece_uncertain"),
    ];
    for (interrupt, reason) in cases {
        let desk = FakeDesk::new(move |desk, step, _| {
            if step == "read" && desk.now() == desk.post_end() + Duration::from_millis(200) {
                interrupt(desk);
            }
        });
        let mut sequence = desk.aim("Ab");
        let began = desk.now();
        let interrupted_at = began + Duration::from_millis(700);
        desk.lag.set(2_001);
        assert_eq!(desk.deliver(&mut sequence, 0), Err(reason.to_owned()));
        assert_eq!(desk.now(), interrupted_at);
        assert_eq!(desk.typed(), "A");
        assert_eq!((sequence.confirmed, sequence.uncertain), (0, Some(1)));
    }
}

#[test]
fn windows_expiring_before_the_first_key_does_not_wait_for_confirmation() {
    let desk = FakeDesk::new(|desk, step, nth| {
        if (step, nth) == ("read", 2) {
            desk.time.set(desk.post_end());
        }
    });
    let mut sequence = desk.aim("Ab");
    let refusal = sequence.deliver(0, &desk, &Cell::new(0)).unwrap_err();
    // Too late, and not cancelled: the piece can come forward again.
    assert!(came_too_late(&refusal), "{refusal:?}");
    assert!(desk.sent.borrow().is_empty());
    assert_eq!(desk.now(), desk.post_end());
    assert_eq!(desk.confirm_until.get(), None);
}

#[test]
fn windows_an_unfenced_batch_does_not_get_a_confirmation_wait() {
    let desk = FakeDesk::new(|_, _, _| ());
    let mut sequence = desk.aim("A");
    desk.sees_batch.set(false);
    desk.lag.set(650);
    let began = desk.now();
    assert_eq!(
        desk.deliver(&mut sequence, 0),
        Err("observer_lost".to_owned())
    );
    assert_eq!(desk.typed(), "A");
    assert_eq!(desk.now(), began);
    assert_eq!(desk.confirm_until.get(), None);
}

#[test]
fn windows_shortcut_can_finish_after_a_late_focus_read() {
    let desk = FakeDesk::new(|desk, step, nth| {
        if step == "read" && nth > 2 {
            desk.unreadable
                .set(desk.now() < desk.post_end() + Duration::from_millis(150));
        }
    });
    let plan = Plan::new(
        &SyntheticAction::KeyCombination {
            key: SyntheticKey::A,
            modifiers: SyntheticKeyModifiers {
                control: true,
                ..SyntheticKeyModifiers::default()
            },
        },
        false,
    )
    .unwrap();
    let mut sequence = plan.aimed_at(desk.focus());
    let began = desk.now();
    let posted = sequence.deliver(0, &desk, &Cell::new(0)).unwrap();
    assert_eq!(posted.posts_returned, 4);
    assert_eq!(desk.now(), began + Duration::from_millis(650));
    assert_eq!(
        (sequence.confirmed, sequence.unverified, sequence.uncertain),
        (0, 1, None)
    );
}

#[test]
fn windows_confirmation_allowance_is_shared_by_the_pieces_of_one_call() {
    let desk = FakeDesk::new(|_, _, _| ());
    let mut sequence = desk.aim("AAAAAAAA");
    desk.lag.set(1_900);
    for index in 0..7 {
        assert_eq!(desk.deliver(&mut sequence, index), Ok(()));
        desk.next_front();
    }
    assert_eq!(sequence.confirmed, 7);

    // At 1,400 ms each, the seven pieces used 9,800 ms of the 10 s budget.
    let began = desk.now();
    assert_eq!(
        desk.deliver(&mut sequence, 7),
        Err("piece_uncertain".to_owned())
    );
    assert_eq!(desk.now(), began + Duration::from_millis(700));
    assert_eq!(desk.confirm_until.get(), Some(desk.now()));
    assert_eq!((sequence.confirmed, sequence.uncertain), (7, Some(8)));
    assert_eq!(desk.typed(), "AAAAAAAA");
}

#[test]
fn windows_keyboard_and_focus_are_read_again_before_each_piece() {
    let desk = FakeDesk::new(|_, _, _| ());
    let text = "a".repeat(34);
    let mut sequence = desk.aim(&text);
    assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
    assert_eq!((desk.packets(), sequence.pieces.len()), (0, 2));
    // With Caps Lock on, a real key would make a capital.
    desk.keyboard.set(Keyboard {
        caps_lock: true,
        ..PLAIN
    });
    assert_eq!(desk.deliver(&mut sequence, 1), Ok(()));
    assert_eq!((desk.packets(), sequence.pieces.len()), (2, 2));
    assert_eq!(desk.typed(), text);
}

#[test]
fn windows_no_key_is_left_down_by_a_stop_before_its_release() {
    // A down, A up, B down, B up.
    for stop in 1..4 {
        // Windows takes only the first events of the batch.
        let desk = FakeDesk::new(|_, _, _| ());
        desk.takes.set(stop);
        let mut sequence = desk.aim("ab");
        assert_eq!(
            desk.deliver(&mut sequence, 0),
            Err("piece_uncertain".to_owned()),
            "{stop}"
        );
        assert!(!desk.hook.any(), "a key is down after {stop} events");
        assert_eq!(sequence.uncertain, Some(1));

        // The person presses a key while the batch goes through the hook.
        let desk = FakeDesk::new(|_, _, _| ());
        desk.person_after.set(stop);
        let mut sequence = desk.aim("ab");
        assert_eq!(
            desk.deliver(&mut sequence, 0),
            Err("person_active".to_owned()),
            "{stop}"
        );
        assert!(!desk.hook.any(), "a key is down after {stop} events");
        assert!("ab".starts_with(&desk.typed()), "{}", desk.typed());
    }
}

#[test]
fn windows_text_waits_while_the_person_holds_a_key() {
    let desk = FakeDesk::new(|_, _, _| ());
    desk.held_before.set(true);
    let mut sequence = desk.aim("text");
    assert_eq!(
        desk.deliver(&mut sequence, 0),
        Err("held_input_unconfirmed".to_owned())
    );
    assert!(desk.sent.borrow().is_empty());
}

#[test]
fn windows_second_half_of_an_emoji_waits_for_the_first() {
    let desk = FakeDesk::new(|_, _, _| ());
    desk.lag.set(4);
    let mut sequence = desk.aim("😀");
    assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
    assert_eq!(desk.reads_between_posts(), [5]);
    assert_eq!((desk.typed().as_str(), sequence.confirmed), ("😀", 1));

    // An app that shows only the whole character is confirmed for all of it.
    let desk = FakeDesk::new(|_, _, _| ());
    desk.hides_halves.set(true);
    let mut sequence = desk.aim("😀");
    let began = desk.now();
    assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
    assert!(desk.now().duration_since(began) >= PART_WAIT);
    assert_eq!((desk.typed().as_str(), sequence.confirmed), ("😀", 1));

    // The person comes in between.
    let desk = FakeDesk::new(|desk, step, _| {
        if step == "post" {
            desk.person.set(true);
        }
    });
    let mut sequence = desk.aim("😀");
    assert_eq!(
        desk.deliver(&mut sequence, 0),
        Err("person_active".to_owned())
    );
    assert_eq!((desk.packets(), sequence.uncertain), (1, Some(1)));
}

#[test]
fn windows_long_text_is_sent_but_batches_are_not_confirmed_by_the_caret() {
    for (keyboard, text) in [
        (PLAIN, "{}".repeat(250)),
        (
            Keyboard {
                layout: None,
                ..PLAIN
            },
            "Word 12 ".repeat(384),
        ),
    ] {
        let desk = FakeDesk::new(|_, _, _| ());
        desk.keyboard.set(keyboard);
        desk.repeats_last_packet.set(true);
        let mut sequence = desk.aim(&text);
        let pieces = desk.deliver_all(&mut sequence);
        assert_eq!(pieces, text.len().div_ceil(PIECE_MAX_UTF16));
        assert_eq!(desk.reads_between_posts().len(), pieces - 1);
        assert!(desk.reads_between_posts().iter().all(|reads| *reads > 0));
        assert_eq!(desk.caret.get(), Some((text.len(), 0)));
        assert_ne!(desk.typed(), text);
        assert_eq!((sequence.confirmed, sequence.unverified), (0, pieces));
        assert!(sequence.batched);
    }
}

#[test]
fn windows_field_without_a_caret_gets_the_whole_piece_unconfirmed() {
    let desk = FakeDesk::new(|_, _, _| ());
    desk.caret.set(None);
    let mut sequence = desk.aim("ab😀Cde");
    assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
    assert_eq!((desk.typed().as_str(), desk.packets()), ("ab😀Cde", 3));
    assert_eq!(desk.reads_between_posts(), [0, 0]);
    assert_eq!((sequence.confirmed, sequence.unverified), (0, 1));

    // Where the next piece would go can't be checked.
    let desk = FakeDesk::new(|_, _, _| ());
    desk.caret.set(None);
    let mut sequence = desk.aim(&"a".repeat(33));
    assert_eq!(
        desk.deliver(&mut sequence, 0),
        Err("caret_unavailable".to_owned())
    );
    assert!(desk.sent.borrow().is_empty());
}

#[test]
fn windows_keys_that_make_characters_need_a_field_that_says_what_it_is() {
    let modifiers = |control, option, shift| SyntheticKeyModifiers {
        control,
        option,
        shift,
        ..SyntheticKeyModifiers::NONE
    };
    use SyntheticKey::{
        Digit4, DownArrow, Home, Keypad0, Keypad9, KeypadClear, KeypadPlus, Return, Space, Tab, A,
        E, F5, S, V,
    };
    let enters = |key, modifiers| {
        let events = chord_events(key, modifiers).unwrap();
        enters_text(&one_step(events))
    };
    let (none, shift) = (
        modifiers(false, false, false),
        modifiers(false, false, true),
    );
    for key in [A, Digit4, Space, KeypadPlus] {
        assert!(enters(key, none) && enters(key, shift), "{key:?}");
    }
    // Paste, paste without formatting, and AltGr with E, which makes a euro sign.
    assert!(enters(V, modifiers(true, false, false)));
    assert!(enters(V, modifiers(true, false, true)));
    assert!(enters(E, modifiers(true, true, false)));
    for key in [Return, Tab, DownArrow, F5] {
        assert!(!enters(key, none) && !enters(key, shift), "{key:?}");
    }
    assert!(!enters(S, modifiers(true, false, false)));
    assert!(!enters(E, modifiers(false, true, false)));

    // Alt with a number of the keypad makes a character. With the other numbers,
    // the arrows and Home it is a shortcut.
    let alt = modifiers(false, true, false);
    for key in [Keypad0, Keypad9, KeypadClear] {
        assert!(enters(key, alt), "{key:?}");
    }
    for key in [Digit4, DownArrow, Home] {
        assert!(!enters(key, alt), "{key:?}");
    }

    // Shift and Insert paste. Insert alone and with Control, which copies, don't.
    let insert = |modifiers: &[u16]| {
        let mut events: Vec<_> = modifiers.iter().map(|key| vk(*key, false, false)).collect();
        events.extend([vk(0x2D, false, true), vk(0x2D, true, true)]);
        enters_text(&one_step(events))
    };
    assert!(insert(&[0xA0]) && insert(&[0xA2, 0xA0]));
    assert!(!insert(&[]) && !insert(&[0xA2]) && !insert(&[0xA4, 0xA0]));

    let need = |action| Plan::new(&action, false).unwrap().need();
    let typed = need(SyntheticAction::type_text("a"));
    assert!(typed.enters_text && typed.caret);
    let pressed = need(SyntheticAction::KeyCombination {
        key: S,
        modifiers: modifiers(true, false, false),
    });
    assert!(!pressed.enters_text && !pressed.caret);
}
