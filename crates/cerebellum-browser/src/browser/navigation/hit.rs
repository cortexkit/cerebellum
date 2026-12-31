use super::*;

#[cfg(test)]
mod tests;

#[doc(hidden)]
pub const CLICK_ENTER_ALTERNATIVE: &str =
    " Try press_key with key enter on the element's ref to open it.";

/// A native checkbox/radio can be visually hidden even though its backend
/// node is live. Resolve its associated label in the control's own document.
#[doc(hidden)]
pub fn checkable_label_from_capture(capture: &Map<String, Value>, backend: u64) -> Option<u64> {
    let nodes = parse_flattened_dom_nodes(capture).ok()?;
    DomClassificationBatch::new(&nodes).checkable_label(backend)
}

/// A separate control never stands in for the one the person approved.
const CONTROL_ROLES: &[&str] = &[
    "button",
    "checkbox",
    "combobox",
    "link",
    "listbox",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "radio",
    "searchbox",
    "slider",
    "spinbutton",
    "switch",
    "tab",
    "textbox",
];

/// Other ARIA roles that say what kind of element a person would see.
const OTHER_ROLES: &[&str] = &[
    "alert",
    "alertdialog",
    "article",
    "banner",
    "cell",
    "columnheader",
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
    "list",
    "listitem",
    "main",
    "menu",
    "menubar",
    "navigation",
    "progressbar",
    "radiogroup",
    "region",
    "row",
    "rowheader",
    "scrollbar",
    "search",
    "separator",
    "status",
    "table",
    "tablist",
    "tabpanel",
    "timer",
    "toolbar",
    "tooltip",
    "tree",
    "treegrid",
    "treeitem",
];

fn known_role(word: &str) -> Option<&'static str> {
    CONTROL_ROLES
        .iter()
        .chain(OTHER_ROLES)
        .copied()
        .find(|role| role.eq_ignore_ascii_case(word))
}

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
        .find_map(known_role)
        .map(Kind::Role)
        .or_else(|| known(KNOWN_TAGS, tag).map(Kind::Tag))
}

#[doc(hidden)]
pub struct ClickHit {
    row_ancestors: Option<Vec<u64>>,
    /// The start of a sentence, such as "A dialog", without any page text.
    pub description: String,
    pub target_opens_with_enter: bool,
}

#[doc(hidden)]
pub fn click_destination(
    capture: &Map<String, Value>,
    record: &NonTypeClassificationRecord,
    url: &str,
) -> Option<String> {
    record.activation_destination_origin.as_ref()?;
    let nodes = parse_flattened_dom_nodes(capture).ok()?;
    DomClassificationBatch::new(&nodes).click_destination(record.activation_backend_node_id, url)
}

impl ClickHit {
    #[doc(hidden)]
    pub fn from_capture(capture: &Map<String, Value>, hit: u64, requested: u64) -> Option<Self> {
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
            target_opens_with_enter: nodes
                .iter()
                .find(|node| node.backend_node_id == requested)
                .is_some_and(opens_with_enter),
        })
    }

    #[doc(hidden)]
    pub fn within_single_control(
        capture: &Map<String, Value>,
        hit: &BackendNodeIdentity,
        expected: &NonTypeClassificationRecord,
    ) -> bool {
        parse_flattened_dom_nodes(capture)
            .ok()
            .and_then(|nodes| single_control_hit(&nodes, hit, expected))
            .is_some()
    }

    #[doc(hidden)]
    pub fn row_ancestors(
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
        let click = cerebellum_permissions::authorization::Action::Click;
        let granted_hazards =
            cerebellum_permissions::authorization::target_hazards(click, Some(expected)).ok()?;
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
                || !within_click_permission(expected, &live, &granted_hazards)
                || (backend == *path.last()? && live != *expected)
            {
                return None;
            }
        }
        Some(path)
    }
}

fn within_click_permission(
    expected: &NonTypeClassificationRecord,
    live: &NonTypeClassificationRecord,
    granted: &BTreeSet<cerebellum_permissions::authorization::HazardClass>,
) -> bool {
    live.required_tier <= expected.required_tier
        && (!live.credential || expected.credential)
        && (!live.financial || expected.financial)
        && live.activation_destination_origin == expected.activation_destination_origin
        && cerebellum_permissions::authorization::target_hazards(
            cerebellum_permissions::authorization::Action::Click,
            Some(live),
        )
        .is_ok_and(|hazards| hazards.is_subset(granted))
}

fn role(node: &RawDomNode) -> Option<&'static str> {
    node.attributes
        .get("role")?
        .split_ascii_whitespace()
        .find_map(|token| {
            ["generic", "none", "presentation"]
                .into_iter()
                .find(|role| role.eq_ignore_ascii_case(token))
                .or_else(|| known_role(token))
        })
}

