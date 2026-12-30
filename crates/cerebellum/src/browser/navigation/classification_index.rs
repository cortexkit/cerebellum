use super::*;
#[cfg(test)]
use std::cell::Cell;
use std::ops::Index;

#[cfg(test)]
thread_local! { static NODE_READS: Cell<usize> = const { Cell::new(0) }; }
#[derive(Default)]
struct Work;
impl Work {
    #[inline(always)]
    fn step(&self) {
        #[cfg(test)]
        NODE_READS.with(|reads| reads.set(reads.get() + 1));
    }
}

/// Count actual node reads in tests so scaling guards observe scans, not timing.
pub(super) struct CountedNodes<'a> {
    nodes: &'a [RawDomNode],
    work: &'a Work,
}
impl<'a> CountedNodes<'a> {
    fn new(nodes: &'a [RawDomNode], work: &'a Work) -> Self {
        Self { nodes, work }
    }
    pub(super) fn get(&self, index: usize) -> Option<&RawDomNode> {
        self.work.step();
        self.nodes.get(index)
    }
    pub(super) fn iter(&self) -> impl Iterator<Item = &'a RawDomNode> + '_ {
        self.nodes.iter().inspect(|_| self.work.step())
    }
}
impl Index<usize> for CountedNodes<'_> {
    type Output = RawDomNode;
    fn index(&self, index: usize) -> &Self::Output {
        self.work.step();
        &self.nodes[index]
    }
}

pub(super) struct DomIndexes {
    pub(super) form_owners: Vec<Option<usize>>,
    pub(super) label_controls: HashMap<usize, usize>,
    pub(super) controls_by_form: HashMap<usize, Vec<usize>>,
    pub(super) base_href: Option<String>,
    /// Every `<base href>` of the document. Chrome uses the first in document
    /// order, which a capture doesn't promise to list first.
    pub(super) base_hrefs: Vec<String>,
    /// Every `<base target>`, for the same reason.
    pub(super) base_targets: Vec<String>,
    /// Ids that a `form` attribute names and that more than one element has.
    pub(super) ambiguous_form_ids: HashSet<String>,
    pub(super) document_order: Vec<Option<usize>>,
    pub(super) preceding_text_inputs: Vec<usize>,
    /// Document positions of the password inputs, in ascending order.
    password_orders: Vec<usize>,
    contenteditable: Vec<Option<bool>>,
    /// Whether an element has a form, a control of one or an embedded page
    /// inside it, so that a click on it can land there.
    pub(super) holds_form: Vec<bool>,
    pub(super) forms_with_frame: HashSet<usize>,
}
struct PreparedDocument {
    nodes: Vec<RawDomNode>,
    by_node: HashMap<u64, usize>,
    by_backend: HashMap<u64, usize>,
    indexes: DomIndexes,
}

/// A flattened DOM can contain several frame documents. Prepare each scope once
/// and never let a form id, label target or base element cross that boundary.
pub(super) struct DomClassificationBatch {
    roots_by_backend: HashMap<u64, u64>,
    documents: HashMap<u64, Result<PreparedDocument, ClassificationUnavailable>>,
    work: Work,
}
impl DomClassificationBatch {
    pub(super) fn click_destination(&self, backend: u64, url: &str) -> Option<String> {
        let document = self
            .documents
            .get(self.roots_by_backend.get(&backend)?)?
            .as_ref()
            .ok()?;
        let target = *document.by_backend.get(&backend)?;
        let node = &document.nodes[target];
        let declared = match node.local_name.as_str() {
            "a" | "area" => node.attributes.get("href"),
            "button" | "input" => node.attributes.get("formaction").or_else(|| {
                document.indexes.form_owners[target]
                    .and_then(|owner| document.nodes[owner].attributes.get("action"))
            }),
            // Enter in a form without a submit button submits the form itself.
            "form" => node.attributes.get("action"),
            _ => None,
        }?;
        if declared.trim().is_empty()
            && matches!(node.local_name.as_str(), "button" | "input" | "form")
        {
            return Some(url.to_owned());
        }
        let base = document
            .indexes
            .base_href
            .as_deref()
            .map(|base| state_text::resolve_href(base, url));
        Some(state_text::resolve_href(
            declared,
            base.as_deref().unwrap_or(url),
        ))
    }

