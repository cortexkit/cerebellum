//! What a press on an item inside a menu changed, apart from that menu itself.
//!
//! Such a press comes with a menu that opens, or was open, and then closes.
//! None of that is what the command did, so the menu that holds the item is
//! left out: out of the wait for an effect, out of what the reply reports, and
//! out of what the next read is compared with. The menu is everything beneath
//! the outermost menu or menu title that holds the item, and that title.
//!
//! Two things in there do count. The item itself, when what it says has
//! changed: its title, its value or its check mark, but not whether it is
//! highlighted or enabled, which only follows its menu. And the submenu that a
//! press on the item opened.
//!
//! The other menus of the menu bar are not what the wait is for either. An
//! application rebuilds some of them by itself, TextEdit its Help menu whenever
//! it comes to the front. What really changed in them is reported only when
//! there is nothing else to report.

use super::bar_menus::BarMenus;
use super::*;

/// Whether a role is a menu, a menu's title or an item of a menu. A Linux
/// application calls both a menu and its title `menu`.
pub(super) fn is_menu_part(role: &str) -> bool {
    matches!(
        role,
        "AXMenu" | "AXMenuItem" | "AXMenuBarItem" | "menu" | "popup menu"
    )
}

/// Whether the element says that its menu is open.
pub(super) fn shows_open_menu(element: &RawElement) -> bool {
    match element.role.as_deref() {
        Some("AXMenu" | "popup menu") => element.menu_visible,
        Some("AXMenuBarItem" | "menu") => element.selected || element.expanded == Some(true),
        _ => false,
    }
}

/// A menu item's line without the states that follow its menu: an item is
/// highlighted and has the focus only while the menu is open, and many
/// applications enable it only then.
pub fn menu_item_line(element: &RawElement) -> String {
    let mut description = describe(element);
    // For a Linux submenu, `selected` is what says that it is open.
    let submenu = element.role.as_deref() == Some("menu");
    description.markers.retain(|marker| match *marker {
        "disabled" | "focused" => false,
        "selected" => submenu,
        _ => true,
    });
    description.signature()
}

/// An item inside a menu that is about to be pressed, or just was, as the
/// session knew it before.
#[derive(Debug, Clone)]
pub struct MenuPress {
    item: u64,
    top: u64,
    /// [`menu_item_line`] of the item before the press.
    pub line: String,
    /// The menu bar before the press.
    bar: BarMenus,
}

/// One read after a press on a menu item, seen without the item's menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuPressRead {
    /// Something outside every menu of the menu bar, and outside the pressed
    /// item's menu, differs from the baseline.
    pub differs: bool,
    /// Something in another menu of the menu bar differs from the baseline.
    pub menus_differ: bool,
    /// Every element that `differs` is about with its line, in reading order.
    pub lines: Vec<(u64, String)>,
    /// [`menu_item_line`] of the pressed item, when the read reached it.
    pub item_line: Option<String>,
    /// The menu is open.
    pub open: bool,
    /// The submenu that belongs to the pressed item is open.
    pub submenu_open: bool,
    /// Every element that made `differs` or `menus_differ` true.
    #[cfg(feature = "desk-probe")]
    pub differences: Vec<BesideDifference>,
}

/// One element outside the pressed item's menu that a read shows differently
/// from the baseline, for the desk probe's log. It holds text of the
/// application, so only a probe with a document of its own may ask for it.
#[cfg(feature = "desk-probe")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BesideDifference {
    /// The element's id, once a read numbered it.
    pub id: Option<String>,
    /// Its line in the baseline; `None` when it is new.
    pub before: Option<String>,
    /// Its line in this read; `None` when it is gone.
    pub now: Option<String>,
    /// The outermost menu, or menu title, that held it in the baseline.
    pub menu: Option<String>,
    /// It is a session-ending item, which no reply names.
    pub refusing: bool,
}

struct Look<'a> {
    #[cfg(feature = "desk-probe")]
    tag: &'a str,
    session: &'a Session,
    press: &'a MenuPress,
    seen: HashSet<u64>,
    closed_menus: HashSet<u64>,
    has_menu_bar: bool,
    read: MenuPressRead,
}

/// Which part of the application a look is in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// What the look is about.
    Beside,
    /// The menu bar, except for the pressed item's menu.
    MenuBar,
    PressedMenu,
}

