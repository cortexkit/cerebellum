use super::*;
use serde_json::json;
use state_text::{Filters, RenderInput, RenderedState, Zoom};

const URL: &str = "https://editor.example/";

fn element(id: u64, parent: u64, tag: &str, attributes: &[&str]) -> Value {
    json!({"nodeId":id,"parentId":parent,"backendNodeId":id,"nodeType":1,
           "nodeName":tag.to_ascii_uppercase(),"localName":tag,"attributes":attributes})
}

fn ax(id: u64, role: &str, name: &str, kids: &[u64]) -> Value {
    json!({"nodeId":id.to_string(),"ignored":false,"backendDOMNodeId":id,
           "role":{"value":role},"name":{"value":name},
           "childIds":kids.iter().map(u64::to_string).collect::<Vec<_>>()})
}

fn editable(mut node: Value, property: &str) -> Value {
    node["properties"] = json!([{"name":"editable","value":{"type":"token","value":property}}]);
    node
}

fn capture(nodes: Vec<Value>, mut dom: Vec<Value>) -> BrowserSnapshotObservation {
    dom.insert(
        0,
        json!({"nodeId":1,"backendNodeId":1,"nodeType":9,"nodeName":"#document"}),
    );
    let dom = json!({"nodes":dom});
    snapshot_from_capture(
        &nodes,
        dom.as_object().unwrap(),
        "tab",
        "frame",
        1,
        URL,
        URL,
    )
    .unwrap()
}

fn captured_ref(observation: &BrowserSnapshotObservation, backend: u64) -> &RefRecord {
    observation
        .refs
        .iter()
        .find(|reference| {
            reference
                .backend_identity
                .as_ref()
                .is_some_and(|identity| identity.backend_node_id == backend)
        })
        .unwrap()
}

fn render(
    observation: &BrowserSnapshotObservation,
    roles: Vec<String>,
    target: Option<u64>,
    max_bytes: usize,
) -> RenderedState {
    state_text::render_with_capture_status(
        &RenderInput {
            records: &observation.records,
            facts: &observation.facts,
            page_url: URL,
            snapshot_id: "test",
            zoom: target.map(|backend| {
                let reference = &captured_ref(observation, backend).captured.reference;
                Zoom {
                    requested: reference,
                    target: Some(reference),
                }
            }),
            filters: &Filters { text: None, roles },
            max_bytes,
        },
        observation.ax_truncated || observation.refs_truncated,
    )
}

#[test]
fn explicit_editors_use_textbox_presentation_but_keep_their_raw_targets() {
    let observation = capture(
        vec![
            ax(1, "RootWebArea", "Editors", &[2, 3, 4, 5, 6, 8, 9]),
            ax(2, "LabelText", "Notes", &[]),
            editable(ax(3, "generic", "", &[]), "richtext"),
            editable(ax(4, "generic", "", &[]), "richtext"),
            editable(ax(5, "generic", "Labelled", &[]), "richtext"),
            editable(ax(6, "generic", "", &[7]), "plaintext"),
            ax(7, "StaticText", "inner value", &[]),
            editable(ax(8, "textbox", "Explicit role", &[]), "richtext"),
            ax(9, "button", "Save", &[]),
        ],
        vec![
            element(2, 1, "label", &["for", "notes"]),
            element(3, 1, "div", &["id", "notes", "contenteditable", "true"]),
            element(4, 1, "div", &["contenteditable", ""]),
            element(
                5,
                1,
                "div",
                &["contenteditable", "TRUE", "aria-label", "Labelled"],
            ),
            element(6, 1, "div", &["contenteditable", "Plaintext-Only"]),
            element(7, 6, "span", &[]),
            element(8, 1, "div", &["contenteditable", "true", "role", "textbox"]),
            element(9, 1, "button", &[]),
        ],
    );
    let outline = render(&observation, vec![], None, 4096);
    let filtered = render(&observation, vec!["textbox".into()], None, 4096);
    let all_roles = observation
        .records
        .iter()
        .map(|record| record.role.clone())
        .collect();
    let shared_ax = render(&observation, all_roles, None, 4096);
    let pipe_ax =
        crate::snapshot_store::render_ax_text(&observation.records, &observation.facts, 4096)
            .unwrap();
    for (backend, label) in [
        (3, ""),
        (4, ""),
        (5, " Labelled"),
        (6, ""),
        (8, " Explicit role"),
    ] {
        let target = captured_ref(&observation, backend);
        let reference = &target.captured.reference;
        let raw_role = if backend == 8 { "textbox" } else { "generic" };
        assert_eq!(target.raw_role.as_deref(), Some(raw_role));
        assert_eq!(target.captured.role, raw_role);
        assert!(target.classification.is_ok());
        for shown in [&outline, &filtered, &shared_ax] {
            assert!(
                shown.printed_refs.contains(reference),
                "{backend}: {}",
                shown.text
            );
            assert!(
                shown
                    .text
                    .lines()
                    .any(|line| line.trim() == format!("{reference} textbox{label}")),
                "{}",
                shown.text
            );
            assert!(!shown.text.contains("inner value"), "{}", shown.text);
        }
        assert!(pipe_ax.printed_refs.contains(reference));
        assert!(pipe_ax
            .text
            .contains(&format!("{reference} textbox{label}\n")));
    }
    let label = &captured_ref(&observation, 2).captured.reference;
    assert!(outline.text.contains(&format!("{label} LabelText Notes")));
    assert!(!filtered.printed_refs.contains(label));
    assert!(outline.text.contains("button Save"));
    assert_eq!(captured_ref(&observation, 4).captured.nth, 1);
}