fn click_control(node: &RawDomNode) -> bool {
    match node.local_name.as_str() {
        "button" | "input" | "select" | "textarea" | "summary" => true,
        "a" | "area" if node.attributes.contains_key("href") => true,
        _ => role(node).is_some_and(|role| CONTROL_ROLES.contains(&role)),
    }
}

fn opens_with_enter(node: &RawDomNode) -> bool {
    matches!(node.local_name.as_str(), "select" | "summary")
        || role(node) == Some("combobox")
        || (click_control(node)
            && node.attributes.get("aria-haspopup").is_some_and(|value| {
                matches!(
                    value.as_str(),
                    "true" | "menu" | "listbox" | "tree" | "grid" | "dialog"
                )
            }))
}

pub(super) fn has_closed_shadow_root(node: &Value) -> bool {
    node["shadowRootType"] == "closed"
        || node
            .get("shadowRoots")
            .and_then(Value::as_array)
            .is_some_and(|roots| roots.iter().any(|root| root["shadowRootType"] == "closed"))
}

pub(super) fn has_open_shadow_root(node: &Value) -> bool {
    node.get("shadowRoots")
        .and_then(Value::as_array)
        .is_some_and(|roots| roots.iter().any(|root| root["shadowRootType"] == "open"))
}

fn independent_control(node: &RawDomNode) -> bool {
    click_control(node)
        || node.has_closed_shadow_root
        || matches!(
            node.local_name.as_str(),
            "iframe" | "frame" | "embed" | "object"
        )
        || (matches!(node.local_name.as_str(), "audio" | "video")
            && node.attributes.contains_key("controls"))
        || node
            .attributes
            .get("tabindex")
            .map(String::as_str)
            .is_some_and(nonnegative_tabindex)
        || node.attributes.get("contenteditable").is_some_and(|value| {
            value.is_empty()
                || value.eq_ignore_ascii_case("true")
                || value.eq_ignore_ascii_case("plaintext-only")
        })
}

fn nonnegative_tabindex(value: &str) -> bool {
    // HTML parses the leading integer, ignoring trailing non-digits. Avoid
    // overflowing on an attribute with more digits than a Rust integer holds.
    let value = value.trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
    let (negative, digits) = match value.as_bytes().first() {
        Some(b'-') => (true, &value[1..]),
        Some(b'+') => (false, &value[1..]),
        _ => (false, value),
    };
    digits.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && (!negative
            || digits
                .bytes()
                .take_while(u8::is_ascii_digit)
                .all(|digit| digit == b'0'))
}

fn single_control_hit(
    nodes: &[RawDomNode],
    hit: &BackendNodeIdentity,
    expected: &NonTypeClassificationRecord,
) -> Option<()> {
    if expected.activation_target_identity != expected.node_identity {
        return None;
    }
    let by_id: HashMap<_, _> = nodes.iter().map(|node| (node.node_id, node)).collect();
    let by_backend: HashMap<_, _> = nodes
        .iter()
        .map(|node| (node.backend_node_id, node))
        .collect();
    if by_id.len() != nodes.len() || by_backend.len() != nodes.len() {
        return None;
    }
    let target = *by_backend.get(&expected.activation_backend_node_id)?;
    let hit_node = *by_backend.get(&element_of_pseudo(nodes, hit.backend_node_id))?;
    if !click_control(target) || hit_node == target {
        return None;
    }

    let target_path = dom_ancestors(target, &by_id)?;
    let hit_path = dom_ancestors(hit_node, &by_id)?;
    let boundary = |node: &&RawDomNode| {
        node.local_name.starts_with('#') || node.assigned_slot_backend_node_id.is_some()
    };
    let target_ancestors: HashSet<_> = target_path
        .iter()
        .take_while(|node| !boundary(node))
        .map(|node| node.node_id)
        .collect();
    let end = hit_path
        .iter()
        .take_while(|node| !boundary(node))
        .position(|node| target_ancestors.contains(&node.node_id))?;
    let ancestor = hit_path[end];
    if matches!(ancestor.local_name.as_str(), "html" | "body") {
        return None;
    }
    // Check both complete paths: aria-hidden and aria-disabled can be set on
    // a container, and a fieldset can disable the control it contains.
    let unavailable = |node: &&RawDomNode| {
        (node.local_name == "fieldset" && node.attributes.contains_key("disabled"))
            || ["aria-hidden", "aria-disabled"].into_iter().any(|attr| {
                node.attributes
                    .get(attr)
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"))
            })
    };
    if target.attributes.contains_key("disabled")
        || hit_node.attributes.contains_key("disabled")
        || target_path.iter().any(unavailable)
        || hit_path.iter().any(unavailable)
    {
        return None;
    }

    let batch = DomClassificationBatch::new(nodes);
    let classify = |node: &RawDomNode| {
        let identity =
            BackendNodeIdentity::new(&hit.target_id, &hit.frame_id, node.backend_node_id).ok()?;
        batch
            .classify(
                &identity,
                expected.document_epoch,
                &expected.current_top_level_origin,
            )
            .ok()
    };
    if !expected.still_holds(&classify(target)?) {
        return None;
    }
    let mut children = HashMap::<_, Vec<_>>::new();
    for node in nodes {
        children.entry(node.parent_id).or_default().push(node);
        if let Some(slot) = node
            .assigned_slot_backend_node_id
            .and_then(|id| by_backend.get(&id))
        {
            children.entry(Some(slot.node_id)).or_default().push(node);
        }
    }
    let mut pending: Vec<_> = if ancestor.node_id == target.node_id {
        hit_path[..end].to_vec()
    } else {
        vec![ancestor]
    };
    let mut visited = HashSet::new();
    while let Some(node) = pending.pop() {
        if !visited.insert(node.node_id) || node.node_id == target.node_id {
            continue;
        }
        if independent_control(node) {
            return None;
        }
        if node.local_name == "label" {
            let label = classify(node)?;
            if label.activation_target_identity != label.node_identity
                && label.activation_target_identity != expected.node_identity
            {
                return None;
            }
        }
        if ancestor.node_id != target.node_id {
            pending.extend(
                children
                    .get(&Some(node.node_id))
                    .into_iter()
                    .flatten()
                    .copied(),
            );
        }
    }

    // The permission already covers a plain click anywhere on this page, so
    // the field's box can use a listener to open the control. Every element on
    // the hit path still has to fit the original tier, hazards and destination.
    let granted = cerebellum_permissions::authorization::target_hazards(
        cerebellum_permissions::authorization::Action::Click,
        Some(expected),
    )
    .ok()?;
    for node in &hit_path[..=end] {
        let live = classify(node)?;
        if (live.activation_target_identity != live.node_identity
            && live.activation_target_identity != expected.node_identity)
            || !within_click_permission(expected, &live, &granted)
        {
            return None;
        }
    }
    Some(())
}

