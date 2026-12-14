use super::*;

/// A native checkbox/radio can be visually hidden even though its backend
/// node is live. Resolve its associated label in the control's own document.
pub(crate) fn checkable_label_from_capture(
    capture: &Map<String, Value>,
    backend: u64,
) -> Option<u64> {
    let nodes = parse_flattened_dom_nodes(capture).ok()?;
    DomClassificationBatch::new(&nodes).checkable_label(backend)
}

pub(crate) struct ClickHit {
    passive_descendant: bool,
    pub description: String,
}

impl ClickHit {
    pub(crate) fn from_capture(
        capture: &Map<String, Value>,
        hit: u64,
        requested: u64,
    ) -> Option<Self> {
        let nodes = parse_flattened_dom_nodes(capture).ok()?;
        let hit = nodes.iter().find(|node| node.backend_node_id == hit)?;
        let role = hit
            .attributes
            .get("role")
            .map_or(hit.local_name.as_str(), String::as_str);
        let label = hit
            .attributes
            .get("aria-label")
            .or_else(|| hit.attributes.get("title"));
        let clean = |text: &str| {
            text.chars()
                .filter(|ch| !ch.is_control())
                .take(100)
                .collect::<String>()
        };
        let description = match label.filter(|label| !label.trim().is_empty()) {
            Some(label) => format!("{} {:?}", clean(role), clean(label)),
            None => format!("<{}>", clean(&hit.local_name)),
        };
        // The classifier falls back to the exact hit if no activation boundary
        // exists. Allow only known passive descendants in that case, never a
        // nested button, focusable widget, or other independent target.
        let by_id: HashMap<_, _> = nodes.iter().map(|node| (node.node_id, node)).collect();
        let mut node = hit;
        let mut passive_descendant = false;
        for _ in 0..nodes.len() {
            if node.backend_node_id == requested {
                passive_descendant = true;
                break;
            }
            if node.assigned_slot_backend_node_id.is_some()
                || !matches!(
                    node.local_name.as_str(),
                    "#text" | "div" | "span" | "td" | "th" | "b" | "i" | "strong" | "em" | "small"
                )
                || node.attributes.get("role").is_some_and(|role| {
                    !matches!(
                        role.as_str(),
                        "cell"
                            | "gridcell"
                            | "rowheader"
                            | "columnheader"
                            | "generic"
                            | "none"
                            | "presentation"
                    )
                })
                || node.attributes.keys().any(|name| {
                    matches!(name.as_str(), "tabindex" | "contenteditable")
                        || name.starts_with("on")
                })
            {
                break;
            }
            let Some(parent) = node.parent_id.and_then(|parent| by_id.get(&parent)) else {
                break;
            };
            node = parent;
        }
        Some(Self {
            passive_descendant,
            description,
        })
    }

    pub(crate) fn reaches(
        &self,
        expected: &NonTypeClassificationRecord,
        actual: &NonTypeClassificationRecord,
    ) -> bool {
        actual.activation_target_identity == expected.activation_target_identity
            || (self.passive_descendant
                && expected.activation_target_identity == expected.node_identity
                && actual.activation_target_identity == actual.node_identity)
    }
}

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    pub(super) fn describe_interceptor<C: NavigationClock>(
        &mut self,
        session_id: &str,
        backend: u64,
        deadline: Instant,
        clock: &mut C,
    ) -> ClickDriveError {
        let ax = self
            .command_response(
                "Accessibility.getPartialAXTree",
                Some(Map::from_iter([
                    ("backendNodeId".into(), Value::from(backend)),
                    ("fetchRelatives".into(), Value::Bool(false)),
                ])),
                Some(session_id.into()),
                deadline,
                None,
                None,
                clock,
            )
            .ok()
            .and_then(|response| response.result);
        let node = ax
            .as_ref()
            .and_then(|result| result.get("nodes")?.as_array()?.first());
        let role = node.and_then(|node| node.pointer("/role/value")).cloned();
        let name = node.and_then(|node| node.pointer("/name/value"));
        let role = role
            .filter(|role| {
                role.as_str()
                    .is_some_and(|role| !matches!(role, "" | "none"))
            })
            .or_else(|| {
                self.command_response(
                    "DOM.describeNode",
                    Some(Map::from_iter([(
                        "backendNodeId".into(),
                        Value::from(backend),
                    )])),
                    Some(session_id.into()),
                    deadline,
                    None,
                    None,
                    clock,
                )
                .ok()?
                .result?
                .get("node")?
                .get("localName")
                .cloned()
            });
        ClickDriveError::Intercepted(serde_json::json!({
            "hit_backend_node_id":backend,
            "hit_role":role,
            "hit_name":name,
            "hit_inside_target":false,
        }))
    }
}