impl Look<'_> {
    fn node(&mut self, element: &RawElement, mut part: Part) {
        let number = self.session.find(&element.handle);
        if let Some(number) = number {
            self.seen.insert(number);
            if element.closed_menu_children > 0 {
                self.closed_menus.insert(number);
            }
        }
        if number == Some(self.press.item) {
            self.read.item_line = Some(menu_item_line(element));
            for child in &element.children {
                let opened = is_open_menu(child);
                self.read.submenu_open |= opened;
                self.node(
                    child,
                    if opened {
                        Part::Beside
                    } else {
                        Part::PressedMenu
                    },
                );
            }
            return;
        }
        if part == Part::Beside && element_role(element) == "AXMenuBar" {
            self.has_menu_bar = true;
            part = Part::MenuBar;
        }
        if number == Some(self.press.top) {
            part = Part::PressedMenu;
            self.read.open |= shows_open_menu(element) || element.children.iter().any(is_open_menu);
        }
        if part != Part::PressedMenu {
            let signature = element_signature(element);
            let differs = number.is_none_or(|number| {
                let entry = &self.session.entries[&number];
                !entry.in_baseline || entry.differs_from(element, &signature)
            });
            if part == Part::MenuBar {
                self.read.menus_differ |= differs;
            } else {
                self.read.differs |= differs;
            }
            #[cfg(feature = "desk-probe")]
            if differs {
                let entry = number.map(|number| &self.session.entries[&number]);
                self.read.differences.push(BesideDifference {
                    id: number.map(|number| session_element_id(self.tag, number)),
                    before: entry
                        .filter(|entry| entry.in_baseline)
                        .map(|entry| entry.signature.clone()),
                    now: Some(signature.clone()),
                    menu: entry
                        .and_then(|entry| entry.menu_top)
                        .map(|top| session_element_id(self.tag, top)),
                    refusing: entry.is_some_and(|entry| entry.refusing),
                });
            }
            if part == Part::Beside {
                self.read
                    .lines
                    .push((element.handle.identity_hash(), signature));
            }
        }
        for child in &element.children {
            self.node(child, part);
        }
    }
}

fn element_role(element: &RawElement) -> &str {
    element.role.as_deref().unwrap_or("")
}

fn is_open_menu(element: &RawElement) -> bool {
    element_role(element) == "AXMenu" && shows_open_menu(element)
}

fn find<'a>(nodes: &'a [ObservedNode], id: &str) -> Option<&'a ObservedNode> {
    nodes.iter().find_map(|node| {
        if node.element_id.as_deref() == Some(id) {
            Some(node)
        } else {
            find(&node.children, id)
        }
    })
}

fn collect_ids(node: &ObservedNode, ids: &mut HashSet<String>) {
    ids.extend(node.element_id.clone());
    for child in &node.children {
        collect_ids(child, ids);
    }
}

/// Show a menu, and every menu beneath it, as closed.
fn close(nodes: &mut [ObservedNode], top: &str, inside: bool) {
    for node in nodes {
        let inside = inside || node.element_id.as_deref() == Some(top);
        if inside {
            node.menu_open = false;
            node.description
                .markers
                .retain(|marker| !matches!(*marker, "selected" | "focused" | "expanded"));
        }
        close(&mut node.children, top, inside);
    }
}

impl AppStateSessions {
    /// The press on `element_id`, when the element is an item inside a menu.
    /// `None` for every other element, a menu's title and a pop-up button
    /// among them: what those open is what the press did.
    pub fn menu_press(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        element_id: &str,
    ) -> Option<MenuPress> {
        let (_, item) = parse_element_id(element_id)?;
        let state = self.lock();
        let key = SessionKey::new(conversation_key, target);
        let entry = state.sessions.get(&key)?.entries.get(&item)?;
        Some(MenuPress {
            item,
            top: entry.menu_top?,
            line: entry.menu_line.clone()?,
            bar: BarMenus::of(&state.sessions[&key]),
        })
    }

