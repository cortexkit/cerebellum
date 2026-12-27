//! The one second try for an element that the page replaced while an action on
//! it was being prepared.
//!
//! Pages built with a component framework often create new nodes when they load
//! their data again. The new button looks the same and does the same, but it is
//! another node. The action moves to it only if it is certainly the same
//! control: the same document, role, full name and attributes, the same effect
//! in a fresh classification, and the same page around it. For a control in an
//! entry of a list, only the other entries may have changed, and its own may
//! have moved. For any other control, the whole main part of the page must say
//! the same, in the same order. Values that the page hides count too, since
//! they often say which entry a button is for; they are only compared. If a
//! second control reads the same in an entry that reads the same, nothing is
//! chosen, before or after. Anything else is refused before any input. Some
//! frameworks give new ids at every redraw, and some pages show the time. Then
//! there is no second try, because no click is better than one on another entry.

use super::*;
use crate::browser::keys::Key;
use crate::browser::navigation::new_tab_link_from_capture;
use sha2::{Digest, Sha256};

/// Elements that stand for one entry of a list.
const ENTRY_TAGS: [&str; 3] = ["tr", "li", "article"];
const ENTRY_ROLES: [&str; 5] = ["row", "listitem", "treeitem", "option", "article"];
/// The part of a page that a control belongs to.
const MAIN_TAGS: [&str; 3] = ["dialog", "main", "body"];
const MAIN_ROLES: [&str; 3] = ["dialog", "alertdialog", "main"];
/// Attributes that a page changes when it gets focus, or that only name other
/// elements by ids that may be made up again.
const LOOKS: [&str; 9] = [
    "class",
    "style",
    "tabindex",
    "aria-activedescendant",
    "aria-controls",
    "aria-describedby",
    "aria-details",
    "aria-labelledby",
    "aria-owns",
];

/// A flattened document as a tree.
struct Tree<'a> {
    nodes: HashMap<u64, &'a Value>,
    names: HashMap<u64, String>,
    /// Which of its parent's children of the same name a node is.
    indexes: HashMap<u64, usize>,
    parents: HashMap<u64, u64>,
    children: HashMap<u64, Vec<u64>>,
}

