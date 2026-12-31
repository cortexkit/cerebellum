//! Words a ref had when the page was read, separate from its effect and grants.
//! Compare before sending input and once after focusing, when scrolling or a
//! focus handler may have changed what the same element shows. Do not compare
//! again after clearing or typing: an edit can change the rest of the entry.

use super::RawDomNode;
use crate::browser::state_text::cap_chars;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

/// Input keeps the words next to, not inside, the authorization record.
pub type ClickExpectation<'a> = (
    Option<&'a cerebellum_permissions::classification::NonTypeClassificationRecord>,
    Option<&'a Shown>,
);

pub(super) fn check(
    nodes: &[RawDomNode],
    backend: u64,
    expected: Option<&Shown>,
) -> Result<Option<Shown>, Changed> {
    if let Some(expected) = expected {
        if let Some(actual) = Index::new(nodes).shown(backend) {
            expected.compare(&actual)?;
            return Ok(Some(actual));
        }
    }
    Ok(None)
}

const ENTRY_WORDS: usize = 64;
const PREVIEW_CHARS: usize = 80;

#[doc(hidden)]
pub const ENTRY_TAGS: &[&str] = &["tr", "li", "article"];
#[doc(hidden)]
pub const ENTRY_ROLES: &[&str] = &["row", "listitem", "treeitem", "option", "article"];

#[derive(Clone, PartialEq, Eq)]
pub struct Shown {
    control: Box<str>,
    custom_option: bool,
    preview: Box<str>,
    entry: Option<Arc<Entry>>,
    #[doc(hidden)]
    pub option_label: Option<Box<str>>,
}

impl std::fmt::Debug for Shown {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Shown").finish_non_exhaustive()
    }
}

#[derive(PartialEq, Eq)]
struct Entry {
    words: Box<[u64]>,
    own: Box<[u64]>,
    preview: Box<str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct Changed(String);

impl Changed {
    #[doc(hidden)]
    pub fn remedy(&self) -> String {
        format!(
            "Nothing was pressed: {}. Read the page and choose again.",
            self.0
        )
    }

    #[doc(hidden)]
    pub fn after_focus(&self) -> String {
        format!(
            "The field was focused, but {}. Don't repeat the call. Read the page again before choosing what to do.",
            self.0
        )
    }

    #[doc(hidden)]
    pub fn option(before: &str, now: &str) -> Self {
        Self(format!(
            "this option says {} now, not {}",
            quote(&preview([now])),
            quote(&preview([before]))
        ))
    }
}

impl Shown {
    #[doc(hidden)]
    pub fn compare(&self, now: &Self) -> Result<(), Changed> {
        if let (Some(before), Some(now)) = (&self.option_label, &now.option_label) {
            if before != now {
                return Err(Changed::option(before, now));
            }
        }
        if self.control != now.control {
            if self.custom_option {
                return Err(Changed::option(&self.preview, &now.preview));
            }
            return Err(Changed(format!(
                "this control says {} now, not {}",
                quote(&now.preview),
                quote(&self.preview)
            )));
        }
        if let Some(entry) = &self.entry {
            let kept = now.entry.as_ref().map_or(0, |now| {
                entry
                    .own
                    .iter()
                    .filter(|word| now.words.contains(word))
                    .count()
            });
            if kept * 2 < entry.own.len() {
                let current = now.entry.as_ref().map_or("", |entry| &entry.preview);
                return Err(Changed(format!(
                    "this control said {} in {} when you read the page, and stands in {} now",
                    quote(&self.preview),
                    quote(&entry.preview),
                    quote(current)
                )));
            }
        }
        Ok(())
    }
}

fn quote(text: &str) -> String {
    serde_json::Value::String(text.to_owned()).to_string()
}

fn preview<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut line = String::new();
    let mut count = 0;
    for word in parts.into_iter().flat_map(|part| {
        part.split(|c: char| c.is_whitespace() || c.is_control())
            .filter(|word| !word.is_empty())
    }) {
        if count != 0 {
            line.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            line.push(ch);
            count += 1;
            if count > PREVIEW_CHARS {
                return cap_chars(line, PREVIEW_CHARS);
            }
        }
    }
    line
}

fn is_unspaced(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}'
        | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{323af}')
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace().flat_map(|word| {
        let word = word
            .trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '$' | '€' | '£' | '¥'));
        let mut start = 0;
        std::iter::from_fn(move || {
            let rest = word.get(start..).filter(|rest| !rest.is_empty())?;
            let unspaced = rest.chars().next().is_some_and(is_unspaced);
            let len = if unspaced {
                rest.chars()
                    .take(2)
                    .take_while(|&c| is_unspaced(c))
                    .map(char::len_utf8)
                    .sum()
            } else {
                rest.find(is_unspaced).unwrap_or(rest.len())
            };
            start += len;
            Some(&rest[..len])
        })
    })
}

