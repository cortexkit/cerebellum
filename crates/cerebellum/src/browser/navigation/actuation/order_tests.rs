//! A page can change at any moment, so nothing slow may come between the last
//! look at a target and the press.

use super::*;
use serde_json::json;

const ORIGIN: &str = "https://page.example";
const PRESS: &str = "Input.dispatchMouseEvent mousePressed";
const RELEASE: &str = "Input.dispatchMouseEvent mouseReleased";

pub(in crate::browser::navigation) fn press_replies(extra_node: bool) -> Vec<Value> {
    let mut replies = vec![
        json!({"executionContextId":7}),
        json!({"object":{"objectId":"approved"}}),
    ];
    if extra_node {
        replies.push(json!({"object":{"objectId":"other-hit"}}));
    }
    replies.extend([
        json!({"result":{"value":true}}),
        json!({}),
        json!({}),
        json!({"result":{"value":"reached"}}),
        json!({}),
    ]);
    replies
}

#[test]
fn press_guard_resolves_the_seen_node_only_when_its_object_is_not_already_bound() {
    let node = BackendNodeIdentity::new("target-own", "frame-own", 4).unwrap();
    for (alternate, seen, expected) in [
        (None, 4, vec![4]),
        (Some(7), 7, vec![4, 7]),
        (None, 8, vec![4, 8]),
    ] {
        let target = PressTarget {
            node: &node,
            alternate,
            seen,
            client: BrowserClickPosition {
                x_css: 10.0,
                y_css: 20.0,
            },
        };
        let mut resolved = Vec::new();
        CdpNavigationDriver::<SignInPage>::arm_press(&target, |method, params| {
            let result = match method {
                "Page.createIsolatedWorld" => json!({"executionContextId":7}),
                "DOM.resolveNode" => {
                    let backend = params["backendNodeId"].as_u64().unwrap();
                    resolved.push(backend);
                    json!({"object":{"objectId":format!("node-{backend}")}})
                }
                "Runtime.callFunctionOn" => {
                    assert_eq!(params["objectId"], "node-4");
                    assert_eq!(params["arguments"][4]["objectId"], format!("node-{seen}"));
                    json!({"result":{"value":true}})
                }
                _ => panic!("unexpected CDP command: {method}"),
            };
            Ok(result.as_object().unwrap().clone())
        })
        .unwrap();
        assert_eq!(resolved, expected);
    }
}

/// A sign-in form with one button, which is under every point, and a menu.
struct SignInPage {
    /// Where the form goes, and where the page sends it while Chrome prepares
    /// the click.
    action: &'static str,
    changes_to: &'static str,
    receipt: &'static str,
    entries: Option<(&'static str, &'static str)>,
    sent: Vec<String>,
    replies: VecDeque<Vec<u8>>,
}