    pub(super) fn checkable_label(&self, backend: u64) -> Option<u64> {
        let document = self
            .documents
            .get(self.roots_by_backend.get(&backend)?)?
            .as_ref()
            .ok()?;
        let control = *document.by_backend.get(&backend)?;
        let node = &document.nodes[control];
        if node.local_name != "input"
            || node.attributes.contains_key("disabled")
            || !node.attributes.get("type").is_some_and(|kind| {
                kind.eq_ignore_ascii_case("checkbox") || kind.eq_ignore_ascii_case("radio")
            })
        {
            return None;
        }
        let association =
            |index: usize| document.indexes.label_controls.get(&index) == Some(&control);
        let mut ancestor = node.parent_id;
        for _ in 0..document.nodes.len() {
            let Some(index) = ancestor.and_then(|id| document.by_node.get(&id).copied()) else {
                break;
            };
            if association(index) {
                return Some(document.nodes[index].backend_node_id);
            }
            ancestor = document.nodes[index].parent_id;
        }
        document
            .nodes
            .iter()
            .enumerate()
            .find(|(index, _)| association(*index))
            .map(|(_, label)| label.backend_node_id)
    }

    pub(super) fn new(nodes: &[RawDomNode]) -> Self {
        let work = Work;
        let counted = CountedNodes::new(nodes, &work);
        let by_id = counted
            .iter()
            .enumerate()
            .map(|(index, node)| (node.node_id, index))
            .collect::<HashMap<_, _>>();
        let parents = counted
            .iter()
            .map(|node| node.parent_id.and_then(|id| by_id.get(&id).copied()))
            .collect::<Vec<_>>();
        let mut roots = vec![None; nodes.len()];
        let mut marks = vec![0; nodes.len()];
        for start in 0..nodes.len() {
            let mut path = Vec::new();
            let mut current = start;
            let root = loop {
                work.step();
                if let Some(root) = roots[current] {
                    break root;
                }
                if counted[current].local_name == "#document" {
                    let root = counted[current].node_id;
                    roots[current] = Some(root);
                    break root;
                }
                if marks[current] == start + 1 {
                    break 0;
                }
                marks[current] = start + 1;
                path.push(current);
                match parents[current] {
                    Some(parent) => current = parent,
                    None => break counted[current].node_id,
                }
            };
            for index in path {
                roots[index] = Some(root);
            }
        }
        let mut roots_by_backend = HashMap::new();
        let mut scopes: HashMap<u64, Vec<RawDomNode>> = HashMap::new();
        for (index, node) in counted.iter().enumerate() {
            let root = roots[index].expect("every document root was resolved");
            roots_by_backend.entry(node.backend_node_id).or_insert(root);
            scopes.entry(root).or_default().push(node.clone());
        }
        let documents = scopes
            .into_iter()
            .map(|(root, nodes)| (root, PreparedDocument::new(nodes, &work)))
            .collect();
        Self {
            roots_by_backend,
            documents,
            work,
        }
    }

    pub(super) fn classify(
        &self,
        identity: &BackendNodeIdentity,
        epoch: u64,
        origin: &str,
    ) -> Result<NonTypeClassificationRecord, ClassificationUnavailable> {
        self.work.step();
        let missing = || ClassificationUnavailable::TargetNotInDocument {
            backend_node_id: identity.backend_node_id,
        };
        let root = self
            .roots_by_backend
            .get(&identity.backend_node_id)
            .ok_or_else(missing)?;
        let document = self
            .documents
            .get(root)
            .expect("each root has a prepared scope")
            .as_ref()
            .map_err(Clone::clone)?;
        let target = *document
            .by_backend
            .get(&identity.backend_node_id)
            .ok_or_else(missing)?;
        let context = DomClassificationContext {
            nodes: CountedNodes::new(&document.nodes, &self.work),
            indexes: &document.indexes,
            by_node_id: &document.by_node,
            by_backend_id: &document.by_backend,
            target_id: &identity.target_id,
            frame_id: &identity.frame_id,
            current_origin: origin,
        };
        classify_indexed(&context, target, epoch, identity)
    }
}

pub(super) fn classify_refs(
    refs: &mut [RefRecord],
    nodes: &[RawDomNode],
    epoch: u64,
    origin: &str,
) {
    let batch = DomClassificationBatch::new(nodes);
    let words = shown::Index::new(nodes);
    for reference in refs {
        if let Some(identity) = &reference.backend_identity {
            reference.classification = batch.classify(identity, epoch, origin).map(Box::new);
            reference.shown = words.shown(identity.backend_node_id);
        }
    }
}

