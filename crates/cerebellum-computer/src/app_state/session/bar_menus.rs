//! The menus of the menu bar before and after a press on a menu item.
//!
//! An application may rebuild a menu at any time: TextEdit makes a new Help
//! menu whenever it comes to the front. The new menu has new elements, so
//! every one of them reads as added and every old one as removed, although
//! nothing a person would notice has changed. So menus are compared by where
//! they are and by what their items say, not by which elements they are.

use super::*;

/// One element of a menu bar: the bar itself, a title, a menu or an item.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BarElement {
    /// The element directly above it; `None` for the menu bar.
    above: Option<u64>,
    /// [`menu_item_line`] of it.
    line: String,
    open: bool,
}

/// Every element of the menu bar that the last read holds or, for the items
/// of a menu that is closed now, an earlier one, by its number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct BarMenus(BTreeMap<u64, BarElement>);

/// Between the lines that make up a place: a character no application has a
/// reason to put into a title.
const BENEATH: char = '\u{1}';

impl BarMenus {
    pub(super) fn of(session: &Session) -> Self {
        Self(
            session
                .entries
                .values()
                // A session-ending item is never named, so it is never compared.
                .filter(|entry| entry.in_baseline && !entry.refusing)
                .filter_map(|entry| {
                    Some((
                        entry.number,
                        BarElement {
                            above: entry.bar_place?.above,
                            line: entry.menu_line.clone()?,
                            open: entry.open_menu && !entry.menu_closed,
                        },
                    ))
                })
                .collect(),
        )
    }

    pub(super) fn holds(&self, number: u64) -> bool {
        self.0.contains_key(&number)
    }

    pub(super) fn has_bar(&self) -> bool {
        self.0.values().any(|element| element.above.is_none())
    }

    /// Where an element is: its own line and the lines of everything above it.
    fn place(&self, number: u64) -> Option<String> {
        let element = self.0.get(&number)?;
        Some(match element.above.and_then(|above| self.place(above)) {
            Some(above) => format!("{above}{BENEATH}{}", element.line),
            None => element.line.clone(),
        })
    }

    /// The places of the menus that `pressed` holds elements of, each named by
    /// its title.
    pub(super) fn titles(&self, pressed: impl IntoIterator<Item = u64>) -> HashSet<String> {
        pressed
            .into_iter()
            .filter(|number| {
                self.0
                    .get(number)
                    .and_then(|element| self.0.get(&element.above?))
                    .is_some_and(|above| above.above.is_none())
            })
            .filter_map(|number| self.place(number))
            .collect()
    }

    /// What is worth a word between `self` and `now`, apart from the menus with
    /// the titles `apart`: a title that is new or gone, an item that says
    /// something else, a menu that was opened.
    ///
    /// A menu whose items are all still in it, or were all in it before, says
    /// the same as it did, whether it is the same element or a rebuilt one. The
    /// items of a closed menu are often unknown, and then nothing shows that
    /// they changed.
    pub(super) fn changes(&self, now: &Self, apart: &HashSet<String>) -> BarChanges {
        let (before, after) = (Level::of(self), Level::of(now));
        let mut changes = BarChanges::default();
        for number in self.0.keys().chain(now.0.keys()).collect::<BTreeSet<_>>() {
            let (was, is) = (self.0.get(number), now.0.get(number));
            let place = if is.is_some() { now } else { self }.place(*number);
            if place.is_some_and(|place| {
                apart.iter().any(|title| {
                    place
                        .strip_prefix(title.as_str())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with(BENEATH))
                })
            }) {
                continue;
            }
            match (was, is) {
                (Some(was), Some(is)) => {
                    if was.line != is.line || is.open && !was.open {
                        changes.changed.push(*number);
                    }
                }
                (None, Some(is))
                    if is.open && !before.open.contains(&now.place(*number))
                        || !before.says(&after, now, is) =>
                {
                    changes.added.push(*number);
                }
                (Some(was), None) if !after.says(&before, self, was) => {
                    changes.removed.push(*number);
                }
                _ => {}
            }
        }
        changes
    }
}

/// The numbers of the elements worth a word.
#[derive(Debug, Default)]
pub(super) struct BarChanges {
    pub(super) changed: Vec<u64>,
    pub(super) added: Vec<u64>,
    pub(super) removed: Vec<u64>,
}

/// The lines directly beneath each place of a menu bar.
struct Level<'a> {
    beneath: HashMap<Option<String>, HashSet<&'a str>>,
    /// The places of the menus that are open.
    open: HashSet<Option<String>>,
}

impl<'a> Level<'a> {
    fn of(menus: &'a BarMenus) -> Self {
        let mut beneath: HashMap<_, HashSet<&str>> = HashMap::new();
        for (number, element) in &menus.0 {
            beneath
                .entry(element.above.and_then(|above| menus.place(above)))
                .or_default()
                .insert(&element.line);
            // Known to be there, even when nothing beneath it is.
            beneath.entry(menus.place(*number)).or_default();
        }
        let open = menus
            .0
            .iter()
            .filter(|(_, element)| element.open)
            .map(|(number, _)| menus.place(*number))
            .collect();
        Self { beneath, open }
    }

    /// Whether this side says the same about `element`, which only the other
    /// side has: it holds the line in the same place, or the menu there differs
    /// only in having more items or fewer.
    fn says(&self, other: &Self, holder: &BarMenus, element: &BarElement) -> bool {
        let place = element.above.and_then(|above| holder.place(above));
        let (Some(here), Some(there)) = (self.beneath.get(&place), other.beneath.get(&place))
        else {
            return false;
        };
        // The bar holds titles. One more or one fewer is a change of its own.
        let holds_titles = element
            .above
            .and_then(|above| holder.0.get(&above))
            .is_none_or(|above| above.above.is_none());
        here.contains(element.line.as_str())
            || !holds_titles && (here.is_subset(there) || there.is_subset(here))
    }
}
