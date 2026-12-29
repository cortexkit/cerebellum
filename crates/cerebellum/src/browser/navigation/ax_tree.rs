//! Reads Chrome's accessibility tree into the records of a snapshot.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RawAxNode {
    pub(super) node_id: String,
    pub(super) ignored: bool,
    pub(super) role: String,
    pub(super) name: String,
    pub(super) value: Option<String>,
    pub(super) child_ids: Vec<String>,
    pub(super) backend_node_id: Option<u64>,
    pub(super) frame_id: Option<String>,
    /// Printable states from the node's `properties`, in [`AX_STATES`] order.
    pub(super) states: Vec<String>,
    /// Chrome's text-editable property on this node, not a settable-value hint.
    editable: bool,
    /// A link's absolute URL, from its `url` property.
    pub(super) url: Option<String>,
}

struct PendingAxNode {
    node: Option<RawAxNode>,
    node_id: String,
    depth: usize,
    frame_path: Vec<String>,
    ancestors: HashSet<String>,
    /// The node ids of this node's ignored ancestors, innermost first, up to
    /// its nearest ancestor that is not ignored; see
    /// `NodeFacts::ignored_ancestors`.
    ignored_ancestors: Vec<String>,
}

pub(super) fn required_ax_node(
    result: &Map<String, Value>,
    field: &str,
) -> Result<RawAxNode, NavigationDriveError> {
    result
        .get(field)
        .ok_or(NavigationDriveError::CdpFailure)
        .and_then(RawAxNode::from_value)
}

pub(super) fn required_ax_nodes(
    result: &Map<String, Value>,
) -> Result<Vec<RawAxNode>, NavigationDriveError> {
    result
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or(NavigationDriveError::CdpFailure)?
        .iter()
        .map(RawAxNode::from_value)
        .collect()
}

impl RawAxNode {
    pub(super) fn from_value(value: &Value) -> Result<Self, NavigationDriveError> {
        let object = value.as_object().ok_or(NavigationDriveError::CdpFailure)?;
        let node_id = object
            .get("nodeId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 4_096)
            .ok_or(NavigationDriveError::CdpFailure)?
            .to_string();
        let ignored = object
            .get("ignored")
            .and_then(Value::as_bool)
            .ok_or(NavigationDriveError::CdpFailure)?;
        let child_ids = match object.get("childIds") {
            None => Vec::new(),
            Some(Value::Array(values)) => values
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .filter(|value| !value.is_empty() && value.len() <= 4_096)
                        .map(str::to_string)
                        .ok_or(NavigationDriveError::CdpFailure)
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(NavigationDriveError::CdpFailure),
        };
        let backend_node_id = match object.get("backendDOMNodeId") {
            None => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .filter(|value| *value > 0)
                    .ok_or(NavigationDriveError::CdpFailure)?,
            ),
        };
        let frame_id = match object.get("frameId") {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .filter(|value| !value.is_empty() && value.len() <= 4_096)
                    .ok_or(NavigationDriveError::CdpFailure)?
                    .to_string(),
            ),
        };
        let role = ax_value_text(object.get("role")).unwrap_or_default();
        let (states, url) = ax_states_and_url(object.get("properties"));
        let editable = role == "generic"
            && object
                .get("properties")
                .and_then(Value::as_array)
                .is_some_and(|properties| {
                    properties.iter().any(|property| {
                        property["name"] == "editable"
                            && matches!(
                                property["value"]["value"].as_str(),
                                Some("richtext" | "plaintext")
                            )
                    })
                });
        Ok(Self {
            node_id,
            ignored,
            role,
            name: ax_value_text(object.get("name")).unwrap_or_default(),
            value: ax_value_text(object.get("value")),
            child_ids,
            backend_node_id,
            frame_id,
            states,
            editable,
            url,
        })
    }
}

/// The accessibility states the page text prints, in the order it prints
/// them. Others (focusable, settable, live-region settings, relations) describe
/// how the page is built rather than what a reader sees.
const AX_STATES: [&str; 10] = [
    "focused", "disabled", "checked", "pressed", "selected", "expanded", "required", "invalid",
    "readonly", "modal",
];