fn dom(action: &str) -> Value {
    json!({"nodes":[
        {"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"},
        {"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"localName":"form","attributes":["method","post","action",action]},
        {"nodeId":3,"backendNodeId":3,"parentId":2,"nodeType":1,"localName":"input","attributes":["type","password"]},
        {"nodeId":4,"backendNodeId":4,"parentId":2,"nodeType":1,"localName":"button","attributes":[]},
        {"nodeId":5,"backendNodeId":5,"parentId":1,"nodeType":1,"localName":"select","attributes":[]},
        {"nodeId":6,"backendNodeId":6,"parentId":5,"nodeType":1,"localName":"option","attributes":["value","one"]}
    ]})
}

fn entry_dom(entry: &str) -> Value {
    json!({"nodes":[
        {"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"},
        {"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"localName":"ul","attributes":[]},
        {"nodeId":3,"backendNodeId":3,"parentId":2,"nodeType":1,"localName":"li","attributes":[]},
        {"nodeId":4,"backendNodeId":4,"parentId":3,"nodeType":1,"localName":"button","attributes":["aria-label","Delete"]},
        {"nodeId":5,"backendNodeId":5,"parentId":3,"nodeType":3,"localName":"#text","nodeValue":entry},
        {"nodeId":6,"backendNodeId":6,"parentId":2,"nodeType":1,"localName":"li","attributes":["aria-label","Cherry 3 Delete"]}
    ]})
}

impl CdpPipeIo for SignInPage {
    fn write_frame(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let bytes = bytes.strip_suffix(b"\0").unwrap_or(bytes);
        let command: Value = serde_json::from_slice(bytes).unwrap();
        let method = command["method"].as_str().unwrap();
        self.sent.push(match command["params"]["type"].as_str() {
            Some(kind) => format!("{method} {kind}"),
            None => method.into(),
        });
        let result = match method {
            "Network.enable" => {
                self.action = self.changes_to;
                if let Some((_, now)) = self.entries {
                    self.entries = Some((now, now));
                }
                json!({})
            }
            "Page.getLayoutMetrics" => json!({"cssVisualViewport":{
                "offsetX":0.0, "offsetY":0.0, "pageX":0.0, "pageY":0.0,
                "clientWidth":100.0, "clientHeight":100.0, "scale":1.0
            }}),
            "DOM.getNodeForLocation" => json!({"backendNodeId":4,"frameId":"frame-own"}),
            "DOM.getContentQuads" => json!({"quads":[[10,10,30,10,30,30,10,30]]}),
            "DOM.getFlattenedDocument" => self
                .entries
                .map_or_else(|| dom(self.action), |(entry, _)| entry_dom(entry)),
            "Page.createIsolatedWorld" => json!({"executionContextId":7}),
            "DOM.resolveNode" => json!({"object":{"objectId":"option"}}),
            "Runtime.callFunctionOn" if command["params"]["arguments"][0]["value"] == "arm" => {
                json!({"result":{"value":true}})
            }
            "Runtime.callFunctionOn" if command["params"]["arguments"][0]["value"] == "read" => {
                json!({"result":{"value":self.receipt}})
            }
            "Runtime.callFunctionOn" => json!({"result":{"value":{
                "selectionConfirmed":true, "value":"one", "selectedIndex":0
            }}}),
            _ => json!({}),
        };
        let reply = json!({"id":command["id"],"sessionId":command["sessionId"],"result":result});
        let mut reply = serde_json::to_vec(&reply).unwrap();
        reply.push(0);
        self.replies.push_back(reply);
        Ok(())
    }

    fn read(&mut self, destination: &mut [u8]) -> std::io::Result<PipeRead> {
        let Some(mut reply) = self.replies.pop_front() else {
            return Ok(PipeRead::WouldBlock);
        };
        if reply.len() > destination.len() {
            self.replies.push_front(reply.split_off(destination.len()));
        }
        destination[..reply.len()].copy_from_slice(&reply);
        Ok(PipeRead::Bytes(reply.len()))
    }
}

fn shows(changes_to: &'static str) -> CdpNavigationDriver<SignInPage> {
    let page = SignInPage {
        action: "/in",
        changes_to,
        receipt: "reached",
        entries: None,
        sent: Vec::new(),
        replies: VecDeque::new(),
    };
    let mut driver =
        CdpNavigationDriver::new(page, CdpTransport::new(), CdpFrameDecoder::default());
    driver.enable_connection_service();
    driver
        .identities
        .attach(Attachment {
            target_id: "target-own".into(),
            session_id: "session-own".into(),
            frame_ids: Vec::new(),
            context_key: "route-own".into(),
        })
        .unwrap();
    driver.attachment = Some(AttachedTarget {
        target_id: "target-own".into(),
        session_id: "session-own".into(),
        context_key: "route-own".into(),
    });
    driver
}

type Pressed = (Result<BrowserClickOutcome, ClickDriveError>, Vec<String>);

#[test]
fn reused_own_browser_entry_is_refused_before_any_input_goes_on_the_cdp_wire() {
    let node = BackendNodeIdentity::new("target-own", "frame-own", 4).unwrap();
    let capture = entry_dom("Acme 12");
    let capture = capture.as_object().unwrap();
    let classified = classify_flattened_document(capture, &node, 1, ORIGIN).unwrap();
    let words = shown::one_from_capture(capture, 4).unwrap();
    let mut driver = shows("/in");
    driver.pipe.entries = Some(("Acme 12", "Beta 24"));
    let result = driver.click_classified(
        "route-own",
        &node,
        1,
        ORIGIN,
        (Some(&classified), Some(&words)),
        5_000,
        &mut |_| panic!("a reused entry did not receive any input"),
    );
    let Err(ClickDriveError::TargetChanged {
        focused: false,
        remedy,
    }) = result
    else {
        panic!("expected a refusal for the changed entry: {result:?}");
    };
    assert!(
        remedy.contains("Acme 12") && remedy.contains("Beta 24"),
        "{remedy}"
    );
    assert!(
        !driver
            .pipe
            .sent
            .iter()
            .any(|method| method.starts_with("Input.")),
        "{:?}",
        driver.pipe.sent
    );
}

fn click_point(changes_to: &'static str) -> Pressed {
    let mut driver = shows(changes_to);
    let position = BrowserClickPosition {
        x_css: 20.0,
        y_css: 20.0,
    };
    let seen = driver
        .classify_point("route-own", position, 1, ORIGIN, 5_000)
        .unwrap()
        .unwrap();
    driver.pipe.sent.clear();
    let result =
        driver.click_point_classified("route-own", position, 1, ORIGIN, &seen, 5_000, &mut |_| {});
    (result, driver.pipe.sent)
}

/// The press that the approval of a saved login covers.
fn click_saved_login_button(changes_to: &'static str) -> Pressed {
    let button = BackendNodeIdentity::new("target-own", "frame-own", 4).unwrap();
    let mut seen =
        classify_flattened_document(dom("/in").as_object().unwrap(), &button, 1, ORIGIN).unwrap();
    assert!(seen.form_press.is_some());
    seen.bound_to_form_press = true;
    let mut driver = shows(changes_to);
    let result = driver.click_classified(
        "route-own",
        &button,
        1,
        ORIGIN,
        (Some(&seen), None),
        5_000,
        &mut |_| {},
    );
    (result, driver.pipe.sent)
}

#[test]
fn a_click_on_a_point_looks_at_it_last_and_then_presses() {
    let (result, sent) = click_point("/in");
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        sent,
        [
            "Page.enable",
            "Network.enable",
            "Page.setLifecycleEventsEnabled",
            "Page.getLayoutMetrics",
            "DOM.getNodeForLocation",
            "DOM.enable",
            "DOM.getFlattenedDocument",
            "Page.getLayoutMetrics",
            "Page.createIsolatedWorld",
            "DOM.resolveNode",
            "Runtime.callFunctionOn",
            PRESS,
            RELEASE,
            "Runtime.callFunctionOn",
            "Runtime.releaseObjectGroup",
        ]
    );
}

#[test]
fn a_click_on_an_element_looks_at_it_last_and_then_presses() {
    let (result, sent) = click_saved_login_button("/in");
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        sent[sent.len() - 12..],
        [
            "Page.enable",
            "Network.enable",
            "Page.setLifecycleEventsEnabled",
            "DOM.enable",
            "DOM.getFlattenedDocument",
            "Page.createIsolatedWorld",
            "DOM.resolveNode",
            "Runtime.callFunctionOn",
            PRESS,
            RELEASE,
            "Runtime.callFunctionOn",
            "Runtime.releaseObjectGroup",
        ]
    );
}