fn dom_ancestors<'a>(
    mut node: &'a RawDomNode,
    by_id: &HashMap<u64, &'a RawDomNode>,
) -> Option<Vec<&'a RawDomNode>> {
    let mut path = Vec::new();
    for _ in 0..=64 {
        path.push(node);
        let Some(parent) = node.parent_id else {
            return Some(path);
        };
        node = *by_id.get(&parent)?;
    }
    None
}

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    /// The element that gets a press at a point of a web component. For text
    /// that the component shows, `DOM.getNodeForLocation` names the component
    /// itself, but the press goes to the slot inside it that shows the text.
    pub(super) fn component_hit<C: NavigationClock>(
        &mut self,
        component: &BackendNodeIdentity,
        session_id: &str,
        position: BrowserClickPosition,
        deadline: Instant,
        clock: &mut C,
    ) -> Result<u64, NavigationDriveError> {
        let point = self.press_client_point(&component.frame_id, position, deadline, clock)?;
        let mut ask = |method: &str, params: Value| {
            self.command_response(
                method,
                params.as_object().cloned(),
                Some(session_id.into()),
                deadline,
                None,
                None,
                clock,
            )
            .map(|response| response.result.unwrap_or_default())
        };
        let world = ask(
            "Page.createIsolatedWorld",
            serde_json::json!({"frameId":component.frame_id,"worldName":"cerebellum-press-guard"}),
        )?;
        let element = ask(
            "Runtime.evaluate",
            serde_json::json!({
                "contextId":world.get("executionContextId"),
                "expression":format!("({})({},{})", crate::browser::functions::ELEMENT_AT, point.x_css, point.y_css),
            }),
        )?;
        let Some(object) = element
            .get("result")
            .and_then(|found| found["objectId"].as_str())
        else {
            return Ok(component.backend_node_id);
        };
        let described = ask("DOM.describeNode", serde_json::json!({"objectId":object}))?;
        Ok(described
            .get("node")
            .and_then(|node| node["backendNodeId"].as_u64())
            .filter(|backend| *backend > 0)
            .unwrap_or(component.backend_node_id))
    }

    /// What lies over the target at the point, if anything does. `hit` becomes
    /// the closer hit where it named only the web component around the target.
    pub(super) fn click_interceptor<C: NavigationClock>(
        &mut self,
        identity: &BackendNodeIdentity,
        attachment: &AttachedTarget,
        hit: &mut u64,
        position: BrowserClickPosition,
        deadline: Instant,
        clock: &mut C,
    ) -> Result<Option<u64>, ClickDriveError> {
        if *hit == identity.backend_node_id {
            return Ok(None);
        }
        let response = self
            .command_response(
                "DOM.describeNode",
                Some(Map::from_iter([
                    ("backendNodeId".into(), identity.backend_node_id.into()),
                    ("depth".into(), (-1).into()),
                    ("pierce".into(), true.into()),
                ])),
                Some(attachment.session_id.clone()),
                deadline,
                None,
                None,
                clock,
            )
            .map_err(ClickDriveError::Navigation)?;
        if response.error.is_some() {
            return Err(unavailable_position("target_dom_read failed"));
        }
        let described = response.result.ok_or(ClickDriveError::Navigation(
            NavigationDriveError::CdpFailure,
        ))?;
        let contains = |backend| {
            described_node_contains(&described, backend).map_err(ClickDriveError::Navigation)
        };
        if contains(*hit)? {
            return Ok(None);
        }
        let covering = self
            .command_response(
                "DOM.describeNode",
                Some(Map::from_iter([("backendNodeId".into(), (*hit).into())])),
                Some(attachment.session_id.clone()),
                deadline,
                None,
                None,
                clock,
            )
            .map_err(ClickDriveError::Navigation)?
            .result
            .unwrap_or_default();
        if covering.get("node").is_some_and(has_open_shadow_root) {
            let component = BackendNodeIdentity {
                backend_node_id: *hit,
                ..identity.clone()
            };
            let shown = self
                .component_hit(
                    &component,
                    &attachment.session_id,
                    position,
                    deadline,
                    clock,
                )
                .map_err(ClickDriveError::Navigation)?;
            if contains(shown)? {
                *hit = shown;
                return Ok(None);
            }
        }
        Ok(Some(*hit))
    }

    pub(super) fn verify_ref_click<C: NavigationClock>(
        &mut self,
        identity: &BackendNodeIdentity,
        attachment: &AttachedTarget,
        revalidation: Option<(
            u64,
            &str,
            Option<&NonTypeClassificationRecord>,
            Option<&shown::Shown>,
        )>,
        interceptor: Option<u64>,
        deadline: Instant,
        clock: &mut C,
    ) -> Result<(), ClickDriveError> {
        let Some((epoch, url, expected, words)) = revalidation else {
            return Ok(());
        };
        let nodes = self
            .flattened_dom_nodes_before(attachment, deadline, clock)
            .map_err(ClickDriveError::Navigation)?;
        if let Some(backend) = interceptor {
            let hit = BackendNodeIdentity {
                backend_node_id: backend,
                ..identity.clone()
            };
            if nodes.as_ref().is_ok_and(|nodes| {
                expected.is_some_and(|expected| single_control_hit(nodes, &hit, expected).is_some())
            }) {
                return shown::check(nodes.as_ref().unwrap(), identity.backend_node_id, words)
                    .map(|_| ())
                    .map_err(|change| ClickDriveError::words_changed(change, false));
            }
            let opens_with_enter = nodes
                .as_ref()
                .ok()
                .and_then(|nodes| {
                    nodes
                        .iter()
                        .find(|node| node.backend_node_id == identity.backend_node_id)
                })
                .is_some_and(opens_with_enter);
            return Err(self.describe_interceptor(
                &attachment.session_id,
                backend,
                opens_with_enter,
                deadline,
                clock,
            ));
        }
        let actual = nodes.as_ref().map_err(Clone::clone).and_then(|nodes| {
            let identity = BackendNodeIdentity {
                backend_node_id: element_of_pseudo(nodes, identity.backend_node_id),
                ..identity.clone()
            };
            build_non_type_classification(nodes, &identity, epoch, &document_origin(url)?)
        });
        // Authorization binds the complete original record, including its
        // source node and activated ancestor, rather than just its severity.
        match (expected, &actual) {
            (Some(expected), Ok(actual)) if expected.still_holds(actual) => {
                shown::check(nodes.as_ref().unwrap(), identity.backend_node_id, words)
                    .map(|_| ())
                    .map_err(|change| ClickDriveError::words_changed(change, false))
            }
            (None, Err(_)) => Ok(()),
            _ => Err(ClickDriveError::ClassificationChanged),
        }
    }

    pub(super) fn describe_interceptor<C: NavigationClock>(
        &mut self,
        session_id: &str,
        backend: u64,
        opens_with_enter: bool,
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
        let mut detail = serde_json::json!({
            "hit_backend_node_id":backend,
            "hit_role":match kind {
                Some(Kind::Role(word) | Kind::Tag(word)) => word,
                None => "another element",
            },
            "hit_name":null,
            "hit_inside_target":false,
        });
        if opens_with_enter {
            detail["target_opens_with_enter"] = Value::Bool(true);
        }
        ClickDriveError::Intercepted(detail)
    }
}