fn append_control_words(text: &str, normalized: &mut String) {
    for word in words(text) {
        if word.chars().any(char::is_numeric) {
            if word.chars().any(char::is_alphabetic) {
                normalized.extend(word.chars().filter(|c| !c.is_numeric()));
                normalized.push(' ');
            }
        } else {
            normalized.push_str(word);
            normalized.push(' ');
        }
    }
}

fn option_words(label: &str) -> String {
    // Match the HTML option's whitespace treatment and the in-page check.
    label
        .split([' ', '\t', '\n', '\r', '\x0c'])
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_entry(node: &RawDomNode) -> bool {
    ENTRY_TAGS.contains(&node.local_name.as_str())
        || node
            .attributes
            .get("role")
            .is_some_and(|role| ENTRY_ROLES.contains(&role.as_str()))
}

fn editor(node: &RawDomNode) -> bool {
    matches!(node.local_name.as_str(), "input" | "textarea")
        || node.attributes.get("contenteditable").is_some_and(|value| {
            value.is_empty()
                || value.eq_ignore_ascii_case("true")
                || value.eq_ignore_ascii_case("plaintext-only")
        })
}

fn button_value(node: &RawDomNode) -> bool {
    node.local_name == "button"
        || node.local_name == "input"
            && node.attributes.get("type").is_some_and(|kind| {
                ["button", "submit", "reset"]
                    .iter()
                    .any(|button| kind.eq_ignore_ascii_case(button))
            })
}

#[derive(Clone, Copy)]
struct Part<'a> {
    text: &'a str,
    attribute: bool,
}

/// Index the tree once. Each subtree is a range in the same reading order;
/// sibling frequencies and the resulting entry words are shared by its refs.
pub(super) struct Index<'a> {
    nodes: &'a [RawDomNode],
    backend: HashMap<u64, usize>,
    ranges: Vec<Range<usize>>,
    parts: Vec<Part<'a>>,
    control_words: String,
    word_offsets: Vec<usize>,
    enclosing: Vec<Option<usize>>,
    entries: Vec<Option<Arc<Entry>>>,
}