    /// Compare a read with the baseline without moving it, as
    /// [`Self::differs_from_baseline`] does, but without the pressed item's
    /// menu and with the rest of the menu bar apart.
    pub fn look_beside_menu(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        read: &RawAppState,
        press: &MenuPress,
    ) -> MenuPressRead {
        let state = self.lock();
        let nothing = MenuPressRead {
            differs: true,
            menus_differ: false,
            lines: Vec::new(),
            item_line: None,
            open: false,
            submenu_open: false,
            #[cfg(feature = "desk-probe")]
            differences: Vec::new(),
        };
        let Some(session) = state
            .sessions
            .get(&SessionKey::new(conversation_key, target))
        else {
            return nothing;
        };
        let mut look = Look {
            #[cfg(feature = "desk-probe")]
            tag: &self.run_tag,
            session,
            press,
            seen: HashSet::new(),
            closed_menus: HashSet::new(),
            has_menu_bar: false,
            read: MenuPressRead {
                differs: false,
                ..nothing
            },
        };
        for root in &read.roots {
            look.node(root, Part::Beside);
        }
        let Look {
            seen,
            closed_menus,
            has_menu_bar,
            read: mut beside,
            ..
        } = look;
        let gone = |entry: &&Entry| {
            entry.in_baseline
                && !entry.menu_closed
                && entry.number != press.top
                && entry.menu_top != Some(press.top)
                && !seen.contains(&entry.number)
                && !entry
                    .menu_ancestors
                    .iter()
                    .any(|menu| closed_menus.contains(menu))
        };
        // A menu bar that comes or goes as a whole is no matter of its menus.
        let had_menu_bar = session
            .entries
            .values()
            .any(|entry| entry.in_baseline && entry.is_menu_bar());
        beside.differs |= has_menu_bar && !had_menu_bar;
        if read.is_complete() {
            beside.differs |= had_menu_bar && !has_menu_bar;
            for entry in session.entries.values().filter(gone) {
                if entry.bar_place.is_some() {
                    beside.menus_differ = true;
                } else {
                    beside.differs = true;
                }
            }
            #[cfg(feature = "desk-probe")]
            beside
                .differences
                .extend(session.entries.values().filter(gone).map(|entry| {
                    BesideDifference {
                        id: Some(session_element_id(&self.run_tag, entry.number)),
                        before: Some(entry.signature.clone()),
                        now: None,
                        menu: entry
                            .menu_top
                            .map(|top| session_element_id(&self.run_tag, top)),
                        refusing: entry.refusing,
                    }
                }));
        }
        beside
            .lines
            .push((read.unreadable_subtrees as u64, String::new()));
        beside
    }

    /// Make a read after a press on a menu item the baseline, and report what
    /// changed apart from the item's menu. `item_line` is what the item says
    /// now, where that could be read.
    ///
    /// What changed in the other menus of the menu bar since `press` was taken
    /// is reported only when nothing else changed, and a menu that was only
    /// rebuilt never is. The baseline has all of it either way.
    ///
    /// `closes` says that the menu is closed once the press is over, even if
    /// this read still shows it open: the baseline then has it closed. A menu
    /// that stays open, for the submenu the press opened, stays open in the
    /// baseline.
    pub fn observe_menu_press(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        read: &RawAppState,
        press: &MenuPress,
        item_line: Option<&str>,
        closes: bool,
    ) -> SessionRead {
        let before = self.latest(conversation_key, target);
        let mut observed = self.observe(conversation_key, target, read);
        let mut state = self.lock();
        let Some(session) = state
            .sessions
            .get_mut(&SessionKey::new(conversation_key, target))
        else {
            return observed;
        };
        let id = |number| session_element_id(&self.run_tag, number);
        let item_id = id(press.item);
        let top_id = id(press.top);
        let mut submenu = HashSet::new();
        if let Some(item) = find(&observed.roots, &item_id) {
            for child in item.children.iter().filter(|child| {
                child.menu_open && child.description.role.as_deref() == Some("AXMenu")
            }) {
                collect_ids(child, &mut submenu);
            }
        }
        let mut baseline_roots = observed.roots.clone();
        if closes {
            close(&mut baseline_roots, &top_id, false);
            if submenu.is_empty() {
                observed.roots = baseline_roots.clone();
            }
        }
        // An item in a menu that is closed by now has no line to point at.
        let item_shown = item_line.is_some_and(|line| line != press.line)
            && element_lines(&observed.roots).contains_key(&item_id);
        let mut left_out = HashSet::new();
        for entry in session.entries.values_mut() {
            if entry.number != press.top && entry.menu_top != Some(press.top) {
                continue;
            }
            entry.menu_closed |= closes;
            let entry_id = id(entry.number);
            if entry.number == press.item {
                if let Some(line) = item_line {
                    entry.menu_line = Some(line.to_owned());
                }
                if item_shown {
                    continue;
                }
            }
            let in_submenu = submenu.contains(&entry_id);
            if closes || !in_submenu {
                session.pressed_menus.insert(entry.number);
            }
            if !in_submenu {
                left_out.insert(entry_id);
            }
        }
        for ids in [
            &mut observed.diff.changed,
            &mut observed.diff.added,
            &mut observed.diff.removed,
        ] {
            ids.retain(|id| !left_out.contains(id));
        }
        if closes
            && observed
                .focused_element_id
                .as_ref()
                .is_some_and(|focused| left_out.contains(focused))
        {
            observed.focused_element_id = None;
        }
        let item_changed = item_line.is_some_and(|line| line != press.line);
        session.pressed_item_changed |= item_changed;
        report_menus_last(
            &mut observed,
            session,
            &self.run_tag,
            &press.bar,
            |entry| entry.number == press.top || entry.menu_top == Some(press.top),
            &press.bar.titles([press.top]),
            item_changed,
        );
        observed.replacement = before
            .is_some_and(|before| mostly_replaced(&before.roots, &observed.roots, &observed.diff));
        session.latest = Some(SessionRead {
            roots: baseline_roots,
            ..observed.clone()
        });
        observed
    }

