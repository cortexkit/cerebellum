//! A key press on a page that lies about its focus, or moves it. Typing has the
//! same cases in `tests/browser_session_wire.rs`.

use super::*;
use crate::browser::keys::{Key, KeyTarget};
use serde_json::json;

#[cfg(target_os = "linux")]
mod real_chrome;

const ORIGIN: &str = "https://page.example";

#[derive(Default)]
struct ScriptedPage {
    /// The page takes the focus away as soon as its field gets it.
    steals_focus: bool,
    /// The page takes the focus away right after it was checked.
    steals_after_check: bool,
    focused: bool,
    arrived: bool,
    sent: Vec<String>,
    replies: VecDeque<Vec<u8>>,
}

fn dom() -> Value {
    json!({"nodes":[
        {"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"},
        {"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"localName":"input","attributes":[]}
    ]})
}

impl CdpPipeIo for ScriptedPage {
    fn write_frame(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let bytes = bytes.strip_suffix(b"\0").unwrap_or(bytes);
        let command: Value = serde_json::from_slice(bytes).unwrap();
        let method = command["method"].as_str().unwrap();
        let params = &command["params"];
        self.sent.push(match params["type"].as_str() {
            Some(kind) => format!("{method} {kind}"),
            None => method.into(),
        });
        let result = match method {
            "DOM.getFlattenedDocument" => dom(),
            "DOM.focus" => {
                self.focused = !self.steals_focus;
                json!({})
            }
            "Page.createIsolatedWorld" => json!({"executionContextId":7}),
            "DOM.resolveNode" => {
                let world = if params["executionContextId"] == 7 {
                    "isolated"
                } else {
                    "page"
                };
                json!({"object":{"objectId":world}})
            }
            "Runtime.callFunctionOn" => {
                let function = params["functionDeclaration"].as_str().unwrap();
                let value = if params["objectId"] == "page" {
                    // Here the page's own functions answer.
                    true
                } else if function.contains("addEventListener") {
                    let focused = self.focused;
                    self.focused &= !self.steals_after_check;
                    focused
                } else {
                    self.arrived || self.focused
                };
                json!({"result":{"value":value}})
            }
            "Input.dispatchKeyEvent" => {
                self.arrived |= self.focused;
                json!({})
            }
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

fn press(
    page: ScriptedPage,
) -> (
    Result<BrowserClickOutcome, ClickDriveError>,
    bool,
    Vec<String>,
) {
    let node = BackendNodeIdentity::new("target-own", "frame-own", 2).unwrap();
    let mut driver =
        CdpNavigationDriver::new(page, CdpTransport::new(), CdpFrameDecoder::default());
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
    let target = KeyTarget {
        shown: None,
        key: Key::Enter,
        expected: classify_flattened_document(dom().as_object().unwrap(), &node, 1, ORIGIN)
            .unwrap(),
        node,
        origin: ORIGIN.into(),
    };
    let mut pressed = false;
    let result = driver.press_key_classified("route-own", &target, 5_000, &mut |event| {
        pressed |= matches!(event, BrowserInputEvent::KeyPress);
    });
    (result, pressed, driver.pipe.sent)
}

fn assert_focus_lost(result: &Result<BrowserClickOutcome, ClickDriveError>) {
    assert!(
        matches!(result, Err(ClickDriveError::Intercepted(detail))
            if detail["reason_code"] == "type_focus_not_ready"),
        "{result:?}"
    );
}

#[test]
fn a_page_cannot_claim_the_focus_for_a_key_press() {
    let (result, pressed, sent) = press(ScriptedPage {
        steals_focus: true,
        ..ScriptedPage::default()
    });
    assert_focus_lost(&result);
    assert!(!pressed);
    assert!(
        sent.iter().all(|sent| !sent.starts_with("Input.")),
        "{sent:?}"
    );
}

#[test]
fn a_key_that_missed_the_page_is_not_reported_as_pressed() {
    let (result, pressed, sent) = press(ScriptedPage {
        steals_after_check: true,
        ..ScriptedPage::default()
    });
    assert_focus_lost(&result);
    // The key was sent, so the reply says that the press may have worked.
    assert!(pressed);
    assert!(
        sent.contains(&"Input.dispatchKeyEvent keyUp".into()),
        "{sent:?}"
    );
}

#[test]
fn nothing_comes_between_the_focus_check_and_the_key() {
    let (result, pressed, sent) = press(ScriptedPage::default());
    assert!(
        matches!(result, Ok(BrowserClickOutcome::KeyPressed { .. })),
        "{result:?}"
    );
    assert!(pressed);
    let key = sent
        .iter()
        .position(|sent| sent == "Input.dispatchKeyEvent keyDown")
        .unwrap();
    assert_eq!(sent[key - 1], "Runtime.callFunctionOn", "{sent:?}");
}