impl<'a> Tree<'a> {
    fn new(capture: &'a serde_json::Map<String, Value>) -> Option<Self> {
        let listed = capture.get("nodes")?.as_array()?;
        let id = |node: &Value| node["nodeId"].as_u64();
        let mut tree = Self {
            nodes: listed
                .iter()
                .filter_map(|node| Some((id(node)?, node)))
                .collect(),
            names: listed
                .iter()
                .filter_map(|node| {
                    let name = node["localName"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .or_else(|| node["nodeName"].as_str())
                        .unwrap_or_default();
                    Some((id(node)?, name.to_ascii_lowercase()))
                })
                .collect(),
            indexes: HashMap::new(),
            parents: HashMap::new(),
            children: HashMap::new(),
        };
        // A shadow root names no parent; its host lists it instead.
        for host in listed {
            for root in host["shadowRoots"].as_array().into_iter().flatten() {
                if let (Some(host), Some(root)) = (id(host), id(root)) {
                    tree.parents.insert(root, host);
                }
            }
        }
        let mut counts = HashMap::new();
        for node in listed {
            let Some(child) = id(node) else { continue };
            if let Some(parent) = node["parentId"].as_u64() {
                tree.parents.insert(child, parent);
            }
            if let Some(parent) = tree.parents.get(&child) {
                tree.children.entry(*parent).or_default().push(child);
                let count = counts
                    .entry((*parent, tree.names[&child].clone()))
                    .or_insert(0);
                tree.indexes.insert(child, *count);
                *count += 1;
            }
        }
        Some(tree)
    }

    fn find(&self, backend: u64) -> Option<u64> {
        self.nodes
            .iter()
            .find(|(_, node)| node["backendNodeId"] == backend)
            .map(|(id, _)| *id)
    }

    fn name(&self, id: u64) -> &str {
        &self.names[&id]
    }

    fn attributes(&self, id: u64) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.nodes[&id]["attributes"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .as_chunks::<2>()
            .0
            .iter()
            .filter_map(|[name, value]| Some((name.as_str()?, value.as_str()?)))
    }

    fn is_one_of(&self, id: u64, tags: &[&str], roles: &[&str]) -> bool {
        tags.contains(&self.name(id))
            || self
                .attributes(id)
                .any(|(name, value)| name == "role" && roles.contains(&value))
    }

    /// The attributes a page tells an element apart by, in a fixed order.
    fn marks(&self, id: u64, which: fn(&str) -> bool) -> Vec<(&'a str, &'a str)> {
        let mut marks: Vec<_> = self
            .attributes(id)
            .filter(|(name, _)| which(name))
            .collect();
        marks.sort_unstable();
        marks
    }

    /// Every text in this part of the page, and every attribute of its elements
    /// that `which` picks. `skip` leaves out whole elements inside it.
    fn says(
        &self,
        id: u64,
        which: fn(&Self, u64, &str, &str) -> bool,
        skip: fn(&Self, u64) -> bool,
    ) -> impl Iterator<Item = (&'a str, &'a str)> + '_ {
        let mut open = vec![id];
        std::iter::from_fn(move || {
            let next = open.pop()?;
            let Some(node) = self.nodes.get(&next).copied() else {
                return Some(Vec::new());
            };
            if node["nodeType"] == 3 {
                let text = node["nodeValue"].as_str().unwrap_or_default();
                return Some(text.split_whitespace().map(|word| ("", word)).collect());
            }
            if matches!(self.name(next), "script" | "style" | "template")
                || next != id && skip(self, next)
            {
                return Some(Vec::new());
            }
            open.extend(self.children.get(&next).into_iter().flatten().rev());
            Some(
                self.attributes(next)
                    .filter(|(name, value)| which(self, next, name, value))
                    .flat_map(|(name, value)| {
                        std::iter::once((name, ""))
                            .chain(value.split_whitespace().map(move |word| (name, word)))
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .flatten()
    }

    /// What a person reads in this part, without what the page hides in it.
    fn reads(&self, id: u64) -> impl Iterator<Item = (&'a str, &'a str)> + '_ {
        let read = |tree: &Self, id, name: &str, value: &str| {
            let shown = matches!(name, "aria-label" | "alt" | "title")
                || matches!(name, "value" | "placeholder")
                    && tree.name(id) == "input"
                    && !tree.attributes(id).any(|(name, value)| {
                        name == "type" && value.eq_ignore_ascii_case("hidden")
                    });
            shown && !value.trim().is_empty()
        };
        self.says(id, read, |_, _| false)
    }

    /// Everything this part says, to a person or only to the page itself, and
    /// what is chosen in it, because a button can act on that.
    fn holds(
        &self,
        id: u64,
        skip: fn(&Self, u64) -> bool,
    ) -> impl Iterator<Item = (&'a str, &'a str)> + '_ {
        let held = |_: &Self, _, name: &str, _: &str| {
            matches!(
                name,
                "aria-label"
                    | "alt"
                    | "title"
                    | "value"
                    | "placeholder"
                    | "href"
                    | "action"
                    | "formaction"
                    | "checked"
                    | "selected"
                    | "aria-checked"
                    | "aria-current"
                    | "aria-pressed"
                    | "aria-selected"
            ) || names_an_entry(name)
        };
        self.says(id, held, skip)
    }

    fn is_entry(&self, id: u64) -> bool {
        self.is_one_of(id, &ENTRY_TAGS, &ENTRY_ROLES)
    }

    /// The way from this node up to its document.
    fn path(&self, id: u64) -> Option<Vec<u64>> {
        let mut path = vec![id];
        while let Some(parent) = self.parents.get(path.last()?) {
            if path.len() > 256 || !self.nodes.contains_key(parent) {
                return None;
            }
            path.push(*parent);
        }
        Some(path)
    }

    /// Where on `path` the main part of the page around its end starts.
    fn main_part(&self, path: &[u64]) -> usize {
        (1..path.len())
            .find(|level| self.is_one_of(path[*level], &MAIN_TAGS, &MAIN_ROLES))
            .unwrap_or(path.len() - 1)
    }

    /// Where on `path` the outermost entry in that part starts. One that holds
    /// nothing but the control itself doesn't say which entry it is.
    fn entry(&self, path: &[u64]) -> Option<usize> {
        let everything = |id| self.holds(id, |_, _| false);
        let own = everything(path[0]).count();
        (1..self.main_part(path))
            .rev()
            .find(|level| self.is_entry(path[*level]))
            .filter(|level| everything(path[*level]).nth(own).is_some())
    }

    /// Whether another control reads the same, and so does the entry it is in or
    /// the part of the page that it doesn't share with this one.
    fn has_twin(&self, path: &[u64]) -> bool {
        let same = |one: u64, other: u64| one != other && self.reads(one).eq(self.reads(other));
        let entry = self.entry(path);
        self.nodes
            .keys()
            .filter(|id| self.name(**id) == self.name(path[0]) && same(path[0], **id))
            .filter_map(|id| self.path(*id))
            .any(|other| {
                let shared = path
                    .iter()
                    .rev()
                    .zip(other.iter().rev())
                    .take_while(|(one, other)| one == other)
                    .count();
                // One control can stand inside another one.
                let (Some(own), Some(theirs)) = (
                    path.len().checked_sub(shared + 1),
                    other.len().checked_sub(shared + 1),
                ) else {
                    return true;
                };
                same(path[own], other[theirs])
                    || entry
                        .zip(self.entry(&other))
                        .is_some_and(|(own, theirs)| same(path[own], other[theirs]))
            })
    }
}

/// Whether an attribute's name says that its value belongs to one entry. Plain
/// ids count only on the way up from a control: elsewhere they are too often
/// made up again at a redraw.
fn names_an_entry(name: &str) -> bool {
    name.starts_with("data-") && (name.ends_with("id") || name.ends_with("key"))
}

/// Where a control is, and all that the page says about it there. Two equal ones
/// are the same control to a person and to the page.
#[derive(Debug, PartialEq, Eq)]
struct Place {
    /// The name of each element on the way up to the document, and which of the
    /// children with that name it is. An entry may have moved, so it has none.
    path: Vec<(String, Option<usize>)>,
    /// The attributes of the same elements.
    marks: Vec<Vec<(String, String)>>,
    /// The digest of the main part of the page, without the entries around the
    /// control's own one if it is in an entry. It keeps nothing of what stands
    /// there.
    holds: [u8; 32],
}

impl Place {
    /// `None` also if a second control can't be told from this one.
    fn of(tree: &Tree<'_>, target: u64) -> Option<Self> {
        let path = tree.path(target)?;
        if tree.has_twin(&path) {
            return None;
        }
        let entry = tree.entry(&path);
        let main = path[tree.main_part(&path)];
        let parts = match entry {
            Some(level) => [
                Some(tree.holds(path[level], |_, _| false)),
                Some(tree.holds(main, Tree::is_entry)),
            ],
            None => [Some(tree.holds(main, |_, _| false)), None],
        };
        let mut digest = Sha256::new();
        for part in parts.into_iter().flatten() {
            for (name, word) in part {
                for text in [name, word] {
                    digest.update((text.len() as u64).to_be_bytes());
                    digest.update(text);
                }
            }
            digest.update(u64::MAX.to_be_bytes());
        }
        let marks = path.iter().enumerate().map(|(level, id)| {
            tree.marks(
                *id,
                if level == 0 {
                    |name| !LOOKS.contains(&name)
                } else if entry.is_none_or(|entry| level <= entry) {
                    |name| matches!(name, "id" | "name" | "value") || name.starts_with("data-")
                } else {
                    |name| name == "id" || names_an_entry(name)
                },
            )
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
        });
        Some(Self {
            marks: marks.collect(),
            holds: digest.finalize().into(),
            path: path
                .iter()
                .enumerate()
                .map(|(level, id)| {
                    let index = tree.indexes.get(id).copied().unwrap_or_default();
                    (
                        tree.name(*id).to_owned(),
                        (entry != Some(level)).then_some(index),
                    )
                })
                .collect(),
        })
    }
}

/// What is known about the element from before the page got focus.
pub(super) struct Original {
    backend: u64,
    frame: FrameDocument,
    record: NonTypeClassificationRecord,
    role_name: Option<(String, String)>,
    destinations: input::Destinations,
    place: Option<Place>,
}

impl Original {
    pub(super) fn new(
        dom: &serde_json::Map<String, Value>,
        backend: u64,
        frame: &FrameDocument,
        record: &NonTypeClassificationRecord,
        role_name: Option<(String, String)>,
        destinations: input::Destinations,
    ) -> Self {
        // Two controls that can't be told apart now can't be later either, even
        // if only one of them is left then.
        let place = Tree::new(dom).and_then(|tree| Place::of(&tree, tree.find(backend)?));
        Self {
            backend,
            frame: frame.clone(),
            record: record.clone(),
            role_name,
            destinations,
            place,
        }
    }

    /// A word for the element that comes from a fixed list, never the page.
    fn noun(&self) -> &'static str {
        match self.role_name.as_ref().map(|(role, _)| role.as_str()) {
            Some("button") => "button",
            Some("link") => "link",
            Some("checkbox") => "checkbox",
            Some("radio") => "radio button",
            Some("switch") => "switch",
            Some("tab") => "tab",
            Some("menuitem") => "menu item",
            Some("textbox" | "searchbox" | "combobox" | "spinbutton") => "field",
            _ => "element",
        }
    }
}

pub(super) struct Replacement {
    pub identity: BackendNodeIdentity,
    pub classification: NonTypeClassificationRecord,
    /// The label to measure instead of a visually hidden checkbox.
    pub label: Option<u64>,
}

enum Search {
    /// The page still has the original node.
    Same,
    New(Box<Replacement>),
    Gone,
    Several,
    Different,
    OtherEffect,
}

/// The same record for another node: every field but the node ids, which must
/// still relate to each other in the same way.
fn same_effect(old: &NonTypeClassificationRecord, new: &NonTypeClassificationRecord) -> bool {
    let mut new = new.clone();
    if (old.node_identity == old.activation_target_identity)
        != (new.node_identity == new.activation_target_identity)
        || old.form_owner.is_some() != new.form_owner.is_some()
        || old.associated_form_controls.len() != new.associated_form_controls.len()
    {
        return false;
    }
    new.node_identity.clone_from(&old.node_identity);
    new.activation_target_identity
        .clone_from(&old.activation_target_identity);
    new.form_owner.clone_from(&old.form_owner);
    for (new, old) in new
        .associated_form_controls
        .iter_mut()
        .zip(&old.associated_form_controls)
    {
        new.node_identity.clone_from(&old.node_identity);
    }
    new == *old
}

fn same_submit(old: &NonTypeClassificationRecord, new: &NonTypeClassificationRecord) -> bool {
    match (&old.implicit_submit, &new.implicit_submit) {
        (None, None) => true,
        (Some(Ok(old)), Some(Ok(new))) => {
            old.method == new.method && same_effect(&old.activation, &new.activation)
        }
        _ => false,
    }
}

async fn search(
    context: &Context<'_>,
    tab: &str,
    snapshot: &Snapshot,
    original: &Original,
) -> Result<Search, Value> {
    let frame = &original.frame;
    let observed = input_document(context, tab, snapshot, false).await?;
    if let Some(reason) = observed.unreadable_frames.get(&frame.frame_id) {
        return Err(reason.refusal());
    }
    if !observed.frames.iter().any(|live| live.same_document(frame)) {
        return Err(refusal("frame_changed"));
    }
    let mut commands = vec![
        command("Accessibility.enable", json!({})),
        command(
            "Accessibility.getFullAXTree",
            json!({"frameId":frame.frame_id}),
        ),
    ];
    commands.extend(flattened_document());
    let capture = context
        .cdp_frame(tab, Some(snapshot.interaction), frame, commands)
        .await?;
    let dom = capture
        .results
        .last()
        .and_then(Value::as_object)
        .ok_or_else(|| protocol_error("DOM.getFlattenedDocument", None))?;
    let tree =
        Tree::new(dom).ok_or_else(|| protocol_field_error("DOM.getFlattenedDocument", "nodes"))?;
    let named = capture.results[1]["nodes"]
        .as_array()
        .ok_or_else(|| protocol_field_error("Accessibility.getFullAXTree", "nodes"))?;
    if tree.find(original.backend).is_some() {
        return Ok(Search::Same);
    }
    let (Some(place), Some(role_name)) = (
        &original.place,
        original
            .role_name
            .as_ref()
            .filter(|(_, name)| !name.trim().is_empty()),
    ) else {
        return Ok(Search::Different);
    };
    let names = AxRoleNames::new(named);
    let same_name: Vec<_> = tree
        .nodes
        .iter()
        .filter(|(id, _)| tree.name(**id) == place.path[0].0)
        .filter_map(|(id, node)| Some((*id, node["backendNodeId"].as_u64()?)))
        .filter(|(_, backend)| names.get(*backend).as_ref() == Some(role_name))
        .collect();
    let document = capture.results.last();
    let effect = |backend| replacement(context, tab, snapshot, original, document, backend);
    let found = same_name
        .iter()
        .find(|(id, _)| Place::of(&tree, *id).as_ref() == Some(place));
    Ok(match (found, same_name.as_slice()) {
        (Some((_, backend)), _) => {
            effect(*backend)?.map_or(Search::OtherEffect, |found| Search::New(Box::new(found)))
        }
        (None, []) => Search::Gone,
        (None, [(_, backend)]) => match effect(*backend) {
            Ok(None) => Search::OtherEffect,
            _ => Search::Different,
        },
        _ => Search::Several,
    })
}

/// The element `backend` to act on, or `None` if that would do something else
/// than the first one.
fn replacement(
    context: &Context<'_>,
    tab: &str,
    snapshot: &Snapshot,
    original: &Original,
    document: Option<&Value>,
    backend: u64,
) -> Result<Option<Replacement>, Value> {
    let frame = &original.frame;
    let identity = BackendNodeIdentity::new(tab, &frame.frame_id, backend)
        .map_err(|_| refusal("classification_unavailable"))?;
    let (dom, record) = classify_frame_capture(
        document,
        &identity,
        frame,
        snapshot.interaction,
        "replacement.classify_flattened_document",
    )?;
    let keyboard = context.action == "type" || context.key.is_some();
    let same_control = same_effect(&original.record, &record)
        && (context.key != Some(Key::Enter) || same_submit(&original.record, &record))
        && input::destinations(context, dom, &record, &frame.url) == original.destinations
        && (keyboard || new_tab_link_from_capture(dom, &identity, &frame.url).is_none())
        && (context.action != "type" || type_field_refusal(&record).is_none())
        && context
            .key
            .is_none_or(|key| key.field_refusal(&record).is_none());
    if !same_control {
        return Ok(None);
    }
    let label = matches!(
        record.effective_input_type.as_deref(),
        Some("checkbox" | "radio")
    )
    .then(|| crate::browser::navigation::checkable_label_from_capture(dom, backend))
    .flatten();
    Ok(Some(Replacement {
        identity,
        classification: record,
        label,
    }))
}

/// Whether `reply` is a refusal that a replaced node can explain. Nothing was
/// sent, and Chrome didn't reject the input itself.
fn may_be_replaced(reply: &Value) -> bool {
    reply["outcome"] == "refused"
        && reply["input_dispatched"] == false
        && matches!(
            reply["reason"].as_str(),
            Some(
                "cdp_error"
                    | "classification_unavailable"
                    | "element_intercepted"
                    | "no_geometry"
                    | "target_moved"
            )
        )
        && !reply["detail"]["method"]
            .as_str()
            .is_some_and(|method| method.starts_with("Input."))
}

/// Whether `reply` says that the node itself no longer exists.
fn node_missing(reply: &Value) -> bool {
    let detail = &reply["detail"];
    detail["problem"]
        .as_str()
        .is_some_and(|problem| problem.contains("node_resolved_in_capture=no"))
        || detail["message"].as_str().is_some_and(|message| {
            message.contains("ode with given id") || message.contains("Node is detached")
        })
}

fn explain(context: &Context<'_>, original: &Original, mut reply: Value, what: &str) -> Value {
    let noun = original.noun();
    let action = match context.action {
        "type" => "typing",
        "press_key" => "key press",
        _ => "click",
    };
    let next = match context.action {
        "type" => "type into the new one",
        "press_key" => "press the key on the new one",
        _ => "click the new one",
    };
    let while_preparing = format!("while the {action} was being prepared");
    reply["remedy"] = json!(match what {
        "gone" => format!("The page removed this {noun} {while_preparing}. Nothing was sent. Take a snapshot to see what is there now."),
        "several" => format!("The page replaced this {noun} {while_preparing}, and more than one {noun} could be the new one. Nothing was sent. Take a snapshot and choose."),
        "other_effect" => format!("The page replaced this {noun} {while_preparing}, and the new one does something else. Nothing was sent. Take a snapshot and look at the new one before you choose it."),
        "again" => format!("The page keeps replacing this {noun} {while_preparing}. Nothing was sent. Wait until the page stops changing, then take a snapshot and {next}."),
        _ => format!("The page replaced this {noun} {while_preparing}. Nothing was sent. Take a snapshot and {next}."),
    });
    reply
}

/// The single second try of one call.
pub(super) struct SecondTry<'a, 'c> {
    pub context: &'a Context<'c>,
    pub tab: &'a str,
    pub snapshot: &'a Snapshot,
    pub original: Original,
    /// Native selection gives the page no focus, so it gets no second try.
    pub allowed: bool,
    pub used: bool,
}

impl SecondTry<'_, '_> {
    /// After `reply` refused the action before any input: the element to try
    /// it on instead, or `None` for the same one. The page keeps the focus of
    /// the first try if it can. Otherwise it gets it again, and gets quiet
    /// again, before anything is looked up.
    pub(super) async fn after(
        &mut self,
        reply: Value,
        focus: Option<(&FrameDocument, navigation_guard::Policy)>,
    ) -> Result<Option<Box<Replacement>>, Value> {
        let lost = reply["reason"] == "fresh_read_required" && focus.is_some();
        if !self.allowed || !lost && !may_be_replaced(&reply) {
            return Err(reply);
        }
        if std::mem::replace(&mut self.used, true) {
            return Err(if node_missing(&reply) {
                explain(self.context, &self.original, reply, "again")
            } else {
                reply
            });
        }
        if let Some((frame, policy)) = focus {
            input::give_focus(self.context, self.tab, self.snapshot, frame, policy, true).await?;
        }
        let what = match search(self.context, self.tab, self.snapshot, &self.original).await? {
            Search::Same if lost || reply["reason"] == "target_moved" => return Ok(None),
            Search::Same => return Err(reply),
            Search::New(found) => return Ok(Some(found)),
            Search::Gone => "gone",
            Search::Several => "several",
            Search::Different => "different",
            Search::OtherEffect => "other_effect",
        };
        if reply["reason"] == "target_moved" {
            Err(reply)
        } else {
            Err(explain(self.context, &self.original, reply, what))
        }
    }

    pub(super) fn explain_if_missing(&self, reply: Value) -> Value {
        if self.used && node_missing(&reply) {
            explain(self.context, &self.original, reply, "again")
        } else {
            reply
        }
    }
}
