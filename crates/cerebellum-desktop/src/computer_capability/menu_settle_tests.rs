//! What the reply to a press on a menu item reports, against a fixture
//! application whose menus open and close on a script, one step per whole read.
//! A closed menu reads as macOS gives it: with its number of items, not with
//! the items.

use super::element_actions::{
    add_diff_view, settle_and_observe_view, PersonWatch, PressedElement, CHANGE_UNCONFIRMED,
    MORE_MAY_FOLLOW, NO_CHANGE_SEEN, PRESSED_ELEMENT_CHANGED,
};
use super::StateView;
use cerebellum_computer::app_state::session::{AppStateSessions, StateDiff};
use cerebellum_computer::app_state::source::{
    AppStateReadError, AppStateSource, ElementHandle, ElementReadError, ElementValue,
    FixtureElementToken, RawAppState, RawElement, ReadBounds,
};
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::reply_notes::STATE_TEXT_FIELD;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CONVERSATION: &str = "menu-settle";
const VIEW: u64 = 10;
const SHOW_RULER: u64 = 12;
const FIND: u64 = 14;
const FIND_NEXT: u64 = 16;
const POPUP: u64 = 20;
const LARGE: u64 = 22;
/// Long enough for every scripted change; no test below waits it out.
const LONG: Duration = Duration::from_secs(5);
const SHORT: Duration = Duration::from_millis(200);

fn grant() -> ProcessGrant {
    ProcessGrant {
        pid: 92,
        bundle_identity: "com.example.menus".into(),
        process_generation_evidence: "generation-92".into(),
    }
}

/// The application at one moment.
#[derive(Clone, Copy)]
struct Moment {
    view_open: bool,
    find_open: bool,
    popup_open: bool,
    ruler: bool,
    size: &'static str,
    item: &'static str,
    checked: bool,
    help: Help,
    cut_short: bool,
}