/// Read the printable states and a link's URL from a node's `properties`.
///
/// Lenient on purpose: a property of a shape this does not know is skipped
/// rather than failing the snapshot, because these only decorate a line and
/// Chrome adds properties over time.
fn ax_states_and_url(properties: Option<&Value>) -> (Vec<String>, Option<String>) {
    let mut found: HashMap<&str, String> = HashMap::new();
    let mut url = None;
    for property in properties.and_then(Value::as_array).into_iter().flatten() {
        let Some(name) = property.get("name").and_then(Value::as_str) else {
            continue;
        };
        let value = property.get("value").and_then(|value| value.get("value"));
        let text = match value {
            Some(Value::Bool(value)) => value.to_string(),
            Some(Value::String(value)) => value.clone(),
            _ => continue,
        };
        if name == "url" {
            url = Some(text).filter(|url| !url.is_empty() && url.len() <= 4_096);
            continue;
        }
        let state = match (name, text.as_str()) {
            ("checked" | "pressed", "mixed") => "mixed".to_string(),
            ("expanded", "false") => "collapsed".to_string(),
            ("invalid", "false") => continue,
            ("invalid", _) => "invalid".to_string(),
            (_, "true") => name.to_string(),
            _ => continue,
        };
        if let Some(known) = AX_STATES.iter().find(|known| **known == name) {
            found.insert(known, state);
        }
    }
    let states = AX_STATES
        .iter()
        .filter_map(|name| found.remove(name))
        .collect();
    (states, url)
}

