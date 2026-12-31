use super::{
    is_actionable, is_wrapper, render_with_presentation, size_text, AxRecord, NodeFacts,
    RenderInput, RenderedState, Tree, OUTLINE_NAME_CHARS,
};
use cerebellum_computer::app_state::render::MAX_DIFF_BYTES;
use cerebellum_core::action_result_line::Line as ResultLine;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;
use std::sync::Arc;

const REPLACEMENT: &str = "State replaced:\n";
const CURRENT: &str = "Current state:\n";
const TRUNCATED: &str = "… more changes not shown: the diff stops at 4 KB";
#[doc(hidden)]
pub const NO_CHANGE: &str = "No change seen since the last read.\n";
#[doc(hidden)]
pub const SETTLEMENT_UNCONFIRMED: &str =
    "Settlement was not confirmed; the page may still be changing.";

/// Every element of one read, folded ones included, reduced to what a later
/// comparison needs. Each retained snapshot keeps one of these, so it holds a
/// few numbers per element and never the page's text.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct Outline {
    loader: String,
    marks: Box<[Mark]>,
    incomplete: bool,
}

#[derive(Debug, Clone, Copy)]
struct Mark {
    /// Hash of the element's ref, which names the same element in every read
    /// of one document. `None` for an element without a ref; its text is then
    /// the only thing that identifies it.
    id: Option<NonZeroU64>,
    /// Hash of the element's printed line, taken after values are withheld.
    /// `None` for an unlabelled wrapper, whose line says nothing about the
    /// page: reporting it would only tell that the layout was nested anew.
    text: Option<NonZeroU64>,
    /// Hash of the element's states, so a control that became enabled is told
    /// apart from one whose label changed.
    states: u32,
    /// Position of the parent's mark plus one; zero at the top of the page.
    parent: u32,
}

fn fingerprint(value: impl Hash) -> NonZeroU64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    NonZeroU64::new(hasher.finish()).unwrap_or(NonZeroU64::MIN)
}

/// One element in the order a snapshot lists it. Parents precede children.
struct Row {
    node: usize,
    parent: Option<usize>,
    text: String,
}

fn rows(tree: &Tree<'_>) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    let mut pending = vec![(None, 0)];
    while let Some((parent, node)) = pending.pop() {
        // The page itself is the snapshot's header, not a line.
        let own = (node != 0).then(|| {
            rows.push(Row {
                node,
                parent,
                text: tree.element_text(node, tree.name_chars(node)),
            });
            rows.len() - 1
        });
        let mut kids = tree.kids[node].clone();
        if node == 0
            || (tree.has_landmark_below[node]
                && is_wrapper(tree.role(node))
                && tree.names[node].is_empty())
        {
            // Keep the snapshot's reading order: a modal dialog, then the
            // main content, then the navigation around it.
            kids.sort_by_key(|&kid| (!tree.modal_roots.contains(&kid), tree.class[kid]));
        }
        pending.extend(kids.into_iter().rev().map(|kid| (own, kid)));
    }
    rows
}

impl Outline {
    #[doc(hidden)]
    pub fn capture(
        records: &[AxRecord],
        facts: &HashMap<String, NodeFacts>,
        loader: &str,
        incomplete: bool,
    ) -> Arc<Self> {
        // The comparison uses the same masking even when a prior snapshot
        // exposed its records in a different mode.
        let tree = Tree::build(records, facts);
        Self::of(&tree, &rows(&tree), loader, incomplete)
    }

    fn of(tree: &Tree<'_>, rows: &[Row], loader: &str, incomplete: bool) -> Arc<Self> {
        let marks = rows
            .iter()
            .map(|row| {
                let states = tree
                    .facts(row.node)
                    .map_or(&[][..], |facts| facts.states.as_slice());
                let bare = is_wrapper(tree.role(row.node))
                    && tree.names[row.node].is_empty()
                    && states.is_empty();
                Mark {
                    id: tree.reference(row.node).map(fingerprint),
                    text: (!bare).then(|| fingerprint(&row.text)),
                    states: fingerprint(states).get() as u32,
                    parent: row.parent.map_or(0, |parent| {
                        u32::try_from(parent + 1).expect("a capture holds few elements")
                    }),
                }
            })
            .collect();
        Arc::new(Self {
            loader: loader.to_owned(),
            marks,
            incomplete,
        })
    }
}

