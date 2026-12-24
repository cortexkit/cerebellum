use super::*;
use std::cell::{Cell, RefCell};

#[test]
fn grapheme_boundaries_keep_emoji_flags_and_combining_text_whole() {
    for (cluster, units) in [("👩‍💻", 5), ("🇳🇱", 4), ("e\u{301}", 2)] {
        let pieces = split_text(&format!("{}{cluster}z", "a".repeat(31))).unwrap();
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].text.unwrap().body, 31);
        assert_eq!(pieces[1].text.unwrap().body, units + 1);
        assert_eq!(pieces[1].events.len(), (units + 1) * 2);
    }
}

#[test]
fn overlong_grapheme_refuses_the_entire_text() {
    let text = format!("already a piece\nx{}", "\u{301}".repeat(32));
    assert_eq!(split_text(&text).err(), Some("grapheme_too_long"));
}

#[test]
fn line_breaks_end_pieces_and_learn_cr_or_crlf() {
    let pieces = split_text("12\n34\r\n56").unwrap();
    assert_eq!(pieces.len(), 3);
    assert!(pieces[0].text.unwrap().newline && pieces[1].text.unwrap().newline);
    assert!(!pieces[2].text.unwrap().newline);
    for width in [1, 2] {
        let text = pieces[1].text.unwrap();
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
    let plan = |text: &str| Plan {
        pieces: split_text(text).unwrap(),
        text: true,
    };
    let text = "a".repeat(40);
    let mut input = Input::behind(plan(&text), None);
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
fn windows_tab_ends_its_piece_so_that_the_field_is_read_again() {
    let pieces = split_text("user\tsecret\t\tx").unwrap();
    let bodies: Vec<_> = pieces
        .iter()
        .map(|piece| piece.text.unwrap().body)
        .collect();
    assert_eq!(bodies, [5, 7, 1, 1]);
    assert!(pieces.iter().all(|piece| !piece.text.unwrap().newline));
    assert_eq!(
        pieces[0].events[8],
        RawInputPost::Unicode { unit: 9, up: false }
    );
}

#[test]
fn windows_lone_carriage_return_ends_its_piece_like_a_line_break() {
    let lengths = |text: &str| -> Vec<_> {
        let pieces = split_text(text).unwrap();
        pieces
            .iter()
            .map(|piece| piece.text.map(|text| (text.body, text.newline)).unwrap())
            .collect()
    };
    assert_eq!(lengths("a\rb"), [(1, true), (1, false)]);
    assert_eq!(lengths("a\n\r\nb\r"), [(1, true), (0, true), (1, true)]);
    for text in ["ab\r", "ab\n", "ab\r\n"] {
        let piece = &split_text(text).unwrap()[0];
        assert_eq!(
            piece.events[4..],
            [vk(0x0D, false, false), vk(0x0D, true, false)],
            "{text:?} is one press of Return"
        );
    }
}

#[test]
fn windows_control_characters_are_refused_before_the_first_piece() {
    for c in (0..=0x9F_u8).map(char::from).filter(|c| c.is_control()) {
        let split = split_text(&format!("name{c}secret"));
        if matches!(c, '\t' | '\n' | '\r') {
            assert!(split.is_ok(), "{c:?}");
        } else {
            assert_eq!(split.err(), Some("character_not_typable"), "{c:?}");
        }
    }
    // The edges of the ranges, and characters that only format text.
    assert!(split_text(" ~\u{A0}\u{200D}\u{AD}é").is_ok());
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
    assert_eq!(
        key_releases(&split_text("ab\n").unwrap()[0].events),
        [
            (
                VK_PACKET,
                RawInputPost::Unicode {
                    unit: u16::from(b'b'),
                    up: true
                }
            ),
            (0x0D, vk(0x0D, true, false)),
        ]
    );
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
    assert_eq!(hot_key(&split_text("a").unwrap()[0].events), None);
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
    assert_eq!(
        releases(&chord.events[..3]),
        [
            vk(0x41, true, false),
            vk(0xA0, true, false),
            vk(0xA2, true, false),
        ]
    );
    assert_eq!(
        releases(&chord.events[..4]),
        [vk(0xA0, true, false), vk(0xA2, true, false)]
    );
    assert!(releases(&chord.events).is_empty());
}

/// Runs at each thing the sequence asks, with how often it asked that by now.
type AtStep = fn(&FakeDesk, &'static str, usize);

/// A desk with one app in front. `at_step` lets something happen while the
/// sequence asks or sends.
struct FakeDesk {
    field: Cell<u64>,
    unreadable: Cell<bool>,
    caret: Cell<Option<(usize, usize)>>,
    person: Cell<bool>,
    touched: Cell<bool>,
    tracking: Cell<bool>,
    route_changed: Cell<bool>,
    counts: Cell<(usize, usize)>,
    steps: RefCell<Vec<&'static str>>,
    sent: RefCell<Vec<RawInputPost>>,
    at_step: AtStep,
}

const NAME: u64 = 1;
const PASSWORD: u64 = 2;

impl FakeDesk {
    fn new(at_step: AtStep) -> Self {
        Self {
            field: Cell::new(NAME),
            unreadable: Default::default(),
            caret: Cell::new(Some((0, 0))),
            person: Default::default(),
            touched: Default::default(),
            tracking: Default::default(),
            route_changed: Default::default(),
            counts: Default::default(),
            steps: Default::default(),
            sent: Default::default(),
            at_step,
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
        Plan {
            pieces: split_text(text).unwrap(),
            text: true,
        }
        .aimed_at(self.focus())
        .unwrap()
    }

    /// Deliver one piece and name the reason when it is refused.
    fn deliver(&self, sequence: &mut Sequence, index: usize) -> Result<(), String> {
        match sequence.deliver(index, self) {
            Ok(_) => Ok(()),
            Err(failure) => match failure.refusal {
                ProcessEventRefusal::WindowServerUnreadable { reason } => Err(reason),
                other => panic!("{other:?}"),
            },
        }
    }

    /// The letters that went out.
    fn typed(&self) -> String {
        self.sent
            .borrow()
            .iter()
            .filter_map(|event| match event {
                RawInputPost::Unicode { unit, up: false } => char::from_u32(u32::from(*unit)),
                _ => None,
            })
            .collect()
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
        Ok(self.focus())
    }
    fn person(&self) -> bool {
        self.person.get()
    }
    fn touched(&self) -> bool {
        self.touched.get()
    }
    fn held(&self) -> bool {
        false
    }
    fn lost(&self) -> bool {
        false
    }
    fn cancelled(&self) -> bool {
        false
    }
    fn late(&self) -> bool {
        false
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
        self.sent.borrow_mut().extend(events);
        let letters = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    RawInputPost::Unicode { up: false, .. }
                        | RawInputPost::VirtualKey {
                            key: 0x0D,
                            up: false,
                            ..
                        }
                )
            })
            .count();
        self.caret
            .set(self.caret.get().map(|(at, _)| (at + letters, 0)));
        let (markers, payload) = self.counts.get();
        self.counts.set((markers + 1, payload + events.len() - 1));
        self.step("post");
        events.len()
    }
    fn fence(&self, before: (usize, usize), posted: usize) -> bool {
        self.counts.get() == (before.0 + 1, before.1 + posted)
    }
    fn holds(&self, _: u8) -> bool {
        false
    }
    fn holds_any(&self) -> bool {
        false
    }
    fn counted_up(&self, _: &[u8]) -> bool {
        true
    }
}

#[test]
fn windows_text_goes_out_piece_by_piece_into_the_field_that_was_read() {
    let desk = FakeDesk::new(|_, _, _| ());
    let text = "a".repeat(40);
    let mut sequence = desk.aim(&text);
    assert_eq!(desk.deliver(&mut sequence, 0), Ok(()));
    assert_eq!(desk.typed().len(), WINDOWS_PIECE_MAX_UTF16);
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
    assert_eq!(desk.typed().len(), WINDOWS_PIECE_MAX_UTF16);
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
            if step == "post" {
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
fn windows_keys_that_make_characters_need_a_field_that_says_what_it_is() {
    let modifiers = |control, option, shift| SyntheticKeyModifiers {
        control,
        option,
        shift,
        ..SyntheticKeyModifiers::NONE
    };
    use SyntheticKey::{Digit4, DownArrow, KeypadPlus, Return, Space, Tab, A, E, F5, S, V};
    let enters = |key, modifiers| {
        let events = chord_events(key, modifiers).unwrap();
        enters_text(&Piece { events, text: None })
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

    let need = |action| Plan::new(&action, false).unwrap().need();
    let typed = need(SyntheticAction::type_text("a"));
    assert!(typed.enters_text && typed.caret);
    let pressed = need(SyntheticAction::KeyCombination {
        key: S,
        modifiers: modifiers(true, false, false),
    });
    assert!(!pressed.enters_text && !pressed.caret);
}
