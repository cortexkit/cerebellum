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

/// ARIA roles that say what kind of element a person would see.
const KNOWN_ROLES: &[&str] = &[
    "alert",
    "alertdialog",
    "article",
    "banner",
    "button",
    "cell",
    "checkbox",
    "columnheader",
    "combobox",
    "complementary",
    "contentinfo",
    "dialog",
    "document",
    "feed",
    "figure",
    "form",
    "grid",
    "gridcell",
    "group",
    "heading",
    "image",
    "img",
    "link",
    "list",
    "listbox",
    "listitem",
    "main",
    "menu",
    "menubar",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "navigation",
    "option",
    "progressbar",
    "radio",
    "radiogroup",
    "region",
    "row",
    "rowheader",
    "scrollbar",
    "search",
    "searchbox",
    "separator",
    "slider",
    "spinbutton",
    "status",
    "switch",
    "tab",
    "table",
    "tablist",
    "tabpanel",
    "textbox",
    "timer",
    "toolbar",
    "tooltip",
    "tree",
    "treegrid",
    "treeitem",
];

/// HTML elements. A custom element's name is the page's own choice and is
/// never one of these.
const KNOWN_TAGS: &[&str] = &[
    "a", "article", "aside", "audio", "body", "button", "canvas", "dialog", "div", "embed",
    "fieldset", "figure", "footer", "form", "header", "html", "iframe", "img", "input", "label",
    "li", "main", "nav", "object", "ol", "option", "p", "section", "select", "span", "summary",
    "svg", "table", "td", "textarea", "th", "tr", "ul", "video",
];

enum Kind {
    Role(&'static str),
    Tag(&'static str),
}

/// What kind of element this is, in a word from our own lists. A refusal
/// speaks to the agent as this tool, so it must not repeat anything the page
/// wrote: a page can put a whole sentence in `role` or in an element's name.
fn element_kind(role: Option<&str>, tag: &str) -> Option<Kind> {
    let known = |list: &'static [&'static str], word: &str| {
        list.iter()
            .copied()
            .find(|known| known.eq_ignore_ascii_case(word))
    };
    // `role` can list several, of which a browser uses the first it knows.
    role.unwrap_or_default()
        .split_ascii_whitespace()
        .find_map(|word| known(KNOWN_ROLES, word))
        .map(Kind::Role)
        .or_else(|| known(KNOWN_TAGS, tag).map(Kind::Tag))
}

pub(crate) struct ClickHit {
    row_ancestors: Option<Vec<u64>>,
    /// The start of a sentence, such as "A dialog", without any page text.
    pub description: String,
}

pub(crate) fn click_destination(
    capture: &Map<String, Value>,
    record: &NonTypeClassificationRecord,
    url: &str,
) -> Option<String> {
    record.activation_destination_origin.as_ref()?;
    let nodes = parse_flattened_dom_nodes(capture).ok()?;
    DomClassificationBatch::new(&nodes).click_destination(record.activation_backend_node_id, url)
}

impl ClickHit {
    pub(crate) fn from_capture(
        capture: &Map<String, Value>,
        hit: u64,
        requested: u64,
    ) -> Option<Self> {
        let nodes = parse_flattened_dom_nodes(capture).ok()?;
        let hit = nodes.iter().find(|node| node.backend_node_id == hit)?;
        let role = hit.attributes.get("role").map(String::as_str);
        let description = match element_kind(role, &hit.local_name) {
            Some(Kind::Role(role)) if role.starts_with(['a', 'e', 'i', 'o', 'u']) => {
                format!("An {role}")
            }
            Some(Kind::Role(role)) => format!("A {role}"),
            Some(Kind::Tag(tag)) => format!("A <{tag}>"),
            None => "Another element".into(),
        };
        // The classifier falls back to the exact hit if no activation boundary
        // exists. Allow only known passive descendants in that case, never a
        // nested button, focusable widget, or other independent target.
        let by_id: HashMap<_, _> = nodes.iter().map(|node| (node.node_id, node)).collect();
        let mut node = hit;
        let mut path = Vec::new();
        let mut row_ancestors = None;
        for _ in 0..=64 {
            if node.backend_node_id == requested {
                if !path.is_empty()
                    && (node.local_name == "tr"
                        || node
                            .attributes
                            .get("role")
                            .is_some_and(|role| role == "row"))
                {
                    // The hit is sent separately. Include the row itself so the
                    // extension can verify the exact parent chain before acting.
                    path.push(requested);
                    row_ancestors = Some(path.split_off(1));
                }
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
            path.push(node.backend_node_id);
            node = parent;
        }
        Some(Self {
            row_ancestors,
            description,
        })
    }

    pub(crate) fn row_ancestors(
        &self,
        capture: &Map<String, Value>,
        hit: &BackendNodeIdentity,
        expected: &NonTypeClassificationRecord,
        actual: &NonTypeClassificationRecord,
    ) -> Option<&[u64]> {
        let path = self.row_ancestors.as_deref()?;
        if expected.activation_target_identity != expected.node_identity
            || actual.activation_target_identity != actual.node_identity
        {
            return None;
        }
        let nodes = parse_flattened_dom_nodes(capture).ok()?;
        let batch = DomClassificationBatch::new(&nodes);
        let click = crate::authorization::Action::Click;
        let granted_hazards = crate::authorization::target_hazards(click, Some(expected)).ok()?;
        for backend in std::iter::once(hit.backend_node_id).chain(path.iter().copied()) {
            let identity = BackendNodeIdentity::new(&hit.target_id, &hit.frame_id, backend).ok()?;
            let live = batch
                .classify(
                    &identity,
                    expected.document_epoch,
                    &expected.current_top_level_origin,
                )
                .ok()?;
            if live.activation_target_identity != live.node_identity
                || live.required_tier > expected.required_tier
                || (live.credential && !expected.credential)
                || (live.financial && !expected.financial)
                || live.activation_destination_origin != expected.activation_destination_origin
                || !crate::authorization::target_hazards(click, Some(&live))
                    .ok()?
                    .is_subset(&granted_hazards)
                || (backend == *path.last()? && live != *expected)
            {
                return None;
            }
        }
        Some(path)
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
        let role = node
            .and_then(|node| node.pointer("/role/value"))
            .and_then(Value::as_str);
        let kind = element_kind(role, "").or_else(|| {
            let described = self
                .command_response(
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
                .result?;
            element_kind(None, described.get("node")?.get("localName")?.as_str()?)
        });
        // The element's accessible name is page text, so it isn't reported.
        ClickDriveError::Intercepted(serde_json::json!({
            "hit_backend_node_id":backend,
            "hit_role":match kind {
                Some(Kind::Role(word) | Kind::Tag(word)) => word,
                None => "another element",
            },
            "hit_name":null,
            "hit_inside_target":false,
        }))
    }
}
