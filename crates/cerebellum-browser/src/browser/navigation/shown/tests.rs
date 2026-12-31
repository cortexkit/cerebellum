use super::*;

fn node(id: u64, parent: u64, name: &str, text: Option<&str>) -> RawDomNode {
    RawDomNode {
        node_id: id,
        parent_id: (parent != 0).then_some(parent),
        backend_node_id: id,
        local_name: name.into(),
        text: text.map(str::to_owned),
        attributes: HashMap::new(),
        assigned_slot_backend_node_id: None,
        pseudo_backend_node_ids: Vec::new(),
        has_closed_shadow_root: false,
        has_open_shadow_root: false,
    }
}

fn text(id: u64, parent: u64, words: &str) -> RawDomNode {
    node(id, parent, "#text", Some(words))
}

fn list(row_name: &str, other_entries: &[&str], control_name: &str) -> Vec<RawDomNode> {
    let mut nodes = vec![node(1, 0, "ul", None)];
    for (i, name) in std::iter::once(row_name)
        .chain(other_entries.iter().copied())
        .enumerate()
    {
        let id = (i as u64 + 1) * 10;
        nodes.extend([
            node(id, 1, "li", None),
            text(id + 1, id, name),
            node(id + 2, id, "button", None),
            text(id + 3, id + 2, control_name),
        ]);
    }
    nodes
}

fn shown(nodes: &[RawDomNode], backend: u64) -> Shown {
    Index::new(nodes).shown(backend).unwrap()
}

#[test]
fn reused_entries_with_the_same_button_do_not_match() {
    let rows = ["Beta 700 € paid", "Cypress 990 € paid", "Delta 430 € paid"];
    let before = shown(&list("Acme 1,200 € paid", &rows, "Delete"), 12);
    for moved in ["Beta 700 € paid", "Zebra 3,588 € paid"] {
        let now = shown(&list(moved, &rows, "Delete"), 12);
        let remedy = before.compare(&now).unwrap_err().remedy();
        assert!(
            remedy.contains("\"Delete\" in \"Acme 1,200 € paid Delete\""),
            "{remedy}"
        );
        assert!(remedy.contains(moved), "{remedy}");
    }
}

#[test]
fn a_counter_and_cart_status_can_change_without_replacing_the_entry() {
    let rows = [
        "Beta 32 Add to cart 5 minutes ago",
        "Cypress 67 Add to cart 8 minutes ago",
    ];
    let before = shown(
        &list(
            "Acme 26 Oak invoice Add to cart 3 minutes ago 5",
            &rows,
            "Save for later",
        ),
        12,
    );
    let now = shown(
        &list(
            "Acme 26 Oak invoice In cart 4 minutes ago 6",
            &rows,
            "Save for later",
        ),
        12,
    );
    assert_eq!(before.compare(&now), Ok(()));
}

#[test]
fn a_control_can_change_numbers_but_not_its_words() {
    let button = |label| shown(&list("", &[], label), 12);
    assert_eq!(button("Cart (1)").compare(&button("Cart (2)")), Ok(()));
    assert_eq!(button("Like, 999").compare(&button("Like, 1,204")), Ok(()));
    assert!(button("Follow").compare(&button("Following")).is_err());
    assert_eq!(button("Following").compare(&button("Following")), Ok(()));
}

#[test]
fn cjk_words_are_paired_and_single_character_words_count() {
    let others = ["出版社北星", "株式会社中葉"];
    let before = shown(&list("東京駅西改札", &others, "削除"), 12);
    let now = shown(&list("東京駅東改札", &others, "削除"), 12);
    assert_eq!(before.compare(&now), Ok(()));
    let now = shown(&list("大平森林公園", &others, "削除"), 12);
    assert!(before.compare(&now).is_err());
    let old = shown(&list("A", &["B"], "Delete"), 12);
    assert!(old
        .compare(&shown(&list("C", &["B"], "Delete"), 12))
        .is_err());
}

#[test]
fn entries_hold_no_more_than_the_first_sixty_four_words() {
    let names = |last| {
        (0..64)
            .map(|i| format!("word{i}"))
            .chain([String::from(last)])
            .collect::<Vec<_>>()
            .join(" ")
    };
    let before = shown(&list(&names("tail"), &["Other"], "Delete"), 12);
    let now = shown(&list(&names("other-tail"), &["Other"], "Delete"), 12);
    let entry = before.entry.as_ref().unwrap();
    assert_eq!(entry.words.len(), 64);
    assert_eq!(entry.own.len(), 64);
    assert!(entry.preview.chars().count() <= 80);
    assert_eq!(before.compare(&now), Ok(()));
}

#[test]
fn an_entry_without_siblings_or_distinguishing_words_is_not_checked() {
    let after = shown(&list("Beta", &[], "Delete"), 12);
    assert_eq!(
        shown(&list("Acme", &[], "Delete"), 12).compare(&after),
        Ok(())
    );
    let rows = ["Acme", "Acme"];
    assert_eq!(
        shown(&list("Acme", &rows, "Delete"), 12).compare(&after),
        Ok(())
    );
}