/// The Help menu, which TextEdit rebuilds with one item more whenever it comes
/// to the front.
#[derive(Clone, Copy, PartialEq)]
enum Help {
    Before,
    Rebuilt,
    /// Open, with an item that says this.
    Open(&'static str),
    /// Open and rebuilt, with an item that says this and a new item.
    OpenRebuilt(&'static str),
}

const CLOSED: Moment = Moment {
    view_open: false,
    find_open: false,
    popup_open: false,
    ruler: false,
    size: "Small",
    item: "Show Ruler",
    checked: false,
    help: Help::Before,
    cut_short: false,
};
const OPEN: Moment = Moment {
    view_open: true,
    ..CLOSED
};

/// How the application puts its menus into the tree.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Mac,
    /// The items are directly beneath their title, and only while the menu is
    /// open, as in some Windows applications.
    WithoutMenus,
    /// The items are directly beneath their title, a selected `menu` while it
    /// is open, and always in the tree, as Linux applications have them.
    Linux,
}

fn item(token: u64, title: &str, open: bool) -> RawElement {
    let mut item = RawElement::fixture(token, "AXMenuItem").titled(title);
    item.enabled = open;
    item
}

fn menu(token: u64, open: bool, expand: bool, items: Vec<RawElement>) -> RawElement {
    let mut menu = RawElement::fixture(token, "AXMenu");
    menu.menu_visible = open;
    if open || expand {
        menu.children = items;
    } else {
        menu.closed_menu_children = items.len();
    }
    menu
}

fn pressed_item(moment: Moment) -> RawElement {
    let mut ruler = item(SHOW_RULER, moment.item, moment.view_open);
    ruler.value = ElementValue::Boolean(moment.checked);
    ruler
}

fn help(help: Help, expand: bool) -> RawElement {
    let (menu_token, open, items) = match help {
        Help::Before => (41, false, vec![(42, "Editor Help")]),
        Help::Rebuilt => (51, false, vec![(52, "Editor Help"), (53, "Search")]),
        Help::Open(title) => (41, true, vec![(42, title)]),
        Help::OpenRebuilt(title) => (51, true, vec![(52, title), (53, "Search")]),
    };
    let items = items
        .into_iter()
        .map(|(token, title)| item(token, title, open))
        .collect();
    let mut title = RawElement::fixture(40, "AXMenuBarItem").titled("Help");
    title.selected = open;
    title.with_children(vec![menu(menu_token, open, expand, items)])
}

fn tree(moment: Moment, shape: Shape, expand: bool) -> RawAppState {
    let submenu = menu(
        15,
        moment.find_open,
        expand,
        vec![item(FIND_NEXT, "Find Next", moment.find_open)],
    );
    let mut find = item(FIND, "Find", moment.view_open).with_children(vec![submenu]);
    find.selected = moment.find_open;
    let items = vec![
        pressed_item(moment),
        item(13, "Wrap", moment.view_open),
        find,
    ];
    let mut title = RawElement::fixture(VIEW, "AXMenuBarItem").titled("View");
    title.children = match shape {
        Shape::Mac => {
            title.selected = moment.view_open;
            vec![menu(11, moment.view_open, expand, items)]
        }
        Shape::Linux => {
            title.role = Some("menu".into());
            title.selected = moment.view_open;
            items
        }
        Shape::WithoutMenus if moment.view_open => items,
        Shape::WithoutMenus => Vec::new(),
    };
    let mut popup = RawElement::fixture(POPUP, "AXPopUpButton").titled("Size");
    popup.value = ElementValue::Text(moment.size.into());
    if moment.popup_open {
        popup.children = vec![menu(
            21,
            true,
            expand,
            vec![item(LARGE, "Large", true), item(23, "Small", true)],
        )];
    }
    // Lines no press changes, so one change is not most of the window.
    let mut children: Vec<_> = (0..8)
        .map(|row| RawElement::fixture(100 + row, "AXStaticText").titled(&format!("Row {row}")))
        .collect();
    children.push(popup);
    if moment.ruler {
        children.push(RawElement::fixture(30, "AXRuler"));
    }
    RawAppState {
        roots: vec![
            RawElement::fixture(1, "AXWindow")
                .titled("Document")
                .with_children(children),
            // The first title is the Apple menu, whose items are never pressed.
            RawElement::fixture(2, "AXMenuBar").with_children(vec![
                RawElement::fixture(3, "AXMenuBarItem").titled("Apple"),
                title,
                help(moment.help, expand),
            ]),
        ],
        focused: None,
        unreadable_subtrees: 0,
        limits_hit: cerebellum_computer::app_state::source::ReadLimitsHit {
            time: moment.cut_short,
            ..Default::default()
        },
    }
}

/// Shows `script[n]` to the n-th whole read, and the last moment after that. A
/// read of the pressed item alone shows it as the next whole read will.
struct Menus {
    script: Vec<Moment>,
    shape: Shape,
    reads: Mutex<usize>,
}

impl Menus {
    fn now(&self) -> Moment {
        let reads = *self.reads.lock().unwrap();
        self.script[reads.min(self.script.len() - 1)]
    }
}

impl AppStateSource for Menus {
    fn read_app_state(
        &self,
        _: &ProcessGrant,
        _: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        let read = tree(self.now(), self.shape, false);
        *self.reads.lock().unwrap() += 1;
        Ok(read)
    }

    fn read_element_state(
        &self,
        _: &ProcessGrant,
        element: &ElementHandle,
        _: ReadBounds,
        _: bool,
    ) -> Result<RawAppState, ElementReadError> {
        if element.identity_hash() != SHOW_RULER || self.shape != Shape::Mac {
            return Err(ElementReadError::Unreadable);
        }
        Ok(RawAppState {
            roots: vec![pressed_item(self.now())],
            focused: None,
            unreadable_subtrees: 0,
            limits_hit: Default::default(),
        })
    }
}

/// One press, from the reads before it to the read after its reply.
struct Press {
    before: Moment,
    pressed: u64,
    script: Vec<Moment>,
    shape: Shape,
    fronted: bool,
    bound: Duration,
}

impl Press {
    fn new(pressed: u64, script: Vec<Moment>) -> Self {
        Self {
            before: CLOSED,
            pressed,
            script,
            shape: Shape::Mac,
            fronted: true,
            bound: LONG,
        }
    }