#[test]
fn editable_descendants_and_conflicting_evidence_do_not_create_fields() {
    let mut disabled = editable(ax(10, "generic", "AX disabled", &[]), "richtext");
    disabled["properties"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"disabled","value":{"value":true}}));
    let mut ignored = editable(ax(11, "generic", "Ignored", &[]), "richtext");
    ignored["ignored"] = json!(true);
    let observation = capture(
        vec![
            ax(
                1,
                "RootWebArea",
                "Editors",
                &[2, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14],
            ),
            editable(ax(2, "generic", "Host", &[3, 4]), "richtext"),
            editable(ax(3, "generic", "Nested", &[]), "richtext"),
            editable(ax(4, "generic", "Inherited", &[]), "richtext"),
            editable(ax(5, "generic", "Invalid", &[]), "richtext"),
            editable(ax(6, "generic", "False", &[]), "richtext"),
            ax(7, "generic", "Missing AX evidence", &[]),
            editable(ax(8, "generic", "Hidden", &[]), "richtext"),
            editable(ax(9, "generic", "DOM disabled", &[]), "richtext"),
            disabled,
            ignored,
            editable(ax(12, "button", "Meaningful role", &[]), "richtext"),
            editable(ax(13, "generic", "Wrong DOM node", &[]), "richtext"),
            ax(14, "generic", "Wrapper", &[]),
        ],
        vec![
            element(2, 1, "div", &["contenteditable", "true"]),
            element(3, 2, "div", &["contenteditable", "true"]),
            element(4, 2, "div", &[]),
            element(5, 1, "div", &["contenteditable", " true "]),
            element(6, 1, "div", &["contenteditable", "false"]),
            element(7, 1, "div", &["contenteditable", "true"]),
            element(8, 1, "div", &["contenteditable", "true", "hidden", ""]),
            element(
                9,
                1,
                "div",
                &["contenteditable", "true", "aria-disabled", "true"],
            ),
            element(10, 1, "div", &["contenteditable", "true"]),
            element(11, 1, "div", &["contenteditable", "true"]),
            element(12, 1, "div", &["contenteditable", "true", "role", "button"]),
            element(14, 1, "div", &[]),
        ],
    );
    let projected: Vec<_> = observation
        .records
        .iter()
        .filter(|record| record.role == "textbox")
        .map(|record| record.name.as_str())
        .collect();
    assert_eq!(projected, ["Host"]);
    assert!(observation
        .records
        .iter()
        .any(|record| record.role == "button" && record.name == "Meaningful role"));
    assert!(!observation
        .records
        .iter()
        .any(|record| record.name == "Ignored"));
}

fn field_value(value: &str) -> BrowserSnapshotObservation {
    let mut field = ax(3, "textbox", "Notes", &[4]);
    field["value"] = json!({"type":"string","value":value});
    capture(
        vec![
            ax(1, "RootWebArea", "", &[2]),
            ax(2, "form", "Form", &[3]),
            field,
            ax(4, "StaticText", "inner value", &[]),
        ],
        vec![
            element(2, 1, "form", &[]),
            element(3, 2, "textarea", &[]),
            element(4, 3, "span", &[]),
        ],
    )
}

