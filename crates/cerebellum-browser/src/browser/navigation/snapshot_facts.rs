use super::{classification_index::local_contenteditable, *};

/// A password input, a field with credential or payment autocomplete, or a
/// field whose name or id indicates a credential or payment value.
fn credential_or_payment_field(node: &RawDomNode) -> bool {
    let input_type = node
        .attributes
        .get("type")
        .map(String::as_str)
        .unwrap_or("text");
    input_type.eq_ignore_ascii_case("password")
        || node.attributes.get("autocomplete").is_some_and(|tokens| {
            tokens.split_ascii_whitespace().any(|token| {
                let token = token.to_ascii_lowercase();
                matches!(
                    token.as_str(),
                    "username" | "current-password" | "new-password" | "one-time-code"
                ) || token.starts_with("cc-")
            })
        })
        || ["name", "id"]
            .iter()
            .filter_map(|key| node.attributes.get(*key))
            .any(|name| {
                let name = name.to_ascii_lowercase();
                [
                    "password", "passwd", "secret", "token", "card", "cvv", "cvc", "iban",
                ]
                .iter()
                .any(|token| name.contains(token))
            })
}

fn hidden_or_disabled(node: &RawDomNode) -> bool {
    ["hidden", "disabled", "inert"]
        .iter()
        .any(|key| node.attributes.contains_key(*key))
        || ["aria-hidden", "aria-disabled", "aria-readonly"]
            .iter()
            .filter_map(|key| node.attributes.get(*key))
            .any(|value| value.eq_ignore_ascii_case("true"))
}

fn editing_host(node: &RawDomNode, by_node: &HashMap<u64, Option<&RawDomNode>>) -> bool {
    if local_contenteditable(node) != Some(true) || hidden_or_disabled(node) {
        return false;
    }
    let mut parent = node.parent_id;
    // Prove the editor is not nested in another editor, including ancestors that
    // Chrome skipped in AX. An incomplete or cyclic parent chain is not proof.
    for _ in 0..MAX_AX_DEPTH {
        let Some(ancestor) = parent.and_then(|id| by_node.get(&id).copied().flatten()) else {
            return false;
        };
        if hidden_or_disabled(ancestor) || local_contenteditable(ancestor) == Some(true) {
            return false;
        }
        if ancestor.local_name == "#document" {
            return true;
        }
        parent = ancestor.parent_id;
    }
    false
}

fn node_index(
    nodes: &[RawDomNode],
    id: impl Fn(&RawDomNode) -> u64,
) -> HashMap<u64, Option<&RawDomNode>> {
    let mut index = HashMap::with_capacity(nodes.len());
    for node in nodes {
        index
            .entry(id(node))
            .and_modify(|entry| *entry = None)
            .or_insert(Some(node));
    }
    index
}

/// Enrich read-side records with the facts proved by the matching DOM node.
/// AX refs, including their raw roles and ordinals, stay as captured for input.
pub(super) fn collect_dom_facts(
    observation: &mut BrowserSnapshotObservation,
    nodes: &[RawDomNode],
    page_url: Option<&str>,
    show_dom_details: bool,
) {
    let by_backend = node_index(nodes, |node| node.backend_node_id);
    let by_node = std::cell::OnceCell::new();
    let mut hosts = HashSet::new();
    for reference in &observation.refs {
        let Some(node) = reference
            .backend_identity
            .as_ref()
            .and_then(|identity| by_backend.get(&identity.backend_node_id).copied().flatten())
        else {
            continue;
        };
        let facts = observation
            .facts
            .entry(reference.captured.reference.clone())
            .or_default();
        let blocked = facts
            .states
            .iter()
            .any(|state| matches!(state.as_str(), "disabled" | "readonly"));
        if reference.raw_role.as_deref() == Some("generic")
            && facts.ax_editable
            && !blocked
            && editing_host(
                node,
                by_node.get_or_init(|| node_index(nodes, |node| node.node_id)),
            )
        {
            hosts.insert(reference.captured.reference.as_str());
        }

        // Keep AX-only reads from gaining field values just because they now
        // use the DOM to recognize an editor. The outline can read a value only
        // when there is no classification failure for its matched DOM node.
        if credential_or_payment_field(node) {
            facts.credential = Some(true);
        } else if show_dom_details
            && matches!(
                reference.classification,
                Ok(_) | Err(ClassificationUnavailable::NotCaptured)
            )
        {
            facts.credential = Some(false);
        }
        if !show_dom_details {
            continue;
        }
        facts.placeholder = node
            .attributes
            .get("placeholder")
            .filter(|placeholder| !placeholder.trim().is_empty())
            .map(|placeholder| truncate_ax_field(placeholder, MAX_NAME_BYTES));
        if facts.url.is_none() && matches!(node.local_name.as_str(), "a" | "area") {
            if let (Some(href), Some(page_url)) = (node.attributes.get("href"), page_url) {
                facts.url = Some(truncate_ax_field(
                    &state_text::resolve_href(href, page_url),
                    MAX_NAME_BYTES,
                ));
            }
        }
    }
    for record in &mut observation.records {
        if record
            .reference
            .as_deref()
            .is_some_and(|reference| hosts.contains(reference))
        {
            record.role = "textbox".into();
        }
    }
}