    /// The press's reply, how many whole reads it took, and what the next read
    /// reports once the application has gone to `later`.
    fn reply(self, later: Moment) -> (Value, usize, StateDiff) {
        let sessions = AppStateSessions::new();
        let observe = |moment, expand| {
            sessions.observe(CONVERSATION, &grant(), &tree(moment, self.shape, expand))
        };
        observe(self.before, true);
        observe(self.before, false);
        let pressed: ElementHandle = Arc::new(FixtureElementToken(self.pressed));
        let cerebellum_computer::app_state::session::Adoption::Numbered(id) =
            sessions.adopt(CONVERSATION, &grant(), &pressed)
        else {
            panic!("the pressed element was read");
        };
        let app = Menus {
            script: self.script,
            shape: self.shape,
            reads: Mutex::new(0),
        };
        let mut quiet = || false;
        let settled = settle_and_observe_view(
            &app,
            &sessions,
            CONVERSATION,
            &grant(),
            self.bound,
            None,
            if self.fronted {
                PersonWatch::Watched(&mut quiet)
            } else {
                PersonWatch::NotWatched
            },
            Some(PressedElement {
                element_id: &id,
                handle: &pressed,
            }),
            None,
        );
        let mut reply = json!({"outcome": "completed"});
        add_diff_view(&mut reply, settled.as_ref(), &StateView::default());
        let after = tree(later, self.shape, false);
        let differs = sessions.differs_from_baseline(CONVERSATION, &grant(), &after);
        let next = sessions.observe(CONVERSATION, &grant(), &after).diff;
        assert_eq!(
            differs,
            next != StateDiff::default(),
            "a wait stops at what a read reports: {next:?} after {reply}"
        );
        let reads = *app.reads.lock().unwrap();
        (reply, reads, next)
    }

