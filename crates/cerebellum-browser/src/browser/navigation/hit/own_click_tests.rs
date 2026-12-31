use super::tests::{attached_driver, flattened_dom_node, layout_metrics, FakeClock, PAGE_URL};
use super::*;
use serde_json::json;

#[test]
fn classified_ref_click_accepts_single_control_outline_unless_a_clear_button_appeared() {
    let document = json!({"nodes":[
        {"nodeId":1,"backendNodeId":10,"nodeType":9,"localName":"#document"},
        flattened_dom_node(2,Some(1),12,"mat-form-field",&[]),
        flattened_dom_node(3,Some(2),42,"mat-select",&["role","combobox","tabindex","0"]),
        flattened_dom_node(4,Some(2),43,"div",&["class","outline"]),
    ]});
    let identity = BackendNodeIdentity::new("target-own", "frame-main", 42).unwrap();
    let record =
        classify_flattened_document(document.as_object().unwrap(), &identity, 7, PAGE_URL).unwrap();
    for clear_button in [false, true] {
        let mut live = document.clone();
        if clear_button {
            live["nodes"]
                .as_array_mut()
                .unwrap()
                .push(flattened_dom_node(
                    5,
                    Some(2),
                    44,
                    "button",
                    &["aria-label", "Clear"],
                ));
        }
        let quad = json!({"quads":[[10,20,210,20,210,52,10,52]]});
        let mut results = vec![
            json!({}),
            document.clone(),
            quad.clone(),
            json!({}),
            quad,
            layout_metrics(0.0, 0.0, 1280.0, 713.0),
            json!({"backendNodeId":43,"frameId":"frame-main"}),
            json!({"node":{"backendNodeId":42}}),
            json!({"node":{"backendNodeId":43}}),
            json!({}),
            json!({}),
            json!({}),
            live,
        ];
        results.extend(if clear_button {
            vec![json!({"nodes":[{"role":{"value":"group"}}]}), json!({})]
        } else {
            actuation::order_tests::press_replies(true)
        });
        let mut driver = attached_driver(
            results
                .into_iter()
                .enumerate()
                .map(|(i, result)| json!({"id":i+1,"sessionId":"session-own","result":result})),
        );
        let mut events = Vec::new();
        let result = driver.click_with_clock(
            "route-own",
            &identity,
            1000,
            &mut |event| events.push(event),
            Some((7, PAGE_URL, Some(&record), None)),
            &mut FakeClock::new(),
        );
        if clear_button {
            let Err(ClickDriveError::Intercepted(detail)) = result else {
                panic!("expected a refusal, got {result:?}");
            };
            assert_eq!(detail["hit_backend_node_id"], 43);
            assert_eq!(detail["target_opens_with_enter"], true);
            assert!(events.is_empty());
        } else {
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(events.len(), 2);
        }
    }
}

#[test]
fn a_hit_on_a_links_pseudo_element_is_a_hit_on_the_link() {
    // As Chrome 158 answers: the `::after` stands only inside its element.
    let after = json!([{"nodeId":9,"backendNodeId":90,"nodeType":1,"nodeName":"::after","localName":"::after","attributes":[],"pseudoType":"after"}]);
    let mut link = flattened_dom_node(3, Some(2), 42, "a", &["href", "/open"]);
    link["pseudoElements"] = after.clone();
    let document = json!({"nodes":[
        {"nodeId":1,"backendNodeId":10,"nodeType":9,"localName":"#document"},
        flattened_dom_node(2,Some(1),12,"div",&[]),
        link,
        flattened_dom_node(4,Some(2),43,"button",&[]),
    ]});
    let nodes = parse_flattened_dom_nodes(document.as_object().unwrap()).unwrap();
    assert_eq!(nodes.len(), 4);
    assert_eq!(element_of_pseudo(&nodes, 90), 42);
    assert_eq!(element_of_pseudo(&nodes, 43), 43);

    let link = json!({"node":{"backendNodeId":42,"pseudoElements":after}});
    let link = link.as_object().unwrap();
    assert!(described_node_contains(link, 90).unwrap());
    assert!(!described_node_contains(link, 43).unwrap());
}

#[test]
fn a_components_text_over_its_own_button_does_not_cover_the_button() {
    // Chrome names the component (12) for text that its button (42) shows in a
    // slot (55). Something else that the page puts there is still refused.
    let document = json!({"nodes":[
        {"nodeId":1,"backendNodeId":10,"nodeType":9,"localName":"#document"},
        flattened_dom_node(2,Some(1),12,"x-button",&[]),
        flattened_dom_node(3,Some(2),42,"button",&["type","button"]),
        flattened_dom_node(4,Some(3),55,"slot",&[]),
    ]});
    let identity = BackendNodeIdentity::new("target-own", "frame-main", 42).unwrap();
    let record =
        classify_flattened_document(document.as_object().unwrap(), &identity, 7, PAGE_URL).unwrap();
    for (inside, pressed) in [(55, true), (12, false)] {
        let quad = json!({"quads":[[10,20,210,20,210,52,10,52]]});
        let mut results = vec![
            json!({}),
            document.clone(),
            quad.clone(),
            json!({}),
            quad,
            layout_metrics(0.0, 0.0, 1280.0, 713.0),
            json!({"backendNodeId":12,"frameId":"frame-main"}),
            json!({"node":{"backendNodeId":42,"children":[{"backendNodeId":55}]}}),
            json!({"node":{"backendNodeId":12,"shadowRoots":[{"backendNodeId":13,"shadowRootType":"open"}]}}),
            json!({"executionContextId":7}),
            json!({"result":{"objectId":"shown"}}),
            json!({"node":{"backendNodeId":inside}}),
            json!({}),
            json!({}),
            json!({}),
            document.clone(),
        ];
        if pressed {
            results.extend(actuation::order_tests::press_replies(true));
        } else {
            results.extend([json!({"nodes":[{"role":{"value":"group"}}]}), json!({})]);
        }
        let mut driver = attached_driver(
            results
                .into_iter()
                .enumerate()
                .map(|(i, result)| json!({"id":i+1,"sessionId":"session-own","result":result})),
        );
        let mut events = Vec::new();
        let result = driver.click_with_clock(
            "route-own",
            &identity,
            1000,
            &mut |event| events.push(event),
            Some((7, PAGE_URL, Some(&record), None)),
            &mut FakeClock::new(),
        );
        assert_eq!(result.is_ok(), pressed, "{result:?}");
        assert_eq!(events.len(), if pressed { 2 } else { 0 });
    }
}
