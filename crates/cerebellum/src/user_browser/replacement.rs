//! The one second try for an element that the page replaced while an action on
//! it was being prepared.
//!
//! Pages built with a component framework often create new nodes when they load
//! their data again. The new button looks the same and does the same, but it is
//! another node. The action moves to it only if it is certainly the same
//! control: the same document, role and full name, the same place among the
//! same labels, the same identifying attributes on it and around it, no second
//! candidate and no neighbour that reads the same, before or after, and the
//! same effect in a fresh classification. Anything else is refused before any
//! input. Some frameworks give new ids at every redraw. Then there is no
//! second try, because no click is better than one on another entry.

use super::*;
use crate::browser::keys::Key;
use crate::browser::navigation::{click_destination, new_tab_link_from_capture};

/// Elements that stand for one item of a list, so their own text says which.
const ITEM_TAGS: [&str; 3] = ["tr", "li", "article"];
const ITEM_ROLES: [&str; 5] = ["row", "listitem", "treeitem", "option", "article"];
/// Elements whose text describes a control outside any item.
const SECTION_TAGS: [&str; 6] = ["form", "dialog", "section", "fieldset", "main", "body"];
const SECTION_ROLES: [&str; 4] = ["dialog", "alertdialog", "form", "region"];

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

    /// Everything a person or the page itself tells this part apart by, except
    /// the control `without`.
    fn labels(&self, id: u64, without: u64) -> Vec<String> {
        let mut labels: Vec<String> = self
            .attributes(id)
            .filter(|(name, _)| {
                name.starts_with("data-") && (name.ends_with("id") || name.ends_with("key"))
            })
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let mut open = vec![id];
        while let Some(id) = open.pop() {
            let Some(node) = self.nodes.get(&id).filter(|_| id != without) else {
                continue;
            };
            if node["nodeType"] == 3 {
                let text = node["nodeValue"].as_str().unwrap_or_default();
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !text.is_empty() {
                    labels.push(text);
                }
                continue;
            }
            if matches!(self.name(id), "script" | "style" | "template") {
                continue;
            }
            labels.extend(
                self.attributes(id)
                    .filter(|(name, value)| {
                        matches!(*name, "aria-label" | "alt" | "title" | "href")
                            && !value.trim().is_empty()
                    })
                    .map(|(name, value)| format!("{name}={value}")),
            );
            open.extend(self.children.get(&id).into_iter().flatten().rev());
        }
        labels
    }

    /// The attributes a page tells its elements apart by. `class` and `style`
    /// are left out, because pages change them when they get focus.
    fn marks(&self, id: u64) -> Vec<(String, String)> {
        let mut marks: Vec<_> = self
            .attributes(id)
            .filter(|(name, _)| {
                matches!(*name, "id" | "name" | "value") || name.starts_with("data-")
            })
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        marks.sort_unstable();
        marks
    }

    /// The words a person reads in this part, in order.
    fn words(&self, id: u64) -> impl Iterator<Item = &'a str> + '_ {
        let mut open = vec![id];
        std::iter::from_fn(move || {
            let id = open.pop()?;
            let Some(node) = self.nodes.get(&id).copied() else {
                return Some(Vec::new());
            };
            if node["nodeType"] == 3 {
                let text = node["nodeValue"].as_str().unwrap_or_default();
                return Some(text.split_whitespace().collect());
            }
            if matches!(self.name(id), "script" | "style" | "template") {
                return Some(Vec::new());
            }
            open.extend(self.children.get(&id).into_iter().flatten().rev());
            let input = self.name(id) == "input";
            Some(
                self.attributes(id)
                    .filter(|(name, _)| {
                        matches!(*name, "aria-label" | "alt" | "title")
                            || input && matches!(*name, "value" | "placeholder")
                    })
                    .flat_map(|(_, value)| value.split_whitespace())
                    .collect::<Vec<_>>(),
            )
        })
        .flatten()
    }

    fn contains(&self, id: u64, tag: &str) -> bool {
        let mut open = vec![id];
        while let Some(id) = open.pop() {
            if self.name(id) == tag {
                return true;
            }
            open.extend(self.children.get(&id).into_iter().flatten());
        }
        false
    }

    /// Whether an element beside `id` reads the same and also holds a `tag`.
    fn has_twin(&self, id: u64, tag: &str) -> bool {
        self.parents
            .get(&id)
            .and_then(|parent| self.children.get(parent))
            .into_iter()
            .flatten()
            .any(|other| {
                *other != id && self.words(*other).eq(self.words(id)) && self.contains(*other, tag)
            })
    }
}