    fn reply_then_nothing(self, later: Moment) -> (Value, usize) {
        let (reply, reads, next) = self.reply(later);
        assert_eq!(next, StateDiff::default(), "after {reply}");
        (reply, reads)
    }
}

fn text(reply: &Value) -> &str {
    reply[STATE_TEXT_FIELD].as_str().unwrap()
}

/// The reply names the ruler, and nothing of a menu.
fn assert_only_the_ruler(reply: &Value) {
    assert_eq!(reply["state_report"], "diff", "{reply}");
    let lines: Vec<_> = text(reply).lines().collect();
    assert_eq!(lines.len(), 1, "{reply}");
    assert!(
        lines[0].starts_with("+ ") && lines[0].ends_with(" ruler"),
        "{reply}"
    );
}

/// The command changes the window at once, a read later and several reads
/// later, and its menu closes before that, with it and after it.
#[test]
fn a_command_is_reported_by_what_it_did_to_the_window() {
    for effect_at in [0, 1, 5] {
        for closed_at in [0, 1, effect_at, effect_at + 1, 20] {
            for fronted in [true, false] {
                let script = (0..=20)
                    .map(|read| Moment {
                        view_open: read < closed_at,
                        ruler: read >= effect_at,
                        ..CLOSED
                    })
                    .collect();
                let (reply, reads) = Press {
                    fronted,
                    ..Press::new(SHOW_RULER, script)
                }
                .reply_then_nothing(Moment {
                    ruler: true,
                    ..CLOSED
                });
                assert_only_the_ruler(&reply);
                assert_eq!(
                    reads,
                    effect_at + 2,
                    "the wait ends once the window has stopped changing"
                );
            }
        }
    }
}

/// The application rebuilds its Help menu as it comes to the front, long before
/// the command shows what it did.
#[test]
fn a_rebuilt_menu_is_neither_the_effect_nor_worth_a_word() {
    let rebuilt = Moment {
        help: Help::Rebuilt,
        ..CLOSED
    };
    let ruler = Moment {
        ruler: true,
        ..rebuilt
    };
    for fronted in [true, false] {
        let script = vec![OPEN, rebuilt, rebuilt, rebuilt, rebuilt, ruler];
        let (reply, reads) = Press {
            fronted,
            ..Press::new(SHOW_RULER, script)
        }
        .reply_then_nothing(ruler);
        assert_only_the_ruler(&reply);
        assert_eq!(
            reads, 7,
            "the wait ends once the window has stopped changing"
        );

        let (reply, _) = Press {
            fronted,
            bound: SHORT,
            ..Press::new(SHOW_RULER, vec![rebuilt])
        }
        .reply_then_nothing(rebuilt);
        assert_eq!(text(&reply), CHANGE_UNCONFIRMED, "{reply}");
    }
}

/// Of the other menus, a rebuilt one with the same items and one more says
/// nothing. An item that says something else is named, but only when the
/// window shows no change.
#[test]
fn what_really_changed_in_another_menu_is_named_last() {
    let before = Moment {
        help: Help::Open("Editor Help"),
        ..CLOSED
    };
    for (help, named) in [
        (Help::OpenRebuilt("Editor Help"), false),
        (Help::Open("Editor Guide"), true),
        (Help::OpenRebuilt("Editor Guide"), true),
    ] {
        let after = Moment { help, ..CLOSED };
        let press = |bound, script| Press {
            before,
            fronted: false,
            bound,
            ..Press::new(SHOW_RULER, script)
        };
        let began = Instant::now();
        let (reply, _) = press(SHORT, vec![after]).reply_then_nothing(after);
        // How many reads fit in depends on the computer.
        assert!(began.elapsed() >= SHORT, "it doesn't end the wait");
        if named {
            assert!(text(&reply).contains("menu item Editor Guide\n"), "{reply}");
            assert!(!text(&reply).contains(MORE_MAY_FOLLOW), "{reply}");
        } else {
            assert_eq!(text(&reply), CHANGE_UNCONFIRMED, "{reply}");
        }

        let ruler = Moment {
            ruler: true,
            ..after
        };
        let (reply, _) = press(LONG, vec![after, after, ruler]).reply_then_nothing(ruler);
        assert_only_the_ruler(&reply);
    }
}

/// The menu was open before the press, from an earlier press on its title.
#[test]
fn a_menu_the_agent_opened_before_does_not_count_when_it_closes() {
    let ruler = Moment {
        ruler: true,
        ..CLOSED
    };
    for script in [
        vec![OPEN, CLOSED, CLOSED, ruler],
        vec![Moment {
            ruler: true,
            ..OPEN
        }],
    ] {
        let (reply, _) = Press {
            before: OPEN,
            fronted: false,
            ..Press::new(SHOW_RULER, script)
        }
        .reply_then_nothing(ruler);
        assert_only_the_ruler(&reply);
    }
}

#[test]
fn a_command_that_changes_only_its_own_title_or_check_mark_is_a_change() {
    for changed in [
        Moment {
            item: "Hide Ruler",
            ..CLOSED
        },
        Moment {
            checked: true,
            ..CLOSED
        },
    ] {
        for open in [false, true] {
            let (reply, reads) = Press::new(
                SHOW_RULER,
                vec![Moment {
                    view_open: open,
                    ..changed
                }],
            )
            .reply_then_nothing(changed);
            assert_eq!(text(&reply), PRESSED_ELEMENT_CHANGED, "{reply}");
            assert_eq!(reads, 2, "it ends the wait like any other redraw");
        }
        // The window follows a frame later.
        let ruler = Moment {
            ruler: true,
            ..changed
        };
        let (reply, _) = Press::new(SHOW_RULER, vec![changed, ruler]).reply_then_nothing(ruler);
        assert_eq!(reply["state_report"], "diff", "{reply}");
        assert!(text(&reply).contains(" ruler\n"), "{reply}");
        assert!(text(&reply).ends_with(PRESSED_ELEMENT_CHANGED), "{reply}");
    }
}

#[test]
fn a_command_that_changes_nothing_is_confirmed_only_once_its_menu_is_closed() {
    for (script, expected) in [
        (vec![OPEN, CLOSED], NO_CHANGE_SEEN),
        (vec![CLOSED], NO_CHANGE_SEEN),
        (vec![OPEN], CHANGE_UNCONFIRMED),
    ] {
        for fronted in [true, false] {
            let (reply, _) = Press {
                bound: SHORT,
                fronted,
                ..Press::new(SHOW_RULER, script.clone())
            }
            .reply_then_nothing(CLOSED);
            assert_eq!(text(&reply), expected, "{reply}");
        }
    }
}

/// In front, the last read has only what is left of the wait. The whole read
/// before it still says what is known.
#[test]
fn a_last_read_cut_short_leaves_the_whole_read_before_it() {
    let cut_short = Moment {
        cut_short: true,
        ..CLOSED
    };
    let ruler = Moment {
        ruler: true,
        ..OPEN
    };
    let (reply, _) =
        Press::new(SHOW_RULER, vec![OPEN, CLOSED, cut_short]).reply_then_nothing(CLOSED);
    assert_eq!(text(&reply), CHANGE_UNCONFIRMED, "{reply}");
    let (mut reply, _) =
        Press::new(SHOW_RULER, vec![ruler, cut_short]).reply_then_nothing(Moment {
            ruler: true,
            ..CLOSED
        });
    // Nothing showed that the application had finished, so the reply says so.
    let shown = text(&reply)
        .strip_suffix(MORE_MAY_FOLLOW)
        .expect("a cut read")
        .to_owned();
    reply[STATE_TEXT_FIELD] = json!(shown);
    assert_only_the_ruler(&reply);
}

#[test]
fn a_command_in_a_submenu_leaves_out_both_menus() {
    let both = Moment {
        find_open: true,
        ..OPEN
    };
    let ruler = Moment {
        ruler: true,
        ..CLOSED
    };
    for script in [
        vec![both, OPEN, CLOSED, ruler],
        vec![
            both,
            Moment {
                ruler: true,
                ..both
            },
        ],
    ] {
        let (reply, _) = Press::new(FIND_NEXT, script).reply_then_nothing(ruler);
        assert_only_the_ruler(&reply);
    }
}

/// A submenu is what the press on its item opened. In front, the run then
/// closes it with the rest; in the background it stays open.
#[test]
fn an_item_that_opens_a_submenu_reports_the_submenu() {
    let opened = Moment {
        find_open: true,
        ..OPEN
    };
    for (fronted, before, later) in [
        (true, CLOSED, CLOSED),
        (false, OPEN, opened),
        (false, CLOSED, opened),
    ] {
        let (reply, _) = Press {
            fronted,
            before,
            ..Press::new(FIND, vec![before, opened])
        }
        .reply_then_nothing(later);
        assert_eq!(reply["state_report"], "filtered_state", "{reply}");
        assert!(text(&reply).starts_with("Opened menu:\n"), "{reply}");
        assert!(text(&reply).contains("Find Next"), "{reply}");
        assert!(!text(&reply).contains("Ruler"), "{reply}");
    }
}

#[test]
fn a_press_on_a_menu_title_still_reports_the_opened_menu() {
    let (reply, _) = Press {
        fronted: false,
        ..Press::new(VIEW, vec![OPEN])
    }
    .reply_then_nothing(OPEN);
    assert!(text(&reply).starts_with("Opened menu:\n"), "{reply}");
    assert!(text(&reply).contains("Show Ruler"), "{reply}");
}

/// The items of a pop-up button are new to the tree when it opens, so they are
/// reported as added. Choosing one changes the button, and the menu goes.
#[test]
fn a_pop_up_button_reports_its_items_and_then_its_choice() {
    let popup = Moment {
        popup_open: true,
        ..CLOSED
    };
    let (reply, _) = Press {
        fronted: false,
        ..Press::new(POPUP, vec![popup])
    }
    .reply_then_nothing(popup);
    assert!(text(&reply).contains("Large"), "{reply}");

    let chosen = Moment {
        size: "Large",
        ..CLOSED
    };
    for script in [
        vec![popup, CLOSED, chosen],
        // The menu is still in the last read.
        vec![Moment {
            size: "Large",
            ..popup
        }],
    ] {
        let (reply, _) = Press {
            before: popup,
            fronted: false,
            ..Press::new(LARGE, script)
        }
        .reply_then_nothing(chosen);
        assert_eq!(text(&reply).lines().count(), 1, "{reply}");
        assert!(text(&reply).starts_with("~ "), "{reply}");
        assert!(text(&reply).contains("Size | Large"), "{reply}");
    }
}

/// Such a menu may not say whether it is open, and its items may leave the
/// tree when it closes.
#[test]
fn items_directly_beneath_a_title_are_left_out_too() {
    let ruler = Moment {
        ruler: true,
        ..CLOSED
    };
    for shape in [Shape::WithoutMenus, Shape::Linux] {
        for script in [
            vec![OPEN, CLOSED, ruler],
            vec![Moment {
                ruler: true,
                ..OPEN
            }],
        ] {
            let (reply, _) = Press {
                before: OPEN,
                shape,
                fronted: false,
                ..Press::new(SHOW_RULER, script)
            }
            .reply_then_nothing(ruler);
            assert_only_the_ruler(&reply);
        }
    }
}

/// An item that stays in the tree when its menu closes has a line to show.
#[test]
fn a_changed_item_of_a_closed_linux_menu_is_shown() {
    let changed = Moment {
        item: "Hide Ruler",
        ..CLOSED
    };
    let (reply, _) = Press {
        before: OPEN,
        shape: Shape::Linux,
        fronted: false,
        ..Press::new(SHOW_RULER, vec![OPEN, changed])
    }
    .reply_then_nothing(changed);
    assert_eq!(text(&reply).lines().count(), 1, "{reply}");
    assert!(text(&reply).starts_with("~ "), "{reply}");
    assert!(text(&reply).contains("Hide Ruler"), "{reply}");
}

/// The next read adopts only the closing: a menu that it shows open was opened
/// again.
#[test]
fn a_menu_that_opens_again_is_a_change() {
    let ruler = Moment {
        ruler: true,
        ..OPEN
    };
    let (reply, _, next) = Press::new(SHOW_RULER, vec![ruler]).reply(ruler);
    assert_only_the_ruler(&reply);
    assert_eq!(next.changed.len(), 2, "the title and its menu: {next:?}");
}