#[doc(hidden)]
pub struct Readback {
    #[doc(hidden)]
    pub before: Option<Arc<Outline>>,
    #[doc(hidden)]
    pub navigated: bool,
    #[doc(hidden)]
    pub input_sent: bool,
    /// The ref of the element the input went to, when it had one. Changes
    /// near it are reported first.
    #[doc(hidden)]
    pub acted: Option<String>,
}

tokio::task_local! {
    #[doc(hidden)]
    pub static READBACK: Readback;
}

#[doc(hidden)]
pub fn render(
    input: &RenderInput<'_>,
    loader: &str,
    incomplete: bool,
    comparison_incomplete: bool,
) -> (RenderedState, Arc<Outline>) {
    let tree = Tree::build(input.records, input.facts);
    let rows = rows(&tree);
    let after = Outline::of(&tree, &rows, loader, incomplete || comparison_incomplete);
    let rendered = READBACK
        .try_with(|read| {
            let cap = MAX_DIFF_BYTES
                - if read.input_sent {
                    ResultLine::PageUnchanged.bytes()
                } else {
                    0
                };
            let replacement = read.navigated
                || read
                    .before
                    .as_ref()
                    .is_some_and(|before| before.loader != loader);
            match (&read.before, replacement) {
                (Some(before), false) => {
                    Report::new(before, &after, &tree, &rows, read.acted.as_deref()).render(cap)
                }
                _ => {
                    let prefix = if replacement { REPLACEMENT } else { CURRENT };
                    let cap = cap - prefix.len();
                    let bounded = RenderInput {
                        max_bytes: cap,
                        ..*input
                    };
                    let mut rendered = render_with_presentation(&bounded, incomplete, false, false);
                    rendered.text.insert_str(0, prefix);
                    rendered
                }
            }
        })
        .unwrap_or_else(|_| super::render_with_capture_status(input, incomplete));
    (rendered, after)
}

/// Containers that say where on the page something is. Besides the landmarks,
/// these are the ones a settings form or an opened popup is built from.
fn is_section(tree: &Tree<'_>, node: usize) -> bool {
    tree.is_landmark(node)
        || matches!(
            tree.role(node),
            "menu" | "listbox" | "radiogroup" | "tabpanel" | "toolbar" | "treegrid"
        )
}

/// Something that opened, whose entries are what the reader acts on next.
fn is_popup(role: &str) -> bool {
    matches!(
        role,
        "dialog" | "alertdialog" | "menu" | "listbox" | "list" | "tree"
    )
}

/// The order in which changes claim the byte limit, best first: distance from
/// the element acted on (0 inside its section, 1 in the section around that
/// one, and so on outward), then what kind of change it is, then how far away
/// it is in reading order.
type Rank = (usize, u8, usize);

/// A control's state changed, or a dialog, menu or list appeared.
const NEXT_STEP: u8 = 0;
/// A control appeared or its label changed, or something was removed.
const CONTROL: u8 = 1;
const OTHER: u8 = 2;

#[derive(Clone, Copy)]
enum Change {
    /// The element at this row was added or reads differently.
    Row(usize),
    /// This many elements are gone from under the row, or from the top of the
    /// page.
    Removed(Option<usize>, usize),
}

struct Report<'a> {
    tree: &'a Tree<'a>,
    rows: &'a [Row],
    /// `+` or `~` for a changed row, a space for one that did not change.
    signs: Vec<char>,
    /// The nearest enclosing section of each row.
    sections: Vec<Option<usize>>,
    /// The row to print above each row so the reader knows where it is: the
    /// nearest section with a name, else the nearest section.
    places: Vec<Option<usize>>,
    depths: Vec<usize>,
    /// Every change, best rank first.
    changes: Vec<Change>,
    incomplete: bool,
}