fn ax_value_text(value: Option<&Value>) -> Option<String> {
    let value = value?.as_object()?.get("value")?;
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(value.to_string()),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

fn bounded_ax_field(value: &str, max_bytes: usize) -> (String, bool) {
    let bounded = truncate_ax_field(value, max_bytes);
    let truncated = bounded.len() != value.len();
    (bounded, truncated)
}

pub(super) fn traverse_ax_tree<F>(
    root: RawAxNode,
    target_id: &str,
    max_nodes: usize,
    max_depth: usize,
    mut fetch_children: F,
) -> Result<BrowserSnapshotObservation, NavigationDriveError>
where
    F: FnMut(&str, Option<&str>) -> Result<Vec<RawAxNode>, NavigationDriveError>,
{
    if max_nodes == 0 || target_id.is_empty() {
        return Err(NavigationDriveError::CdpFailure);
    }
    let root_frame = root.frame_id.clone();
    let root_id = root.node_id.clone();
    let mut scheduled = HashSet::from([root_id.clone()]);
    let mut stack = vec![PendingAxNode {
        node: Some(root),
        node_id: root_id,
        depth: 0,
        frame_path: Vec::new(),
        ancestors: HashSet::new(),
        ignored_ancestors: Vec::new(),
    }];
    let mut records = Vec::new();
    let mut refs = Vec::new();
    let mut fallback_counts: HashMap<(Vec<String>, String, String), u64> = HashMap::new();
    let mut node_cache = HashMap::<String, RawAxNode>::new();
    let mut facts = HashMap::new();
    let mut processed = 0usize;
    let mut ax_truncated = false;
    let mut refs_truncated = false;
    let mut missing_ax_children = false;

    while let Some(pending) = stack.pop() {
        if processed == max_nodes {
            ax_truncated = true;
            refs_truncated = true;
            break;
        }
        let node = pending.node.ok_or(NavigationDriveError::CdpFailure)?;
        if node.node_id != pending.node_id {
            return Err(NavigationDriveError::CdpFailure);
        }
        processed += 1;
        let record_checkpoint = records.len();
        let ref_checkpoint = refs.len();
        let mut fallback_key = None;
        // Frame-aware snapshots collect each embedded document's own tree.
        // Ignore nodes explicitly tagged as another frame so that document's
        // content is collected once, under its own frame binding.
        if node
            .frame_id
            .as_ref()
            .is_some_and(|frame| root_frame.as_ref().is_some_and(|root| frame != root))
        {
            continue;
        }

        let mut frame_path = pending.frame_path;
        if let Some(frame_id) = &node.frame_id {
            if frame_path.last() != Some(frame_id) {
                frame_path.push(frame_id.clone());
            }
        }
        let (role, role_truncated) = bounded_ax_field(&node.role, MAX_ROLE_BYTES);
        let (name, name_truncated) = bounded_ax_field(&node.name, MAX_NAME_BYTES);
        let (value, value_truncated) = match node.value.as_deref() {
            Some(value) => {
                let (value, truncated) = bounded_ax_field(value, MAX_VALUE_BYTES);
                (Some(value), truncated)
            }
            None => (None, false),
        };
        if role_truncated || name_truncated || value_truncated {
            ax_truncated = true;
            refs_truncated = true;
        }

        let mut reference = None;
        if !node.ignored {
            if let (Some(backend_node_id), Some(frame_id)) =
                (node.backend_node_id, frame_path.last())
            {
                if refs.len() == MAX_REFS {
                    refs_truncated = true;
                } else {
                    let key = (frame_path.clone(), role.clone(), name.clone());
                    fallback_key = Some(key.clone());
                    let nth = fallback_counts.entry(key).or_insert(0);
                    let ref_name = format!("e{}", refs.len() + 1);
                    let captured = SnapshotRef::new(&ref_name, &role, &name, *nth)
                        .map_err(|_| NavigationDriveError::CdpFailure)?;
                    let backend_identity =
                        BackendNodeIdentity::new(target_id, frame_id, backend_node_id)
                            .map_err(|_| NavigationDriveError::CdpFailure)?;
                    refs.push(RefRecord {
                        frame_document: None,
                        captured,
                        frame_path: frame_path.clone(),
                        backend_identity: Some(backend_identity),
                        raw_role: Some(role.clone()),
                        raw_name: Some(name.clone()),
                        shown: None,
                        classification: Err(ClassificationUnavailable::NotCaptured),
                    });
                    *nth = nth.saturating_add(1);
                    if !node.states.is_empty()
                        || node.url.is_some()
                        || node.editable
                        || value_truncated
                        || !pending.ignored_ancestors.is_empty()
                    {
                        facts.insert(
                            ref_name.clone(),
                            NodeFacts {
                                states: node.states.clone(),
                                url: node.url.clone(),
                                ax_editable: node.editable,
                                value_truncated,
                                ignored_ancestors: pending.ignored_ancestors.clone(),
                                ..NodeFacts::default()
                            },
                        );
                    }
                    reference = Some(ref_name);
                }
            }
            records.push(AxRecord {
                depth: pending.depth as i64,
                role,
                name,
                value,
                reference,
            });
        }

        let mut ancestors = pending.ancestors;
        ancestors.insert(node.node_id.clone());
        let node_child_ids = node.child_ids;
        let mut child_ids = Vec::new();
        for child_id in node_child_ids {
            // A back-edge names an element already represented on this path. Cutting
            // it avoids infinite recursion without hiding any accessibility node.
            if ancestors.contains(&child_id) {
                continue;
            }
            // A repeated node identity elsewhere in the graph is already represented,
            // so omitting its duplicate edge is lossless for the flattened snapshot.
            if !scheduled.insert(child_id.clone()) {
                continue;
            }
            child_ids.push(child_id);
        }
        if child_ids.is_empty() {
            continue;
        }
        if child_ids.len() > MAX_AX_NODES {
            // CDP cannot limit getChildAXNodes to selected child ids. Asking
            // for a fanout larger than the whole snapshot bound makes Chrome
            // serialize a huge response even though we would discard most of it.
            ax_truncated = true;
            refs_truncated = true;
            continue;
        }
        if pending.depth >= max_depth {
            ax_truncated = true;
            refs_truncated = true;
            continue;
        }

        let available = max_nodes.saturating_sub(processed.saturating_add(stack.len()));
        if child_ids.len() > available {
            ax_truncated = true;
            refs_truncated = true;
            child_ids.truncate(available);
        }
        if child_ids.is_empty() {
            continue;
        }
        if child_ids
            .iter()
            .any(|child_id| !node_cache.contains_key(child_id))
        {
            // Chromium can return the descendants it traversed while resolving an
            // ignored child. Caching that bounded response avoids sending one command
            // per intermediate node and still follows only declared child identities.
            let selected_ids = child_ids.iter().cloned().collect::<HashSet<_>>();
            // Cached descendants are an optimization only. Keeping the immediate
            // children first ensures cache pressure can never make a declared edge
            // disappear or turn a complete traversal into a protocol failure.
            node_cache.retain(|node_id, _| selected_ids.contains(node_id));
            let fetched = match fetch_children(&node.node_id, frame_path.last().map(String::as_str))
            {
                Ok(fetched) => fetched,
                Err(NavigationDriveError::NodeUnavailable { .. }) => {
                    // Virtualized lists can remove an AX node between reads.
                    // Omit that vanished node and its children, but still visit
                    // siblings already on the stack. Retrying a dead ID is futile.
                    ax_truncated = true;
                    refs_truncated = true;
                    records.truncate(record_checkpoint);
                    for reference in refs.drain(ref_checkpoint..) {
                        facts.remove(&reference.captured.reference);
                    }
                    if let Some(key) = fallback_key {
                        let count = fallback_counts.get_mut(&key).expect("allocated ref count");
                        *count -= 1;
                        if *count == 0 {
                            fallback_counts.remove(&key);
                        }
                    }
                    node_cache.clear();
                    continue;
                }
                Err(NavigationDriveError::CommandDeadline { .. }) => {
                    // A stalled subtree does not invalidate observed siblings.
                    // Continue through cached nodes under the same deadline.
                    ax_truncated = true;
                    refs_truncated = true;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let mut ordered = fetched
                .iter()
                .filter(|child| selected_ids.contains(&child.node_id))
                .cloned()
                .collect::<Vec<_>>();
            ordered.extend(
                fetched
                    .into_iter()
                    .filter(|child| !selected_ids.contains(&child.node_id)),
            );
            let mut fetched_ids = HashSet::new();
            for child in ordered {
                if !fetched_ids.insert(child.node_id.clone()) {
                    if node_cache.get(&child.node_id) != Some(&child) {
                        return Err(NavigationDriveError::CdpFailure);
                    }
                    continue;
                }
                if node_cache.len() == max_nodes && !selected_ids.contains(&child.node_id) {
                    // Descendants omitted only from this command-local cache can be
                    // fetched when their parent is visited, so this is not a lossy
                    // traversal cut and does not change completeness flags.
                    continue;
                }
                match node_cache.entry(child.node_id.clone()) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(child);
                    }
                    std::collections::hash_map::Entry::Occupied(entry) if entry.get() == &child => {
                    }
                    std::collections::hash_map::Entry::Occupied(mut entry) => {
                        // A later read can observe a changed node already cached
                        // as a descendant. Keep its newest observation, without
                        // claiming the walk was an atomic view of the tree.
                        ax_truncated = true;
                        refs_truncated = true;
                        entry.insert(child);
                    }
                }
            }
        }
        let mut selected = child_ids
            .into_iter()
            .filter_map(|child_id| {
                match node_cache.remove(&child_id) {
                    Some(child) => Some((child_id, child)),
                    None => {
                        // Replies can change the declared children between the
                        // parent and child reads. Preserve observed siblings and
                        // disclose the missing edge instead of failing every
                        // snapshot of a continuously changing list.
                        ax_truncated = true;
                        refs_truncated = true;
                        missing_ax_children = true;
                        None
                    }
                }
            })
            .collect::<Vec<_>>();
        selected.reverse();
        // A child of an ignored node keeps that node and the ignored nodes
        // above it as its ignored ancestors; a child of a recorded node has
        // none, since that node's record already groups its children.
        let child_ignored_ancestors: Vec<String> = if node.ignored {
            std::iter::once(node.node_id.clone())
                .chain(pending.ignored_ancestors.iter().cloned())
                .take(state_text::MAX_IGNORED_ANCESTORS)
                .collect()
        } else {
            Vec::new()
        };
        for (child_id, child) in selected {
            stack.push(PendingAxNode {
                node: Some(child),
                node_id: child_id,
                // Ignored AX containers have no record. Count only represented
                // ancestors so a later sibling cannot appear beneath an earlier
                // sibling's text just because its DOM wrappers were ignored.
                depth: pending.depth + usize::from(!node.ignored),
                frame_path: frame_path.clone(),
                ancestors: ancestors.clone(),
                ignored_ancestors: child_ignored_ancestors.clone(),
            });
        }
    }

    // A document that declares children but supplies no page content may still
    // be building its AX tree. Preserve the caller's not-ready refusal instead
    // of exposing an empty partial page. A root with no declared children can
    // be genuinely empty, and missing edges beside observed content are partial.
    if missing_ax_children && records.iter().all(|record| record.role == "RootWebArea") {
        return Err(NavigationDriveError::CdpFailure);
    }

    Ok(BrowserSnapshotObservation {
        records,
        documents: None,
        dom_text: None,
        refs,
        ax_truncated,
        refs_truncated,
        facts,
    })
}
