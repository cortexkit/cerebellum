use super::*;
use serde_json::json;

const CONTROL: u64 = 6;
const OUTLINE: u64 = 8;
const LABEL: u64 = 9;
const TRIGGER: u64 = 10;

fn element(id: u64, parent: u64, tag: &str, attributes: &[&str]) -> Value {
    json!({"nodeId":id,"backendNodeId":id,"parentId":parent,"nodeType":1,"localName":tag,"attributes":attributes})
}

fn field() -> Vec<Value> {
    vec![
        json!({"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"}),
        element(2, 1, "html", &[]),
        element(3, 2, "body", &[]),
        element(4, 3, "mat-form-field", &[]),
        element(5, 4, "div", &["class", "wrapper"]),
        element(
            CONTROL,
            5,
            "mat-select",
            &["role", "combobox", "id", "role", "tabindex", "0"],
        ),
        element(7, 5, "div", &["class", "outline-wrapper"]),
        element(OUTLINE, 7, "div", &["class", "outline"]),
        element(LABEL, 7, "div", &["class", "floating-label"]),
        element(TRIGGER, CONTROL, "div", &["class", "trigger"]),
    ]
}

fn admitted(nodes: &[Value], hit: u64) -> bool {
    let capture = json!({"nodes":nodes});
    let capture = capture.as_object().unwrap();
    let identity = |backend| BackendNodeIdentity::new("target", "frame", backend).unwrap();
    let expected =
        classify_flattened_document(capture, &identity(CONTROL), 1, "https://example.com").unwrap();
    ClickHit::within_single_control(capture, &identity(hit), &expected)
}

#[test]
fn material_control_accepts_decorations_and_its_own_listener() {
    let mut nodes = field();
    nodes.push(element(11, CONTROL, "button", &[]));
    assert!(admitted(&nodes, OUTLINE));
    assert!(admitted(&nodes, LABEL));
    assert!(admitted(&nodes, TRIGGER));
    assert!(!admitted(&nodes, 11));
    nodes[6]["attributes"] = json!(["onclick", "openDropdown()"]);
    assert!(admitted(&nodes, OUTLINE));
}

#[test]
fn label_for_the_control_is_not_a_second_control() {
    let mut nodes = field();
    nodes[5] = element(CONTROL, 5, "select", &["id", "role"]);
    nodes[8] = element(LABEL, 7, "label", &["for", "role"]);
    assert!(admitted(&nodes, OUTLINE));
    assert!(admitted(&nodes, LABEL));
    // A label in the field can instead activate a control outside the field.
    nodes[8]["attributes"] = json!(["for", "other"]);
    nodes.push(element(11, 3, "input", &["id", "other"]));
    assert!(!admitted(&nodes, OUTLINE));
}

#[test]
fn backdrop_and_banner_are_not_part_of_the_field() {
    let mut nodes = field();
    nodes.push(element(11, 3, "div", &["class", "backdrop"]));
    nodes.push(element(12, 3, "div", &["role", "banner"]));
    assert!(!admitted(&nodes, 11));
    assert!(!admitted(&nodes, 12));
}

#[test]
fn a_second_control_or_embedded_content_in_the_field_refuses() {
    for (tag, attrs) in [
        ("button", vec!["aria-label", "Clear"]),
        ("a", vec!["href", "/another"]),
        ("div", vec!["role", "slider"]),
        ("div", vec!["role", "menuitemcheckbox"]),
        ("div", vec!["role", "unknown-role MENUITEMRADIO"]),
        ("span", vec!["tabindex", "  +0x"]),
        ("div", vec!["contenteditable", "plaintext-only"]),
        ("summary", vec![]),
        ("iframe", vec![]),
    ] {
        let mut nodes = field();
        nodes.push(element(11, 7, tag, &attrs));
        assert!(!admitted(&nodes, OUTLINE), "{tag} {attrs:?}");
    }
    let mut nodes = field();
    let mut host = element(11, 5, "widget-host", &[]);
    host["shadowRoots"] = json!([{"nodeId":12,"shadowRootType":"closed"}]);
    nodes.push(host);
    assert!(!admitted(&nodes, OUTLINE));

    let mut nodes = field();
    nodes.push(element(11, 5, "widget-host", &[]));
    nodes.push(json!({"nodeId":12,"backendNodeId":12,"parentId":11,"nodeType":11,"localName":"#document-fragment","shadowRootType":"closed"}));
    assert!(!admitted(&nodes, OUTLINE));
}

#[test]
fn disabled_hidden_or_inert_targets_do_not_borrow_the_hit() {
    for (target_attributes, wrapper_attributes) in [
        (json!(["role", "combobox", "disabled", ""]), json!([])),
        (
            json!(["role", "combobox", "aria-disabled", "true"]),
            json!([]),
        ),
        (json!(["role", "combobox"]), json!(["aria-hidden", "true"])),
        (json!([]), json!([])),
    ] {
        let mut nodes = field();
        nodes[5]["attributes"] = target_attributes;
        nodes[6]["attributes"] = wrapper_attributes;
        assert!(!admitted(&nodes, OUTLINE));
    }
    let mut nodes = field();
    nodes[5] = element(CONTROL, 5, "a", &["href", "/next"]);
    assert!(
        !admitted(&nodes, OUTLINE),
        "the hit has a different destination"
    );
}

#[test]
fn the_hit_cannot_cross_the_controls_shadow_root() {
    let mut nodes = field();
    let mut host = element(11, 5, "widget-host", &[]);
    host["shadowRoots"] = json!([{"nodeId":12,"shadowRootType":"open"}]);
    nodes.push(host);
    nodes.push(json!({"nodeId":12,"backendNodeId":12,"nodeType":11,"localName":"#document-fragment","shadowRootType":"open"}));
    nodes[5]["parentId"] = json!(12);
    assert!(!admitted(&nodes, OUTLINE));
    assert!(admitted(&nodes, TRIGGER));
}