impl<'a> Report<'a> {
    fn new(
        before: &Outline,
        after: &Outline,
        tree: &'a Tree<'a>,
        rows: &'a [Row],
        acted: Option<&str>,
    ) -> Self {
        let mut known = HashSet::new();
        let mut old_states = HashMap::new();
        let mut old_text: HashMap<_, usize> = HashMap::new();
        for mark in &before.marks {
            match mark.id {
                Some(id) => {
                    // One DOM element can own several lines under one ref.
                    known.insert((id, mark.text));
                    old_states.insert(id, mark.states);
                }
                None => *old_text.entry(mark.text).or_default() += 1,
            }
        }
        let mut signs = vec![' '; rows.len()];
        let mut state_changed = vec![false; rows.len()];
        let mut row_of = HashMap::new();
        let mut new_text: HashMap<_, usize> = HashMap::new();
        for (row, mark) in after.marks.iter().enumerate() {
            let Some(id) = mark.id else {
                *new_text.entry(mark.text).or_default() += 1;
                if !consume(&mut old_text, mark) && mark.text.is_some() {
                    signs[row] = '+';
                }
                continue;
            };
            row_of.entry(id).or_insert(row);
            if mark.text.is_none() || known.contains(&(id, mark.text)) {
                continue;
            }
            match old_states.get(&id) {
                None => signs[row] = '+',
                Some(states) => {
                    signs[row] = '~';
                    state_changed[row] = *states != mark.states;
                }
            }
        }

        let sectional: Vec<bool> = rows.iter().map(|row| is_section(tree, row.node)).collect();
        let mut sections: Vec<Option<usize>> = vec![None; rows.len()];
        let mut named: Vec<Option<usize>> = vec![None; rows.len()];
        for (row, parent) in parents(rows) {
            sections[row] = if sectional[parent] {
                Some(parent)
            } else {
                sections[parent]
            };
            named[row] = if sectional[parent] && !tree.names[rows[parent].node].is_empty() {
                Some(parent)
            } else {
                named[parent]
            };
        }
        let places: Vec<_> = named
            .iter()
            .zip(&sections)
            .map(|(named, section)| named.or(*section))
            .collect();

        // Where each earlier element is now: its own row, else that of its
        // nearest ancestor still on the page.
        let mut now: Vec<Option<usize>> = Vec::with_capacity(before.marks.len());
        let mut removed: BTreeMap<Option<usize>, usize> = BTreeMap::new();
        for mark in &before.marks {
            let around = (mark.parent as usize)
                .checked_sub(1)
                .and_then(|parent| now[parent]);
            let own = mark.id.and_then(|id| row_of.get(&id).copied());
            let gone = mark.text.is_some()
                && match mark.id {
                    Some(_) => own.is_none(),
                    None => !consume(&mut new_text, mark),
                };
            // An incomplete read cannot show that an element is gone.
            if gone && !after.incomplete {
                *removed.entry(around).or_default() += 1;
            }
            now.push(own.or(around));
        }

        let start = acted
            .map(fingerprint)
            .and_then(|id| {
                row_of.get(&id).copied().or_else(|| {
                    let index = before.marks.iter().position(|mark| mark.id == Some(id))?;
                    now[index]
                })
            })
            .or_else(|| {
                // Input sent to a point names no element; what it focused is
                // the closest thing to one.
                rows.iter().rposition(|row| {
                    tree.facts(row.node)
                        .is_some_and(|facts| facts.states.iter().any(|state| state == "focused"))
                })
            });
        let mut around = Vec::new();
        let mut next = start.and_then(|row| {
            if sectional[row] {
                Some(row)
            } else {
                sections[row]
            }
        });
        while let Some(section) = next {
            around.push(section);
            next = sections[section];
        }
        let mut distances = vec![around.len(); rows.len()];
        let mut opened = vec![false; rows.len()];
        for (row, Row { node, parent, .. }) in rows.iter().enumerate() {
            let added = signs[row] == '+';
            distances[row] = if let Some(steps) = around.iter().position(|&at| at == row) {
                steps
            } else if added && tree.modal_roots.contains(node) {
                // Nothing outside a modal dialog can be used until it closes,
                // wherever in the document the page put it.
                0
            } else {
                parent.map_or(around.len(), |parent| distances[parent])
            };
            opened[row] = parent.is_some_and(|parent| opened[parent])
                || (added && is_popup(tree.role(*node)));
        }
        let rank = |change: &Change| -> Rank {
            let (row, kind) = match *change {
                Change::Row(row) => {
                    let role = tree.role(rows[row].node);
                    let kind = if state_changed[row] || (signs[row] == '+' && is_popup(role)) {
                        NEXT_STEP
                    } else if is_actionable(role) || opened[row] {
                        CONTROL
                    } else {
                        OTHER
                    };
                    (Some(row), kind)
                }
                Change::Removed(row, _) => (row, CONTROL),
            };
            (
                row.map_or(around.len(), |row| distances[row]),
                kind,
                row.unwrap_or_default().abs_diff(start.unwrap_or_default()),
            )
        };
        let mut changes: Vec<Change> = (0..rows.len())
            .filter(|&row| signs[row] != ' ')
            .map(Change::Row)
            .chain(
                removed
                    .into_iter()
                    .map(|(row, count)| Change::Removed(row, count)),
            )
            .collect();
        changes.sort_by_cached_key(rank);

        let mut report = Self {
            tree,
            rows,
            signs,
            sections,
            places,
            depths: vec![0; rows.len()],
            changes,
            incomplete: before.incomplete || after.incomplete,
        };
        // Indent by the ancestors the report prints, not by every wrapper the
        // page nests, so a change deep in the page still reads as one step
        // below its section.
        let mut printed = BTreeSet::new();
        for change in &report.changes {
            printed.extend(report.needed(change, &printed));
        }
        for (row, parent) in parents(rows) {
            report.depths[row] = report.depths[parent] + usize::from(printed.contains(&parent));
        }
        report
    }