#[test]
fn nested_lists_use_the_innermost_entry_with_words_beyond_the_control() {
    let page = |outer: &str, inner: &str| {
        let mut nodes = list(outer, &["Other outer"], "Open");
        let mut nested = list(inner, &["Other inner"], "Delete");
        for node in &mut nested {
            node.node_id += 100;
            node.backend_node_id += 100;
            node.parent_id = node.parent_id.map(|id| id + 100).or(Some(10));
        }
        nodes.extend(nested);
        nodes
    };
    let before = shown(&page("outer old", "inner A"), 112);
    let changed_outer = shown(&page("outer new", "inner A"), 112);
    assert_eq!(before.compare(&changed_outer), Ok(()));
    assert!(before
        .compare(&shown(&page("outer old", "replacement B"), 112))
        .is_err());
    let before = shown(&page("Alder oak old 101", ""), 112);
    assert!(before
        .compare(&shown(&page("Birch ash new 909", ""), 112))
        .is_err());
}

#[test]
fn editable_values_do_not_identify_the_control_or_the_entry() {
    let page = |value: &str| {
        let mut nodes = list("Acme", &["Other"], "Save");
        let mut edit = node(50, 10, "div", None);
        edit.attributes
            .insert("contenteditable".into(), "true".into());
        let mut input = node(51, 10, "input", None);
        input.attributes.insert("value".into(), value.into());
        nodes.extend([
            edit,
            text(52, 50, value),
            input,
            node(53, 10, "textarea", None),
            text(54, 53, value),
        ]);
        nodes
    };
    let a = page("some private words not read");
    let b = page("other private words never disclosed");
    for backend in [12, 50, 51, 52, 53, 54] {
        let before = shown(&a, backend);
        assert!(!before.preview.contains("private"));
        assert_eq!(before.compare(&shown(&b, backend)), Ok(()));
    }
}

#[test]
fn option_words_include_numbers_and_follow_the_label_attribute() {
    let mut option = node(2, 1, "option", None);
    option.attributes.insert("label".into(), "Size\t42".into());
    let mut nodes = vec![
        node(1, 0, "select", None),
        option,
        text(3, 2, "fallback label"),
    ];
    let before = shown(&nodes, 2);
    assert_eq!(before.option_label.as_deref(), Some("Size 42"));
    nodes[1].attributes.insert("label".into(), "Size 43".into());
    let remedy = before.compare(&shown(&nodes, 2)).unwrap_err().remedy();
    assert!(
        remedy.contains("\"Size 43\" now, not \"Size 42\""),
        "{remedy}"
    );
}

#[test]
fn the_words_of_a_custom_option_include_numbers() {
    for role in ["option", "menuitemradio", "treeitem"] {
        let mut option = node(1, 0, "div", None);
        option.attributes.insert("role".into(), role.into());
        let mut nodes = [option, text(2, 1, "Size 42")];
        let before = shown(&nodes, 1);
        assert_eq!(before.compare(&shown(&nodes, 1)), Ok(()));
        nodes[1].text = Some("Size 43".into());
        let remedy = before.compare(&shown(&nodes, 1)).unwrap_err().remedy();
        assert!(
            remedy.contains("this option says \"Size 43\" now, not \"Size 42\""),
            "{remedy}"
        );
    }
}

#[test]
fn a_shadow_control_uses_its_slotted_words_not_the_fallback() {
    let mut placed = text(2, 1, "Follow");
    placed.assigned_slot_backend_node_id = Some(5);
    let mut nodes = vec![
        node(1, 0, "x-widget", None),
        placed,
        node(3, 1, "#document-fragment", None),
        node(4, 3, "button", None),
        node(5, 4, "slot", None),
        text(6, 5, "Fallback"),
    ];
    let before = shown(&nodes, 4);
    assert_eq!(before.preview.as_ref(), "Follow");
    nodes[1].text = Some("Following".into());
    assert!(before.compare(&shown(&nodes, 4)).is_err());
}

#[test]
fn shown_cost_for_five_thousand_elements() {
    // A list with 5,000 elements, plus its text nodes and the list container.
    let labels: Vec<_> = (0..2499)
        .map(|i| format!("Company {i} 1,200 € paid"))
        .collect();
    let rows: Vec<_> = labels.iter().map(String::as_str).collect();
    let nodes = list("Acme 700 € paid", &rows, "Delete");
    assert_eq!(
        nodes.iter().filter(|n| n.local_name != "#text").count(),
        5001
    );
    let mut samples = Vec::new();
    for _ in 0..15 {
        let start = std::time::Instant::now();
        let index = Index::new(&nodes);
        for i in 1..=2500 {
            std::hint::black_box(index.shown(i * 10 + 2).unwrap());
        }
        samples.push(start.elapsed());
    }
    samples.sort();
    println!(
        "shown words for 5,000 elements and 2,500 button refs: median {:?}",
        samples[7]
    );
}