#[test]
fn press_guard_does_not_repeat_the_sign_in_press_approved_for_a_saved_login() {
    let node = BackendNodeIdentity::new("target-own", "frame-own", 4).unwrap();
    let mut classified =
        classify_flattened_document(dom("/in").as_object().unwrap(), &node, 1, ORIGIN).unwrap();
    assert!(classified.form_press.is_some());
    classified.bound_to_form_press = true;
    let mut driver = shows("/in");
    driver.pipe.receipt = "stopped";
    let result = crate::browser::click::retry_moved_click(Some(&classified), |_| {
        driver.click_classified(
            "route-own",
            &node,
            1,
            ORIGIN,
            (Some(&classified), None),
            5_000,
            &mut |_| {},
        )
    });
    assert_eq!(
        result,
        Err(ClickDriveError::Navigation(
            NavigationDriveError::TargetMoved
        ))
    );
    assert_eq!(
        driver
            .pipe
            .sent
            .iter()
            .filter(|method| *method == PRESS)
            .count(),
        1
    );
}

#[test]
fn a_choice_in_a_menu_looks_at_it_last_and_then_chooses() {
    let option = BackendNodeIdentity::new("target-own", "frame-own", 6).unwrap();
    let seen =
        classify_flattened_document(dom("/in").as_object().unwrap(), &option, 1, ORIGIN).unwrap();
    let mut driver = shows("/in");
    let result = driver.click_classified(
        "route-own",
        &option,
        1,
        ORIGIN,
        (Some(&seen), None),
        5_000,
        &mut |_| {},
    );
    assert!(result.is_ok(), "{result:?}");
    let sent = driver.pipe.sent;
    assert!(sent.contains(&"Page.setLifecycleEventsEnabled".to_owned()));
    assert_eq!(
        sent[sent.len() - 2..],
        ["DOM.getFlattenedDocument", "Runtime.callFunctionOn"]
    );
}

#[test]
fn a_target_that_changes_while_the_click_is_prepared_is_not_pressed() {
    for (result, sent) in [
        click_point("https://other.example/"),
        click_saved_login_button("/out"),
    ] {
        assert_eq!(result, Err(ClickDriveError::ClassificationChanged));
        assert!(sent.contains(&"Network.enable".to_owned()), "{sent:?}");
        assert!(!sent.contains(&PRESS.to_owned()), "{sent:?}");
    }
}