    /// The rows `change` adds to a report that already prints `shown`: its own
    /// and those that say where it is.
    fn needed(&self, change: &Change, shown: &BTreeSet<usize>) -> Vec<usize> {
        let mut next = match *change {
            Change::Row(row) => Some(row),
            Change::Removed(row, _) => row.and_then(|row| self.place_of_removed(row)),
        };
        let mut needed = Vec::new();
        while let Some(row) = next.filter(|row| !shown.contains(row)) {
            needed.push(row);
            // An unchanged section already tells the reader where it is.
            next = (self.signs[row] != ' ')
                .then_some(self.places[row])
                .flatten();
        }
        needed
    }

    fn place_of_removed(&self, row: usize) -> Option<usize> {
        if is_section(self.tree, self.rows[row].node) {
            Some(row)
        } else {
            self.places[row]
        }
    }

    fn body(&self, row: usize) -> std::borrow::Cow<'_, str> {
        if self.signs[row] == ' ' {
            self.tree
                .element_text(self.rows[row].node, OUTLINE_NAME_CHARS)
                .into()
        } else {
            self.rows[row].text.as_str().into()
        }
    }

    fn reference(&self, row: usize) -> Option<&'a str> {
        self.tree.reference(self.rows[row].node)
    }

    fn row_bytes(&self, row: usize) -> usize {
        line_bytes(self.depths[row], &self.body(row))
    }

    /// A removed element can now be out of scope, so its line says that
    /// something went without repeating the earlier text or a dead ref.
    fn removed_line(&self, row: Option<usize>, count: usize) -> (usize, String) {
        let depth = row
            .and_then(|row| self.place_of_removed(row))
            .map_or(0, |place| self.depths[place] + 1);
        let text = if count == 1 {
            "outline line removed".to_owned()
        } else {
            format!("{count} outline lines removed")
        };
        (depth, text)
    }

    /// The bytes of the change's own line, without the lines that place it.
    fn own_bytes(&self, change: &Change) -> usize {
        match *change {
            Change::Row(row) => self.row_bytes(row),
            Change::Removed(row, count) => {
                let (depth, text) = self.removed_line(row, count);
                line_bytes(depth, &text)
            }
        }
    }

    /// Take changes in rank order while they fit in `limit`. A long line that
    /// does not fit must not keep out the shorter ones ranked after it.
    fn choose(&self, limit: usize) -> Vec<usize> {
        let mut shown = BTreeSet::new();
        let mut used = 0;
        let mut chosen = Vec::new();
        for (index, change) in self.changes.iter().enumerate() {
            let needed = self.needed(change, &shown);
            let mut bytes: usize = needed.iter().map(|&row| self.row_bytes(row)).sum();
            if matches!(change, Change::Removed(..)) {
                bytes += self.own_bytes(change);
            }
            if used + bytes <= limit {
                used += bytes;
                shown.extend(needed);
                chosen.push(index);
            }
        }
        chosen
    }

    fn render(&self, cap: usize) -> RenderedState {
        let mut chosen = self.choose(cap);
        // Saying what was cut takes room too, so give up the lowest ranked
        // changes until both fit.
        loop {
            let state = self.lay_out(&chosen);
            if state.text.len() <= cap || chosen.pop().is_none() {
                return state;
            }
        }
    }

    fn lay_out(&self, chosen: &[usize]) -> RenderedState {
        let mut shown = BTreeSet::new();
        for &index in chosen {
            shown.extend(self.needed(&self.changes[index], &shown));
        }
        let chosen: HashSet<usize> = chosen.iter().copied().collect();
        let hidden: Vec<Change> = self
            .changes
            .iter()
            .enumerate()
            .filter(|(index, change)| {
                !chosen.contains(index)
                    && !matches!(change, Change::Row(row) if shown.contains(row))
            })
            .map(|(_, change)| *change)
            .collect();

        // Lines sort by row, then by what follows that row: removals right
        // under it, then the notes that close the sections ending there,
        // innermost first.
        let mut lines: Vec<((usize, u8, usize), String)> = Vec::new();
        let mut printed_refs = BTreeSet::new();
        for &row in &shown {
            lines.push((
                (row, 0, 0),
                line(self.signs[row], self.depths[row], &self.body(row)),
            ));
            printed_refs.extend(self.reference(row).map(str::to_owned));
        }
        for index in &chosen {
            if let Change::Removed(row, count) = self.changes[*index] {
                let (depth, text) = self.removed_line(row, count);
                lines.push((
                    (row.unwrap_or(self.rows.len()), 1, 0),
                    line('-', depth, &text),
                ));
            }
        }
        let folds = self.folds(&hidden, &shown);
        if !folds.is_empty() {
            let mut last: Vec<usize> = (0..self.rows.len()).collect();
            for (row, parent) in parents(self.rows).rev() {
                last[parent] = last[parent].max(last[row]);
            }
            for (section, (reference, count, bytes)) in folds {
                let depth = self.depths[section] + 1;
                let text = format!(
                    "… {count} more changed {}, {} not shown; zoom {reference}",
                    if count == 1 { "line" } else { "lines" },
                    size_text(bytes),
                );
                lines.push((
                    (last[section], 2, usize::MAX - depth),
                    line('~', depth, &text),
                ));
                printed_refs.insert(reference.to_owned());
            }
        }
        lines.sort();
        let mut text: String = lines.into_iter().map(|(_, line)| line).collect();

        if !hidden.is_empty() {
            text.push_str(TRUNCATED);
            if let Some(reference) = self.busiest_section(&hidden) {
                text.push_str("; zoom ");
                text.push_str(reference);
                text.push_str(" for the largest part, snapshot to see the rest\n");
                printed_refs.insert(reference.to_owned());
            } else {
                text.push_str("; snapshot to see the rest\n");
            }
        } else if text.is_empty() {
            text.push_str(if self.incomplete {
                "No change seen in the captured part of the page.\n"
            } else {
                NO_CHANGE
            });
        }
        RenderedState {
            text,
            filter_matched: false,
            printed_refs,
            cut_bytes: hidden.iter().map(|change| self.own_bytes(change)).sum(),
            cut_lines: hidden.len(),
        }
    }

    fn enclosing_sections(&self, row: usize) -> impl Iterator<Item = usize> + use<'_, 'a> {
        std::iter::successors(self.sections[row], |&section| self.sections[section])
    }

    /// The printed sections that still hide changed lines, each with its ref
    /// and the count and size of those lines. A hidden line counts once, for
    /// the innermost of them. A zoom cannot show a removed element, so those
    /// are left out.
    fn folds(
        &self,
        hidden: &[Change],
        shown: &BTreeSet<usize>,
    ) -> BTreeMap<usize, (&'a str, usize, usize)> {
        let mut folds = BTreeMap::new();
        for change in hidden {
            let Change::Row(row) = *change else { continue };
            let Some((section, reference)) = self
                .enclosing_sections(row)
                .filter(|section| shown.contains(section))
                .find_map(|section| Some((section, self.reference(section)?)))
            else {
                continue;
            };
            let fold = folds.entry(section).or_insert((reference, 0, 0));
            fold.1 += 1;
            fold.2 += self.row_bytes(row);
        }
        folds
    }

    /// The ref to zoom for the largest share of the hidden lines; among equal
    /// sections, the one whose changes rank best.
    fn busiest_section(&self, hidden: &[Change]) -> Option<&'a str> {
        let mut counts: Vec<(&str, usize)> = Vec::new();
        let mut index_of = HashMap::new();
        for change in hidden {
            let Change::Row(row) = *change else { continue };
            let Some(reference) = self
                .enclosing_sections(row)
                .find_map(|section| self.reference(section))
                .or_else(|| self.tree.reference(0))
            else {
                continue;
            };
            let index = *index_of.entry(reference).or_insert_with(|| {
                counts.push((reference, 0));
                counts.len() - 1
            });
            counts[index].1 += 1;
        }
        counts
            .into_iter()
            .rev()
            .max_by_key(|(_, count)| *count)
            .map(|(reference, _)| reference)
    }
}