/// One element on the way from the control up to its document.
#[derive(Debug, PartialEq, Eq)]
struct Step {
    name: String,
    index: usize,
    item: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Place {
    steps: Vec<Step>,
    /// The labels of each item around the control, innermost first, or of the
    /// section around it if it is in none.
    labels: Vec<Vec<String>>,
    /// The marks of the control and of each element around it, up to the
    /// nearest item with a label of its own, or else up to the document.
    marks: Vec<Vec<(String, String)>>,
    /// Another entry reads the same, so only its position tells them apart,
    /// and that can change.
    ambiguous: bool,
}

impl Place {
    fn steps(tree: &Tree<'_>, target: u64) -> Option<Vec<(u64, Step)>> {
        let mut steps = Vec::new();
        let mut id = target;
        loop {
            if steps.len() > 256 || !tree.nodes.contains_key(&id) {
                return None;
            }
            let name = tree.name(id).to_owned();
            let parent = tree.parents.get(&id).copied();
            let index = tree.indexes.get(&id).copied().unwrap_or_default();
            let item = id != target && tree.is_one_of(id, &ITEM_TAGS, &ITEM_ROLES);
            steps.push((id, Step { name, index, item }));
            match parent {
                Some(parent) => id = parent,
                None => return Some(steps),
            }
        }
    }

    fn of(tree: &Tree<'_>, target: u64) -> Option<Self> {
        let steps = Self::steps(tree, target)?;
        Some(Self::labelled(tree, target, steps))
    }

    fn labelled(tree: &Tree<'_>, target: u64, steps: Vec<(u64, Step)>) -> Self {
        let mut labels = Vec::new();
        let mut section = None;
        let mut marks = Vec::new();
        let mut ambiguous = false;
        let mut named = Vec::with_capacity(steps.len());
        for (id, mut step) in steps {
            if labels.is_empty() {
                marks.push(tree.marks(id));
                ambiguous |= tree.has_twin(id, tree.name(target));
            }
            if step.item {
                let own = tree.labels(id, target);
                // An item without a label is known only by its position.
                step.item = !own.is_empty();
                if step.item {
                    labels.push(own);
                }
            } else if section.is_none() && tree.is_one_of(id, &SECTION_TAGS, &SECTION_ROLES) {
                section = Some(id);
            }
            named.push(step);
        }
        if labels.is_empty() {
            labels.extend(section.map(|id| tree.labels(id, target)));
        }
        Self {
            steps: named,
            labels,
            marks,
            ambiguous,
        }
    }