impl<'a> Index<'a> {
    pub(super) fn new(nodes: &'a [RawDomNode]) -> Self {
        let by_id: HashMap<_, _> = nodes
            .iter()
            .enumerate()
            .map(|(i, node)| (node.node_id, i))
            .collect();
        let backend: HashMap<_, _> = nodes
            .iter()
            .enumerate()
            .map(|(i, node)| (node.backend_node_id, i))
            .collect();
        let mut children = vec![Vec::new(); nodes.len()];
        let mut roots = Vec::new();
        let parent: Vec<_> = nodes
            .iter()
            .map(
                |node| match node.parent_id.and_then(|id| by_id.get(&id).copied()) {
                    Some(parent) if node.local_name != "#document" => Some(parent),
                    _ => None,
                },
            )
            .collect();
        let slots: Vec<_> = nodes
            .iter()
            .map(|node| {
                node.assigned_slot_backend_node_id
                    .and_then(|id| backend.get(&id).copied())
                    .filter(|&slot| nodes[slot].local_name == "slot")
            })
            .collect();
        let mut assigned = vec![false; nodes.len()];
        for &slot in slots.iter().flatten() {
            assigned[slot] = true;
        }
        for (i, physical) in parent.iter().enumerate() {
            match slots[i].or(*physical) {
                Some(parent) => children[parent].push(i),
                None => roots.push(i),
            }
        }
        let mut index = Self {
            nodes,
            backend,
            ranges: vec![0..0; nodes.len()],
            parts: Vec::new(),
            control_words: String::new(),
            word_offsets: Vec::new(),
            enclosing: vec![None; nodes.len()],
            entries: vec![None; nodes.len()],
        };
        enum Visit {
            Open(usize, bool),
            Close(usize),
        }
        let mut open: Vec<_> = roots.iter().rev().map(|&i| Visit::Open(i, false)).collect();
        let mut order = Vec::with_capacity(nodes.len());
        while let Some(visit) = open.pop() {
            let (i, suppressed) = match visit {
                Visit::Open(i, suppressed) => (i, suppressed),
                Visit::Close(i) => {
                    index.ranges[i].end = index.parts.len();
                    continue;
                }
            };
            order.push(i);
            index.ranges[i].start = index.parts.len();
            let node = &nodes[i];
            let hidden = suppressed
                || matches!(node.local_name.as_str(), "script" | "style" | "template")
                || node.attributes.contains_key("hidden");
            if !hidden {
                for attr in ["aria-label", "title", "alt", "value"] {
                    if attr == "value" && !button_value(node) {
                        continue;
                    }
                    if let Some(text) = node
                        .attributes
                        .get(attr)
                        .filter(|text| !text.trim().is_empty())
                    {
                        index.parts.push(Part {
                            text,
                            attribute: true,
                        });
                    }
                }
                if let Some(text) = node.text.as_deref() {
                    index.parts.push(Part {
                        text,
                        attribute: false,
                    });
                }
            }
            open.push(Visit::Close(i));
            open.extend(
                children[i]
                    .iter()
                    .rev()
                    // A populated slot shows its assigned children in place
                    // of the fallback text in the shadow tree.
                    .map(|&child| {
                        Visit::Open(
                            child,
                            hidden || editor(node) || assigned[i] && slots[child].is_none(),
                        )
                    }),
            );
        }

        // An entry made solely of the control cannot identify anything beyond
        // it. Carry the nearest wider entry forward rather than walking back
        // up shared ancestors for each ref.
        let mut counts = Vec::with_capacity(index.parts.len() + 1);
        counts.push(0);
        index.word_offsets.push(0);
        for part in &index.parts {
            counts
                .push(counts.last().copied().unwrap() + usize::from(!part.text.trim().is_empty()));
            append_control_words(part.text, &mut index.control_words);
            index.word_offsets.push(index.control_words.len());
        }
        let readable = |i: usize| counts[index.ranges[i].end] - counts[index.ranges[i].start];
        for i in order {
            if let Some(entry) = index.enclosing[i] {
                if readable(entry) == readable(i) {
                    index.enclosing[i] = index.enclosing[entry];
                }
            }
            for &child in &children[i] {
                index.enclosing[child] = if is_entry(&nodes[i]) && readable(i) != 0 {
                    Some(i)
                } else {
                    index.enclosing[i]
                };
            }
        }
        let mut entries_by_parent = HashMap::<_, Vec<usize>>::new();
        let mut unparented = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            if is_entry(node) {
                if let Some(parent) = parent[i] {
                    entries_by_parent.entry(parent).or_default().push(i);
                } else {
                    unparented.push(i);
                }
            }
        }
        for siblings in entries_by_parent.values() {
            index.prepare_entries(siblings);
        }
        for i in unparented {
            index.prepare_entries(&[i]);
        }
        index
    }

    fn strings(&self, i: usize) -> impl Iterator<Item = &'a str> + '_ {
        self.parts[self.ranges[i].clone()]
            .iter()
            .map(|part| part.text)
    }

    fn prepare_entries(&mut self, siblings: &[usize]) {
        let mut counts = HashMap::<_, usize>::new();
        let samples: Vec<_> = siblings
            .iter()
            .map(|&i| {
                let mut seen = HashSet::new();
                self.strings(i)
                    .flat_map(words)
                    .take(ENTRY_WORDS)
                    .map(|word| {
                        let mut hash = DefaultHasher::new();
                        word.hash(&mut hash);
                        hash.finish()
                    })
                    .filter(|&word| seen.insert(word))
                    .inspect(|&word| *counts.entry(word).or_default() += 1)
                    .collect::<Vec<_>>()
            })
            .collect();
        let n = siblings.len();
        for (&i, words) in siblings.iter().zip(samples) {
            let own = if n > 1 {
                words
                    .iter()
                    .copied()
                    .filter(|word| (counts[word] - 1) * 2 < n)
                    .collect()
            } else {
                Box::default()
            };
            self.entries[i] = Some(Arc::new(Entry {
                words: words.into(),
                own,
                preview: preview(self.strings(i)).into(),
            }));
        }
    }

    pub(super) fn shown(&self, backend: u64) -> Option<Shown> {
        let i = *self.backend.get(&backend)?;
        let entry = self.enclosing[i];
        let node = &self.nodes[i];
        // A custom option is pressed like any other control. Its label still
        // distinguishes choices such as sizes, where numbers change meaning.
        let custom_option = node.attributes.get("role").is_some_and(|role| {
            matches!(
                role.split_ascii_whitespace().next(),
                Some("option" | "menuitemradio" | "treeitem")
            )
        });
        let option_label = (node.local_name == "option").then(|| {
            let parts = &self.parts[self.ranges[i].clone()];
            let text = || {
                parts
                    .iter()
                    .filter(|part| !part.attribute)
                    .map(|part| part.text)
                    .collect::<String>()
            };
            let label = node
                .attributes
                .get("label")
                .filter(|label| !label.is_empty());
            match label {
                Some(label) => option_words(label),
                None => option_words(&text()),
            }
            .into()
        });
        Some(Shown {
            control: if custom_option {
                self.strings(i)
                    .flat_map(words)
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into()
            } else {
                self.control_words
                    [self.word_offsets[self.ranges[i].start]..self.word_offsets[self.ranges[i].end]]
                    .into()
            },
            custom_option,
            preview: preview(self.strings(i)).into(),
            entry: entry.and_then(|entry| self.entries[entry].clone()),
            option_label,
        })
    }
}

#[doc(hidden)]
pub fn one_from_capture(
    capture: &serde_json::Map<String, serde_json::Value>,
    backend: u64,
) -> Option<Shown> {
    let nodes = super::parse_flattened_dom_nodes(capture).ok()?;
    Index::new(&nodes).shown(backend)
}

#[cfg(test)]
mod tests;