/// Each row that has a parent, with that parent.
fn parents(rows: &[Row]) -> impl DoubleEndedIterator<Item = (usize, usize)> + '_ {
    rows.iter()
        .enumerate()
        .filter_map(|(row, entry)| Some((row, entry.parent?)))
}

fn line(sign: char, depth: usize, body: &str) -> String {
    format!("{sign} {}{body}\n", "  ".repeat(depth))
}

fn line_bytes(depth: usize, body: &str) -> usize {
    3 + depth * 2 + body.len()
}

/// Take one earlier or later line that reads the same as `mark`.
fn consume(lines: &mut HashMap<Option<NonZeroU64>, usize>, mark: &Mark) -> bool {
    match lines.get_mut(&mark.text).filter(|count| **count > 0) {
        Some(remaining) => {
            *remaining -= 1;
            true
        }
        None => false,
    }
}

#[doc(hidden)]
pub fn add_to_reply(reply: &mut Value, page: Option<&Value>, settled: bool, input_sent: bool) {
    mark_settlement(reply, settled);
    let Some(page) = page else {
        reply["state_text"] =
            json!("The page could not be read after input. Take a snapshot before acting again.\n");
        if input_sent {
            ResultLine::UnconfirmedNoPage.prepend(reply);
        }
        return;
    };
    let Some(text) = page["state_text"].as_str() else {
        if input_sent {
            ResultLine::UnconfirmedNoPage.prepend(reply);
        }
        return;
    };
    let change = text.starts_with(REPLACEMENT)
        || text.starts_with(['+', '~', '-', ' '])
        || text.starts_with(TRUNCATED);
    reply["state_report"] = json!(if text.starts_with(REPLACEMENT) {
        "replacement"
    } else if text.starts_with(CURRENT) {
        "snapshot"
    } else {
        "diff"
    });
    reply["state_text"] = page["state_text"].clone();
    reply["snapshot_id"] = page["snapshot_id"].clone();
    reply["truncated"] = page["truncated"].clone();
    reply["refs_truncated"] = page["refs_truncated"].clone();
    if input_sent {
        if change {
            ResultLine::PageChanged
        } else {
            ResultLine::PageUnchanged
        }
        .prepend(reply);
    }
}

#[doc(hidden)]
pub fn mark_settlement(reply: &mut Value, settled: bool) {
    reply["settled"] = json!(settled);
    if settled {
        if let Some(fields) = reply.as_object_mut() {
            fields.remove("settlement_reason");
        }
    } else {
        reply["settlement_reason"] = json!(SETTLEMENT_UNCONFIRMED);
    }
}

#[cfg(test)]
mod tests;