    /// The nodes of `tree` in this place. Items may have changed their order,
    /// because their labels identify them; nothing else may have moved.
    fn occupants(&self, tree: &Tree<'_>) -> Vec<u64> {
        let same_step = |own: &Step, other: &Step| {
            own.name == other.name
                && if own.item {
                    other.item
                } else {
                    own.index == other.index
                }
        };
        tree.nodes
            .keys()
            .copied()
            .filter(|id| tree.name(*id) == self.steps[0].name)
            .filter_map(|id| Some((id, Self::steps(tree, id)?)))
            .filter(|(_, steps)| {
                steps.len() == self.steps.len()
                    && self
                        .steps
                        .iter()
                        .zip(steps)
                        .all(|(own, (_, other))| same_step(own, other))
            })
            .filter(|(id, _)| {
                Self::of(tree, *id).is_some_and(|other| {
                    self.labels == other.labels
                        && self
                            .steps
                            .iter()
                            .zip(&other.steps)
                            .all(|(own, other)| own.item == other.item)
                })
            })
            .map(|(id, _)| id)
            .collect()
    }
}

/// What is known about the element from before the page got focus.
pub(super) struct Original {
    backend: u64,
    frame: FrameDocument,
    record: NonTypeClassificationRecord,
    role_name: Option<(String, String)>,
    destination: Option<String>,
    place: Option<Place>,
}

impl Original {
    pub(super) fn new(
        dom: &serde_json::Map<String, Value>,
        backend: u64,
        frame: &FrameDocument,
        record: &NonTypeClassificationRecord,
        role_name: Option<(String, String)>,
        destination: Option<&str>,
    ) -> Self {
        // Two items with the same labels can't be told apart later, even if
        // only one of them is left then.
        let place = Tree::new(dom).and_then(|tree| {
            let place = Place::of(&tree, tree.find(backend)?)?;
            (!place.ambiguous && place.occupants(&tree).len() == 1).then_some(place)
        });
        Self {
            backend,
            frame: frame.clone(),
            record: record.clone(),
            role_name,
            destination: destination.map(str::to_owned),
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
    let occupants = place.occupants(&tree);
    let mut same = occupants
        .iter()
        .filter_map(|id| Some((*id, tree.nodes[id]["backendNodeId"].as_u64()?)))
        .filter(|(_, backend)| typing::role_name(named, *backend).as_ref() == Some(role_name));
    let Some((found, backend)) = same.next() else {
        return Ok(if occupants.is_empty() {
            Search::Gone
        } else {
            Search::Different
        });
    };
    let new_place = Place::of(&tree, found);
    if same.next().is_some()
        || occupants.len() > 1
        || new_place.as_ref().is_none_or(|new| new.ambiguous)
    {
        return Ok(Search::Several);
    }
    if new_place.is_none_or(|new| new.marks != place.marks) {
        return Ok(Search::Different);
    }
    let identity = BackendNodeIdentity::new(tab, &frame.frame_id, backend)
        .map_err(|_| refusal("classification_unavailable"))?;
    let (_, record) = classify_frame_capture(
        capture.results.last(),
        &identity,
        frame,
        snapshot.interaction,
        "replacement.classify_flattened_document",
    )?;
    let keyboard = context.action == "type" || context.key.is_some();
    let same_control = same_effect(&original.record, &record)
        && (context.key != Some(Key::Enter) || same_submit(&original.record, &record))
        && (keyboard
            || click_destination(dom, &record, &frame.url) == original.destination
                && new_tab_link_from_capture(dom, &identity, &frame.url).is_none())
        && (context.action != "type" || type_field_refusal(&record).is_none())
        && context
            .key
            .is_none_or(|key| key.field_refusal(&record).is_none());
    if !same_control {
        return Ok(Search::OtherEffect);
    }
    let label = matches!(
        record.effective_input_type.as_deref(),
        Some("checkbox" | "radio")
    )
    .then(|| crate::browser::navigation::checkable_label_from_capture(dom, backend))
    .flatten();
    Ok(Search::New(Box::new(Replacement {
        identity,
        classification: record,
        label,
    })))
}

/// Whether `reply` is a refusal that a replaced node can explain. Nothing was
/// sent, and Chrome didn't reject the input itself.
fn may_be_replaced(reply: &Value) -> bool {
    reply["outcome"] == "refused"
        && reply["input_dispatched"] == false
        && matches!(
            reply["reason"].as_str(),
            Some(
                "cdp_error" | "classification_unavailable" | "element_intercepted" | "no_geometry"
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
            Search::Same if lost => return Ok(None),
            Search::Same => return Err(reply),
            Search::New(found) => return Ok(Some(found)),
            Search::Gone => "gone",
            Search::Several => "several",
            Search::Different => "different",
            Search::OtherEffect => "other_effect",
        };
        Err(explain(self.context, &self.original, reply, what))
    }

    pub(super) fn explain_if_missing(&self, reply: Value) -> Value {
        if self.used && node_missing(&reply) {
            explain(self.context, &self.original, reply, "again")
        } else {
            reply
        }
    }
}