    /// The conversation's last read, from which a batch of presses reports its
    /// changes with [`Self::changes_since`].
    pub fn latest_before_batch(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
    ) -> Option<SessionRead> {
        let mut state = self.lock();
        let session = state
            .sessions
            .get_mut(&SessionKey::new(conversation_key, target))?;
        session.pressed_menus.clear();
        session.pressed_item_changed = false;
        session.batch_menus = BarMenus::of(session);
        session.latest.clone()
    }

    /// `after` with everything that changed since `before`, the read from
    /// [`Self::latest_before_batch`], apart from the menus that held an item
    /// the batch pressed.
    pub fn changes_since(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        before: &SessionRead,
        after: SessionRead,
    ) -> SessionRead {
        let state = self.lock();
        let Some(session) = state
            .sessions
            .get(&SessionKey::new(conversation_key, target))
        else {
            return after.compared_with(before, &HashSet::new());
        };
        let menus = session
            .pressed_menus
            .iter()
            .map(|number| session_element_id(&self.run_tag, *number))
            .collect();
        let mut after = after.compared_with(before, &menus);
        if !session.pressed_menus.is_empty() {
            report_menus_last(
                &mut after,
                session,
                &self.run_tag,
                &session.batch_menus,
                |entry| {
                    entry
                        .menu_top
                        .is_some_and(|top| session.pressed_menus.contains(&top))
                },
                &session
                    .batch_menus
                    .titles(session.pressed_menus.iter().copied()),
                session.pressed_item_changed,
            );
        }
        after
    }
}

/// Take the menu bar out of a report. What changed in it since `before` is put
/// back only when the report has nothing else, `item_changed` included, which
/// says that a pressed item says something else than before.
///
/// An element that `keep` names, or that is in one of the pressed menus with
/// the titles `apart`, was already decided on: what is still in the report
/// belongs there.
fn report_menus_last(
    report: &mut SessionRead,
    session: &Session,
    run_tag: &str,
    before: &BarMenus,
    keep: impl Fn(&Entry) -> bool,
    apart: &HashSet<String>,
    item_changed: bool,
) {
    let now = BarMenus::of(session);
    // A menu bar that comes or goes as a whole is reported like any element.
    let same_bar = before.has_bar() == now.has_bar();
    let diff = &mut report.diff;
    for ids in [&mut diff.changed, &mut diff.added, &mut diff.removed] {
        ids.retain(|id| {
            let Some((_, number)) = parse_element_id(id) else {
                return true;
            };
            match session.entries.get(&number) {
                Some(entry) if entry.bar_place.is_some() => {
                    keep(entry) || entry.is_menu_bar() && !same_bar
                }
                // One that is long gone from the session.
                None => !before.holds(number),
                Some(_) => true,
            }
        });
    }
    if item_changed || *diff != StateDiff::default() {
        return;
    }
    let ids = |numbers: Vec<u64>| {
        numbers
            .into_iter()
            .map(|number| session_element_id(run_tag, number))
            .collect()
    };
    let changes = before.changes(&now, apart);
    *diff = StateDiff {
        changed: ids(changes.changed),
        added: ids(changes.added),
        removed: ids(changes.removed),
    };
    // A closed menu shows no items, so an item in one could not be named. A
    // menu that is itself in `changed` would then read as opened by the press.
    let items = diff.added.iter().chain(&diff.changed).cloned().collect();
    open_above(&mut report.roots, &items, &diff.changed);
}

/// Show the menus above the elements `items` as open, except those in `not`.
/// Returns whether any of `items` is in `nodes`.
fn open_above(nodes: &mut [ObservedNode], items: &HashSet<String>, not: &[String]) -> bool {
    let mut any = false;
    for node in nodes {
        let below = open_above(&mut node.children, items, not);
        node.menu_open |= below && node.element_id.as_ref().is_none_or(|id| !not.contains(id));
        any |= below
            || node
                .element_id
                .as_ref()
                .is_some_and(|id| items.contains(id));
    }
    any
}