impl DomClassificationContext<'_> {
    pub(super) fn formless_preceding_passwords(&self, index: usize) -> Option<usize> {
        if self.indexes.form_owners[index].is_some() {
            return None;
        }
        let own = self.indexes.document_order[index]?;
        Some(
            self.indexes
                .password_orders
                .partition_point(|order| *order < own),
        )
    }

    pub(super) fn with_native_input_effects(
        &self,
        record: NonTypeClassificationRecord,
        hit: &RawDomNode,
    ) -> Result<NonTypeClassificationRecord, ClassificationUnavailable> {
        let backend_node_id = record.activation_backend_node_id;
        let target = *self
            .by_backend_id
            .get(&backend_node_id)
            .ok_or(ClassificationUnavailable::TargetNotInDocument { backend_node_id })?;
        let node = &self.nodes[target];
        let editable = self.indexes.contenteditable[target].ok_or(
            ClassificationUnavailable::ComposedParentCycle {
                node_id: node.node_id,
            },
        )?;
        let mut record = record.with_native_input_tag(&hit.local_name);
        if record.native_option {
            let parent = |node: &RawDomNode| {
                let index = self.by_node_id.get(&node.parent_id?)?;
                Some(&self.nodes[*index])
            };
            record.native_option_select = parent(hit)
                .and_then(|node| match node.local_name.as_str() {
                    "optgroup" => parent(node),
                    _ => Some(node),
                })
                .filter(|node| node.local_name == "select")
                .map(|node| node.backend_node_id);
        }
        record.native_multiline = match node.local_name.as_str() {
            "textarea" => {
                !node.attributes.contains_key("readonly")
                    && !node.attributes.contains_key("disabled")
            }
            "input" | "button" | "select" | "option" | "area" | "summary" => false,
            _ => editable,
        };
        Ok(record)
    }
}

#[cfg(test)]
pub(super) fn test_refs(nodes: &[RawDomNode], target: &str, frame: &str) -> Vec<RefRecord> {
    nodes
        .iter()
        .enumerate()
        .map(|(index, node)| RefRecord {
            captured: SnapshotRef::new(format!("e{}", index + 1), "generic", "", 0).unwrap(),
            frame_document: None,
            frame_path: vec![frame.into()],
            backend_identity: Some(
                BackendNodeIdentity::new(target, frame, node.backend_node_id).unwrap(),
            ),
            raw_role: None,
            raw_name: None,
            shown: None,
            classification: Err(ClassificationUnavailable::NotCaptured),
        })
        .collect()
}

fn index_contenteditable(nodes: &CountedNodes<'_>, parents: &[Option<usize>]) -> Vec<Option<bool>> {
    let mut resolved = vec![None; parents.len()];
    let mut entered = vec![false; parents.len()];
    let mut path = Vec::new();
    for start in 0..parents.len() {
        let mut current = Some(start);
        let mut inherited = loop {
            nodes.work.step();
            let Some(index) = current else {
                break Some(false);
            };
            if entered[index] {
                // An unfinished path or a path into a known cycle has no result.
                break resolved[index];
            }
            entered[index] = true;
            path.push(index);
            current = parents[index];
        };
        // Resolve parents first even when CDP listed descendants first. Each node
        // joins a path at most once, so shared ancestors are not walked again.
        for index in path.drain(..).rev() {
            inherited =
                inherited.map(|parent| local_contenteditable(&nodes[index]).unwrap_or(parent));
            resolved[index] = inherited;
        }
    }
    resolved
}

pub(super) fn local_contenteditable(node: &RawDomNode) -> Option<bool> {
    // The parent index uses DOM parents, not assigned slots. A shadow root
    // starts a new inheritance scope, and invalid attribute values inherit.
    if node.local_name == "#document-fragment" {
        return Some(false);
    }
    let value = node.attributes.get("contenteditable")?;
    if value.eq_ignore_ascii_case("false") {
        Some(false)
    } else if value.is_empty()
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("plaintext-only")
    {
        Some(true)
    } else {
        None
    }
}

