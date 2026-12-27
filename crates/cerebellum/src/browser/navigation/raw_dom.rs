use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RawDomNode {
    pub(super) node_id: u64,
    pub(super) parent_id: Option<u64>,
    pub(super) backend_node_id: u64,
    pub(super) local_name: String,
    pub(super) text: Option<String>,
    pub(super) attributes: HashMap<String, String>,
    pub(super) assigned_slot_backend_node_id: Option<u64>,
    /// Backend ids of its `::before`, `::after` and the like. Chrome names one of
    /// these as what lies at a point, but lists it only here.
    pub(super) pseudo_backend_node_ids: Vec<u64>,
    pub(super) has_closed_shadow_root: bool,
    pub(super) has_open_shadow_root: bool,
}

pub(super) fn parse_flattened_dom_nodes(
    result: &Map<String, Value>,
) -> Result<Vec<RawDomNode>, ClassificationUnavailable> {
    let values = result
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or(ClassificationUnavailable::FlattenedNodesMissing)?;
    let mut pierced_parents = HashMap::new();
    for value in values {
        if let Some(parent) = value.get("nodeId").and_then(Value::as_u64) {
            for key in ["shadowRoots", "pseudoElements"] {
                if let Some(roots) = value.get(key).and_then(Value::as_array) {
                    for root in roots {
                        if let Some(id) = root.get("nodeId").and_then(Value::as_u64) {
                            pierced_parents.insert(id, parent);
                        }
                    }
                }
            }
        }
    }
    let mut nodes = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        let field_invalid = |field| ClassificationUnavailable::NodeFieldInvalid { index, field };
        let object = value
            .as_object()
            .ok_or(ClassificationUnavailable::NodeNotObject { index })?;
        let node_type = object
            .get("nodeType")
            .and_then(Value::as_u64)
            .ok_or(field_invalid("nodeType"))?;
        if !matches!(node_type, 1 | 3 | 9 | 11) {
            continue;
        }
        let node_id = object
            .get("nodeId")
            .and_then(Value::as_u64)
            .filter(|id| *id > 0)
            .ok_or(field_invalid("nodeId"))?;
        let backend_node_id = object
            .get("backendNodeId")
            .and_then(Value::as_u64)
            .filter(|id| *id > 0)
            .ok_or(field_invalid("backendNodeId"))?;
        let local_name = object
            .get("localName")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .or_else(|| object.get("nodeName").and_then(Value::as_str))
            .ok_or(field_invalid("localName"))?
            .to_ascii_lowercase();
        // DOM.getFlattenedDocument supplies the complete attribute array for
        // element nodes. Missing it makes security-relevant facts unavailable,
        // so the entire projection becomes an unknown classification.
        // Text nodes carry backend identities in AX snapshots but have no attributes.
        // Retain them so their parent chain can identify the activated element.
        let empty_attributes = Vec::new();
        let attribute_values = if node_type != 1 {
            &empty_attributes
        } else {
            object
                .get("attributes")
                .and_then(Value::as_array)
                .ok_or(ClassificationUnavailable::AttributesMissing { node_id })?
        };
        if attribute_values.len() % 2 != 0 {
            return Err(ClassificationUnavailable::AttributesOddLength {
                node_id,
                length: attribute_values.len(),
            });
        }
        let attribute_text = |position: usize| {
            attribute_values[position]
                .as_str()
                .ok_or(ClassificationUnavailable::AttributeNotString { node_id, position })
        };
        let mut attributes = HashMap::new();
        for pair in 0..attribute_values.len() / 2 {
            let name = attribute_text(pair * 2)?.to_ascii_lowercase();
            let value = attribute_text(pair * 2 + 1)?.to_string();
            if attributes.insert(name, value).is_some() {
                return Err(ClassificationUnavailable::DuplicateAttribute { node_id });
            }
        }
        let assigned_slot_backend_node_id = object
            .get("assignedSlot")
            .and_then(Value::as_object)
            .and_then(|slot| slot.get("backendNodeId"))
            .and_then(Value::as_u64)
            .filter(|id| *id > 0);
        nodes.push(RawDomNode {
            node_id,
            parent_id: object
                .get("parentId")
                .and_then(Value::as_u64)
                .filter(|id| *id > 0)
                .or_else(|| pierced_parents.get(&node_id).copied()),
            backend_node_id,
            local_name,
            text: (node_type == 3)
                .then(|| {
                    object
                        .get("nodeValue")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .flatten(),
            attributes,
            assigned_slot_backend_node_id,
            pseudo_backend_node_ids: object
                .get("pseudoElements")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|pseudo| pseudo["backendNodeId"].as_u64())
                .collect(),
            has_closed_shadow_root: hit::has_closed_shadow_root(value),
            has_open_shadow_root: hit::has_open_shadow_root(value),
        });
    }
    Ok(nodes)
}