#[test]
fn direct_unfiltered_field_zoom_includes_value_beyond_the_preview() {
    let value = format!("{}\n\ttail", "a".repeat(295));
    let observation = field_value(&value);
    let zoom = render(&observation, vec![], Some(3), 5000);
    assert!(
        zoom.text
            .contains(&format!("Value: {} tail\n", "a".repeat(295))),
        "{}",
        zoom.text
    );
    for (roles, target) in [
        (vec![], None),
        (vec![], Some(2)),
        (vec![], Some(4)),
        (vec!["textbox".into()], Some(3)),
    ] {
        let preview = render(&observation, roles, target, 5000);
        assert!(
            preview
                .text
                .contains(&format!("Value: {}…", "a".repeat(199))),
            "{}",
            preview.text
        );
        assert!(!preview.text.contains("tail"), "{}", preview.text);
    }
}

#[test]
fn field_zoom_distinguishes_capture_cut_exact_limit_and_room_cut() {
    let exact = format!("{}tail", "a".repeat(MAX_VALUE_BYTES - 4));
    let at_limit = render(&field_value(&exact), vec![], Some(3), 5000);
    assert!(at_limit.text.contains(&format!("Value: {exact}\n")));
    assert!(!at_limit.text.contains("value cut"));

    // The four-byte scalar straddles the capture boundary. Its absence, not
    // the length of the saved prefix, proves the original value was clipped.
    let prefix = "a".repeat(MAX_VALUE_BYTES - 3);
    let clipped = format!("{prefix}🦀");
    let zoom = render(&field_value(&clipped), vec![], Some(3), 5000);
    assert!(zoom
        .text
        .contains(&format!("Value: {prefix}… [value cut]\n")));
    assert!(!zoom.text.contains(['🦀', '\u{fffd}']));

    let original = "🦀".repeat(100);
    let zoom = render(&field_value(&original), vec![], Some(3), 151);
    assert!(zoom.text.len() <= 151);
    assert_eq!(zoom.cut_lines, 0);
    let (_, value) = zoom.text.split_once(", Value: ").unwrap();
    let shown = value.strip_suffix("… [value cut]\n").unwrap();
    assert!(!shown.is_empty() && shown.chars().all(|c| c == '🦀'));
    assert!(shown.len() < original.len());
    assert_eq!(zoom.cut_bytes, original.len() - shown.len());
}

#[test]
fn generic_editor_zoom_keeps_protected_and_unknown_values_and_inner_text_out() {
    let value = format!("{}private-tail", "x".repeat(300));
    for (attributes, role, readable) in [
        (Some(vec!["contenteditable", "true"]), "textbox", true),
        (
            Some(vec!["contenteditable", "true", "id", "password"]),
            "textbox",
            false,
        ),
        (
            Some(vec!["contenteditable", "true", "autocomplete", "cc-number"]),
            "textbox",
            false,
        ),
        (None, "generic", false),
    ] {
        let mut field = editable(ax(2, "generic", "Editor", &[3]), "richtext");
        field["value"] = json!({"type":"string","value":value});
        let markup = attributes
            .map(|attributes| element(2, 1, "div", &attributes))
            .into_iter()
            .collect();
        let observation = capture(
            vec![
                ax(1, "RootWebArea", "", &[2]),
                field,
                ax(3, "StaticText", "private inner text", &[]),
            ],
            markup,
        );
        let zoom = render(&observation, vec![], Some(2), 5000);
        assert!(zoom.text.contains(&format!("{role} ")), "{}", zoom.text);
        assert_eq!(
            zoom.text.contains(&format!("Value: {value}\n")),
            readable,
            "{}",
            zoom.text
        );
        assert!(!zoom.text.contains("private inner text"), "{}", zoom.text);
        let filtered = render(&observation, vec![role.into(), "text".into()], None, 5000);
        assert!(
            !filtered.text.contains("private inner text"),
            "{}",
            filtered.text
        );
        assert!(!filtered.text.contains("private-tail"), "{}", filtered.text);
        assert_eq!(
            filtered.text.contains("Value: "),
            readable,
            "{}",
            filtered.text
        );
        let pipe_ax =
            crate::snapshot_store::render_ax_text(&observation.records, &observation.facts, 4096)
                .unwrap();
        assert_eq!(pipe_ax.text.contains(&value), readable, "{}", pipe_ax.text);
        assert!(
            !pipe_ax.text.contains("private inner text"),
            "{}",
            pipe_ax.text
        );
    }
}