impl PreparedDocument {
    fn new(nodes: Vec<RawDomNode>, work: &Work) -> Result<Self, ClassificationUnavailable> {
        let counted = CountedNodes::new(&nodes, work);
        let mut by_node = HashMap::new();
        let mut by_backend = HashMap::new();
        let mut forms = HashMap::new();
        let mut labelable = HashMap::new();
        let mut base_href = None;
        let mut base_hrefs = Vec::new();
        let mut base_targets = Vec::new();
        let mut form_ids: HashMap<String, usize> = HashMap::new();
        for (index, node) in counted.iter().enumerate() {
            if by_node.insert(node.node_id, index).is_some() {
                return Err(ClassificationUnavailable::DuplicateNodeId {
                    node_id: node.node_id,
                });
            }
            if by_backend.insert(node.backend_node_id, index).is_some() {
                return Err(ClassificationUnavailable::DuplicateBackendNodeId {
                    backend_node_id: node.backend_node_id,
                });
            }
            if let Some(id) = node.attributes.get("id") {
                if node.local_name == "form" {
                    forms.entry(id.clone()).or_insert(index);
                }
                if is_labelable(&node.local_name) {
                    labelable.entry(id.clone()).or_insert(index);
                }
            }
            if node.local_name == "base" {
                if base_href.is_none() {
                    base_href = node.attributes.get("href").cloned();
                }
                base_hrefs.extend(node.attributes.get("href").cloned());
                base_targets.extend(node.attributes.get("target").cloned());
            }
            if let Some(form) = node.attributes.get("form") {
                form_ids.entry(form.clone()).or_default();
            }
        }
        for node in counted.iter() {
            if let Some(uses) = node
                .attributes
                .get("id")
                .and_then(|id| form_ids.get_mut(id))
            {
                *uses += 1;
            }
        }
        let ambiguous_form_ids = form_ids
            .into_iter()
            .filter_map(|(id, uses)| (uses > 1).then_some(id))
            .collect();
        let parents = counted
            .iter()
            .map(|node| node.parent_id.and_then(|id| by_node.get(&id).copied()))
            .collect::<Vec<_>>();
        let contenteditable = index_contenteditable(&counted, &parents);
        // Cache the nearest DOM form independently of explicit form attributes:
        // assigning a control to a form does not make it a form ancestor.
        let mut nearest = vec![None; nodes.len()];
        let mut marks = vec![0; nodes.len()];
        for start in 0..nodes.len() {
            let mut current = Some(start);
            let mut path = Vec::new();
            let owner = loop {
                work.step();
                let Some(index) = current else {
                    break None;
                };
                if let Some(owner) = nearest[index] {
                    break owner;
                }
                if counted[index].local_name == "form" {
                    nearest[index] = Some(Some(index));
                    break Some(index);
                }
                if marks[index] == start + 1 {
                    break None;
                }
                marks[index] = start + 1;
                path.push(index);
                current = parents[index];
            };
            for index in path {
                nearest[index] = Some(owner);
            }
        }
        let form_owners = counted
            .iter()
            .enumerate()
            .map(|(index, node)| {
                if let Some(form) = node.attributes.get("form") {
                    forms.get(form).copied()
                } else {
                    parents[index].and_then(|parent| nearest[parent].flatten())
                }
            })
            .collect::<Vec<_>>();
        // CDP flattens descendants before their parents. Reconstruct preorder
        // from parent links so the form's start also precedes its controls.
        let mut children = vec![Vec::new(); nodes.len()];
        let mut stack = Vec::new();
        for (index, node) in counted.iter().enumerate() {
            if node.local_name == "#document" {
                stack.push(index);
            } else if let Some(parent) = parents[index] {
                children[parent].push(index);
            }
        }
        let mut document_order = vec![None; nodes.len()];
        let mut ordered = Vec::new();
        while let Some(index) = stack.pop() {
            work.step();
            if document_order[index].is_some() || counted[index].local_name == "#document-fragment"
            {
                continue;
            }
            document_order[index] = Some(ordered.len());
            ordered.push(index);
            stack.extend(children[index].iter().rev().copied());
        }
        let mut preceding_text_inputs = vec![0; nodes.len()];
        let mut text_counts = HashMap::<usize, usize>::new();
        for index in ordered {
            work.step();
            let Some(owner) = form_owners[index] else {
                continue;
            };
            let (Some(start), Some(order)) = (document_order[owner], document_order[index]) else {
                continue;
            };
            if order <= start {
                continue;
            }
            let count = text_counts.entry(owner).or_default();
            preceding_text_inputs[index] = *count;
            let node = &counted[index];
            if node.local_name == "input"
                && node.attributes.get("type").is_none_or(|kind| {
                    kind.eq_ignore_ascii_case("text") || kind.eq_ignore_ascii_case("email")
                })
            {
                *count += 1;
            }
        }
        // Fields inside a shadow root have no document position of their own.
        // Give their password inputs the position of the element that holds
        // the root, so that one cannot stand unseen between two login fields.
        let mut password_orders = Vec::new();
        for (index, node) in counted.iter().enumerate() {
            let password = node.local_name == "input"
                && node
                    .attributes
                    .get("type")
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("password"));
            if !password {
                continue;
            }
            let mut holder = Some(index);
            // The bound ends the walk when a broken capture has a parent cycle.
            for _ in 0..nodes.len() {
                work.step();
                let Some(current) = holder else { break };
                if let Some(order) = document_order[current] {
                    password_orders.push(order);
                    break;
                }
                holder = parents[current];
            }
        }
        password_orders.sort_unstable();
        let mut label_controls = HashMap::new();
        let mut controls_by_form: HashMap<usize, Vec<usize>> = HashMap::new();
        for (index, node) in counted.iter().enumerate() {
            if node.local_name == "label" {
                if let Some(id) = node.attributes.get("for") {
                    if let Some(&control) = labelable.get(id) {
                        label_controls.insert(index, control);
                    }
                }
            }
            if is_form_control(&node.local_name) {
                if let Some(owner) = form_owners[index] {
                    controls_by_form.entry(owner).or_default().push(index);
                }
            }
            if !is_labelable(&node.local_name) {
                continue;
            }
            let mut parent = parents[index];
            let mut visited = HashSet::new();
            while let Some(ancestor) = parent {
                work.step();
                if !visited.insert(ancestor) {
                    break;
                }
                let ancestor_node = &counted[ancestor];
                if ancestor_node.local_name == "label"
                    && !ancestor_node.attributes.contains_key("for")
                {
                    label_controls.entry(ancestor).or_insert(index);
                }
                parent = parents[ancestor];
            }
        }
        let is_frame =
            |index: usize| matches!(counted[index].local_name.as_str(), "iframe" | "frame");
        let forms_with_frame = (0..nodes.len())
            .filter(|&index| is_frame(index))
            .filter_map(|index| nearest[index].flatten())
            .collect();
        let mut holds_form = vec![false; nodes.len()];
        for (index, node) in counted.iter().enumerate() {
            if !is_frame(index)
                && node.local_name != "form"
                && !node.attributes.contains_key("form")
                && !label_controls.contains_key(&index)
            {
                continue;
            }
            // What such an element itself belongs to can be told, except for an
            // embedded page.
            let mut pending = vec![index];
            let mut start = true;
            while let Some(current) = pending.pop() {
                work.step();
                if (!std::mem::take(&mut start) || is_frame(index))
                    && std::mem::replace(&mut holds_form[current], true)
                {
                    continue;
                }
                // Chrome draws an element where its slot is, so both ways up count.
                let slot = counted[current].assigned_slot_backend_node_id;
                pending.extend(parents[current]);
                pending.extend(slot.and_then(|slot| by_backend.get(&slot).copied()));
            }
        }
        Ok(Self {
            nodes,
            by_node,
            by_backend,
            indexes: DomIndexes {
                form_owners,
                label_controls,
                controls_by_form,
                base_href,
                base_hrefs,
                base_targets,
                ambiguous_form_ids,
                document_order,
                preceding_text_inputs,
                password_orders,
                contenteditable,
                holds_form,
                forms_with_frame,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authorization::{self, Action, MUTATE_DURABLE, MUTATE_REVERSIBLE, OBSERVE};
    use crate::browser::keys::Key;
    use serde_json::json;

    fn classify(dom: &Value, backend: u64) -> NonTypeClassificationRecord {
        super::super::classify_flattened_document(
            dom.as_object().unwrap(),
            &BackendNodeIdentity::new("target", "frame", backend).unwrap(),
            1,
            "https://example.com",
        )
        .unwrap()
    }

    #[test]
    fn login_fields_without_a_form_count_the_passwords_before_them() {
        let dom = json!({"nodes":[
            {"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"},
            {"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"localName":"input","attributes":["name","user"]},
            {"nodeId":3,"backendNodeId":3,"parentId":1,"nodeType":1,"localName":"input","attributes":["type","PASSWORD"]},
            {"nodeId":4,"backendNodeId":4,"parentId":1,"nodeType":1,"localName":"div","attributes":[],"shadowRoots":[{"nodeId":5}]},
            {"nodeId":5,"backendNodeId":5,"nodeType":11,"localName":"#document-fragment"},
            {"nodeId":6,"backendNodeId":6,"parentId":5,"nodeType":1,"localName":"input","attributes":["type","password"]},
            {"nodeId":7,"backendNodeId":7,"parentId":1,"nodeType":1,"localName":"input","attributes":["name","login"]},
            {"nodeId":8,"backendNodeId":8,"parentId":1,"nodeType":1,"localName":"form","attributes":[]},
            {"nodeId":9,"backendNodeId":9,"parentId":8,"nodeType":1,"localName":"input","attributes":["type","password"]}
        ]});
        let count = |backend| {
            classify(&dom, backend)
                .login_field
                .unwrap()
                .formless_preceding_passwords
        };
        assert_eq!(count(2), Some(0));
        assert_eq!(count(3), Some(0), "a password does not precede itself");
        assert_eq!(count(7), Some(2), "a password in a shadow root counts");
        assert_eq!(count(6), None, "no document position in a shadow root");
        assert_eq!(count(9), None, "a field with a form has no such fact");
    }

    #[test]
    fn native_reset_uses_the_activation_target_but_not_the_frozen_record() {
        let mut dom = json!({"nodes":[
            {"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"},
            {"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"localName":"form","attributes":[]},
            {"nodeId":3,"backendNodeId":3,"parentId":2,"nodeType":1,"localName":"button","attributes":["id","reset","type","ReSeT"]},
            {"nodeId":4,"backendNodeId":4,"parentId":3,"nodeType":1,"localName":"span","attributes":[]},
            {"nodeId":5,"backendNodeId":5,"parentId":2,"nodeType":1,"localName":"label","attributes":["for","reset"]},
            {"nodeId":6,"backendNodeId":6,"parentId":5,"nodeType":3,"localName":"#text"},
            {"nodeId":7,"backendNodeId":7,"parentId":2,"nodeType":1,"localName":"a","attributes":["href","/next"]}
        ]});
        let reset = classify(&dom, 3);
        assert_eq!(reset.effective_input_type, None);
        for backend in [3, 4, 5, 6] {
            let record = classify(&dom, backend);
            assert_eq!(
                record.activation_target_identity,
                reset.activation_target_identity
            );
            for (action, key) in [
                (Action::Click, None),
                (Action::ClickPoint, None),
                (Action::Click, Some(Key::Enter)),
            ] {
                assert_eq!(
                    authorization::site_input_floor(action, Some(&record), key, false).tier,
                    MUTATE_REVERSIBLE
                );
            }
            assert_eq!(
                authorization::site_input_floor(
                    Action::Click,
                    Some(&record),
                    Some(Key::Tab),
                    false
                )
                .tier,
                OBSERVE
            );
        }
        dom["nodes"][2]["attributes"][3] = json!("button");
        let ordinary = classify(&dom, 3);
        for (record, tier) in [
            (&ordinary, authorization::COMPOSE),
            (&classify(&dom, 7), OBSERVE),
        ] {
            assert_eq!(
                authorization::site_input_floor(Action::Click, Some(record), None, false).tier,
                OBSERVE
            );
            assert_eq!(Key::Enter.policy(record).unwrap().severity.tier, tier);
        }
        assert_eq!(
            reset.canonical_bytes().unwrap(),
            ordinary.canonical_bytes().unwrap()
        );
        assert_eq!(reset.fingerprint(), ordinary.fingerprint());
        assert_ne!(reset, ordinary);
        assert!(classification::verify_classification_equality(&ordinary, &reset).is_err());

        dom["nodes"][2]["attributes"][3] = json!("submit");
        let submit = classify(&dom, 3);
        assert_eq!(submit.required_tier, MUTATE_DURABLE);
        assert_eq!(
            Key::Enter.policy(&submit).unwrap().severity.tier,
            MUTATE_DURABLE
        );
    }

    #[test]
    fn native_multiline_inherits_editability_and_rechecks_it_without_changing_canonical_bytes() {
        let mut dom = json!({"nodes":[
            {"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"},
            {"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"localName":"div","attributes":["contenteditable","TRUE"]},
            {"nodeId":3,"backendNodeId":3,"parentId":2,"nodeType":1,"localName":"div","attributes":["contenteditable","inherit"]},
            {"nodeId":4,"backendNodeId":4,"parentId":3,"nodeType":1,"localName":"div","attributes":[]},
            {"nodeId":5,"backendNodeId":5,"parentId":1,"nodeType":1,"localName":"textarea","attributes":["readonly",""]}
        ]});
        assert!(classify(&dom, 2).native_multiline);
        let inherited = classify(&dom, 4);
        assert!(inherited.native_multiline);
        assert!(!classify(&dom, 5).native_multiline);
        dom["nodes"][2]["attributes"][1] = json!("false");
        let blocked = classify(&dom, 4);
        assert!(!blocked.native_multiline);
        assert_eq!(
            inherited.canonical_bytes().unwrap(),
            blocked.canonical_bytes().unwrap()
        );
        assert!(!Key::Enter.matches_classification(&blocked, &inherited));
    }

    fn deep_editable_nodes(depth: u64, leaves: u64) -> Vec<RawDomNode> {
        // Flattened captures can list all the leaves before the shared trunk.
        (1..=depth + leaves)
            .rev()
            .map(|id| RawDomNode {
                text: None,
                node_id: id,
                parent_id: (id > 1).then_some((id - 1).min(depth)),
                backend_node_id: id,
                local_name: "div".into(),
                attributes: if id == 1 {
                    HashMap::from([("contenteditable".into(), "plaintext-only".into())])
                } else {
                    HashMap::new()
                },
                assigned_slot_backend_node_id: None,
                pseudo_backend_node_ids: Vec::new(),
                has_closed_shadow_root: false,
                has_open_shadow_root: false,
            })
            .collect()
    }

    fn native_effects(
        document: &PreparedDocument,
        work: &Work,
        backend: u64,
    ) -> Result<NonTypeClassificationRecord, ClassificationUnavailable> {
        let context = DomClassificationContext {
            nodes: CountedNodes::new(&document.nodes, work),
            indexes: &document.indexes,
            by_node_id: &document.by_node,
            by_backend_id: &document.by_backend,
            target_id: "target",
            frame_id: "frame",
            current_origin: "https://example.com",
        };
        let target = ElementClassificationInput::new(
            NodeIdentityInput::new("target", "frame", backend),
            TargetKind::Other,
        );
        let record = classification::classify_click(&NonTypeClassificationInput::new(
            1,
            target,
            context.current_origin,
        ))
        .unwrap();
        context.with_native_input_effects(record, &document.nodes[0])
    }

    #[test]
    fn native_multiline_lookup_does_not_walk_shared_ancestors() {
        const DEPTH: u64 = 128;
        const LEAVES: u64 = 128;
        let work = Work;
        let document = PreparedDocument::new(deep_editable_nodes(DEPTH, LEAVES), &work).unwrap();
        NODE_READS.with(|reads| reads.set(0));
        for backend in DEPTH + 1..=DEPTH + LEAVES {
            assert!(
                native_effects(&document, &work, backend)
                    .unwrap()
                    .native_multiline
            );
        }
        let reads = NODE_READS.with(Cell::get);
        assert!(
            reads <= LEAVES as usize,
            "read {reads} DOM nodes for {LEAVES} lookups"
        );
    }

    #[test]
    fn native_multiline_missing_activation_backend_is_a_typed_refusal() {
        let work = Work;
        let document = PreparedDocument::new(deep_editable_nodes(2, 1), &work).unwrap();
        assert!(matches!(
            native_effects(&document, &work, 4),
            Err(ClassificationUnavailable::TargetNotInDocument { backend_node_id: 4 })
        ));
    }

    #[test]
    fn native_multiline_index_work_is_linear_on_deep_shared_ancestry() {
        for size in [128, 256] {
            let nodes = deep_editable_nodes(size, size);
            let parents = nodes
                .iter()
                .map(|node| node.parent_id.map(|id| nodes.len() - id as usize))
                .collect::<Vec<_>>();
            let work = Work;
            let counted = CountedNodes::new(&nodes, &work);
            NODE_READS.with(|reads| reads.set(0));
            let editable = index_contenteditable(&counted, &parents);
            let steps = NODE_READS.with(Cell::get);
            assert_eq!(editable, vec![Some(true); nodes.len()]);
            assert!(
                (nodes.len()..=nodes.len() * 4).contains(&steps),
                "the editability index took {steps} steps for {} nodes",
                nodes.len()
            );
        }
    }

    #[test]
    fn native_multiline_inheritance_stops_at_a_shadow_root() {
        let dom = json!({"nodes":[
            {"nodeId":7,"backendNodeId":7,"parentId":2,"nodeType":1,"localName":"div","attributes":[]},
            {"nodeId":6,"backendNodeId":6,"parentId":5,"nodeType":1,"localName":"div","attributes":[]},
            {"nodeId":5,"backendNodeId":5,"parentId":3,"nodeType":1,"localName":"div","attributes":["contenteditable",""]},
            {"nodeId":4,"backendNodeId":4,"parentId":3,"nodeType":1,"localName":"div","attributes":[]},
            {"nodeId":3,"backendNodeId":3,"nodeType":11,"localName":"#document-fragment"},
            {"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"localName":"div","attributes":["contenteditable","true"],"shadowRoots":[{"nodeId":3}]},
            {"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"}
        ]});
        assert!(!classify(&dom, 4).native_multiline);
        assert!(classify(&dom, 6).native_multiline);
        assert!(classify(&dom, 7).native_multiline);
    }

    #[test]
    fn native_multiline_refuses_physical_cycles_even_with_explicit_editability() {
        let work = Work;
        let mut nodes = deep_editable_nodes(2, 1);
        nodes[2].parent_id = Some(2);
        nodes[0]
            .attributes
            .insert("contenteditable".into(), "true".into());
        let document = PreparedDocument::new(nodes, &work).unwrap();
        for backend in [1, 2, 3] {
            assert!(matches!(
                native_effects(&document, &work, backend),
                Err(ClassificationUnavailable::ComposedParentCycle { .. })
            ));
        }
    }

    fn settings_nodes(links: usize) -> Vec<RawDomNode> {
        let mut raw = vec![
            json!({"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"}),
            json!({"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"localName":"nav","attributes":[]}),
        ];
        for n in 0..links {
            let id = n as u64 * 2 + 3;
            raw.push(json!({"nodeId":id,"backendNodeId":id,"parentId":2,"nodeType":1,"localName":"a","attributes":["href",format!("#setting-{n}")]}));
            raw.push(json!({"nodeId":id+1,"backendNodeId":id+1,"parentId":id,"nodeType":3,"localName":"#text"}));
        }
        parse_flattened_dom_nodes(json!({"nodes":raw}).as_object().unwrap()).unwrap()
    }

    #[test]
    fn settings_classification_node_work_scales_linearly() {
        let classify = |links| {
            let nodes = settings_nodes(links);
            let mut refs = test_refs(&nodes, "target", "frame");
            NODE_READS.with(|reads| reads.set(0));
            classify_refs(&mut refs, &nodes, 1, "https://example.com");
            let work = NODE_READS.with(Cell::get);
            for (node, reference) in nodes.iter().zip(refs) {
                let result = reference.classification;
                if node.local_name == "#document" {
                    assert!(result.is_err());
                } else {
                    let record = result.unwrap();
                    assert_eq!(
                        record.node_identity,
                        NodeIdentityInput::new("target", "frame", node.backend_node_id)
                            .identity()
                            .unwrap()
                    );
                    if node.local_name == "a" || node.local_name == "#text" {
                        assert_eq!(
                            record.activation_target_identity,
                            NodeIdentityInput::new(
                                "target",
                                "frame",
                                if node.local_name == "a" {
                                    node.backend_node_id
                                } else {
                                    node.backend_node_id - 1
                                }
                            )
                            .identity()
                            .unwrap()
                        );
                    }
                }
            }
            work
        };
        let small = classify(200);
        let large = classify(400);
        assert!(small > 0);
        assert!(
            large * 10 < small * 23,
            "node reads grew from {small} to {large} for twice as many links"
        );
        println!("classification node reads: 200 links={small}, 400 links={large}");
    }
}
