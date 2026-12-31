//! A background typing call stopped part-way, from the wire to the log: the
//! scripted platform posts no real input.

use super::turn_stop_driver;
use cerebellum::for_tests::{consent_planes, consent_service, script_desktop};
use cerebellum_computer::app_state::source::{
    AppStateReadError, AppStateSource, ElementActionError, ElementHandle, RawAppState, ReadBounds,
};
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_desktop::computer_capability::ComputerPlane;
use cerebellum_desktop::for_tests::root::ComputerPlaneFixture;
use cerebellum_permissions::test_support::HANG_GUARD;
use serde_json::{json, Value};
use std::sync::Arc;
use subc_protocol::{Frame, FrameType};

#[allow(dead_code)]
#[path = "../support/turn_stop_vectors.rs"]
mod turn_stop_vectors;

const APP: &str = "com.example.Editor";
const CALL_KEY: &str = "pf:stopped-typing";

struct NoFocusedField;

impl AppStateSource for NoFocusedField {
    fn read_app_state(
        &self,
        _: &ProcessGrant,
        _: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        Ok(RawAppState {
            roots: Vec::new(),
            focused: None,
            unreadable_subtrees: 0,
            limits_hit: Default::default(),
        })
    }

    fn focused_element(
        &self,
        _: &ProcessGrant,
    ) -> Result<Option<ElementHandle>, ElementActionError> {
        Ok(None)
    }
}

fn typing_request(corr: u64) -> Frame {
    Frame::build(
        FrameType::Request,
        cerebellum::wire::control_flags(),
        7,
        1,
        corr,
        serde_json::to_vec(&json!({
            "name": "computer_use",
            "call_key": CALL_KEY,
            "arguments": {"action": "type", "target": APP, "text": "abc"},
        }))
        .unwrap(),
    )
    .unwrap()
}

async fn next_reply(rx: &mut tokio::sync::mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .expect("the call answers")
        .unwrap()
}

#[tokio::test]
async fn a_stopped_typing_call_says_how_many_key_events_were_sent() {
    let mut planes = consent_planes();
    Arc::make_mut(&mut planes.computer_admitted).insert("computer.type".into());
    let sequence = Arc::new(turn_stop_driver::Sequence::default());
    let script = sequence.clone();
    let activity = cerebellum_core::activity::ActivityLog::in_memory();
    let plane = Arc::new(
        ComputerPlane::with_synthetic_driver(move || {
            turn_stop_driver::Driver::scripted(script.clone())
        })
        .with_permission_liveness(cerebellum_desktop::for_tests::permissions::live_for_test())
        .with_session_lock_for_test(Some(false))
        .with_app_state_source(Arc::new(NoFocusedField))
        .with_activity(activity.clone()),
    );
    script_desktop(&mut planes, plane.clone());
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let request = typing_request(811);
    cerebellum::handle_frame_for_test(request.clone(), &tx, &planes)
        .await
        .unwrap();
    let service = consent_service(&planes).unwrap();
    let question = service.card(7, 1).await;
    assert!(service.answer(
        question.header.corr,
        cerebellum::cingulate_client::ScriptedAnswer::Answered(json!({"decision":"allow_30m"}))
    ));
    tokio::select! {
        _ = sequence.posted.notified() => {},
        early = rx.recv() => panic!(
            "typing must reach the scripted platform: {}",
            String::from_utf8_lossy(&early.unwrap().body)
        ),
        _ = tokio::time::sleep(HANG_GUARD) => panic!("the scripted typing never paused"),
    }
    cerebellum::handle_frame_for_test(turn_stop_vectors::cancel(&request), &tx, &planes)
        .await
        .unwrap();

    let reply = next_reply(&mut rx).await;
    assert_eq!(reply.header.corr, 811);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["outcome"], "dispatch_outcome_unknown", "{body}");
    assert_eq!(body["detail"]["held_state"], "none_held", "{body}");
    assert_eq!(
        body["remedy"],
        "The typing was stopped after 2 key events were sent, counting presses and releases, \
         not characters. No key is still held. The app may have received some of them. Read the \
         app before you type again.",
        "{body}"
    );
    assert_eq!(
        *sequence.events.lock().unwrap(),
        [(0, false), (1, false)],
        "nothing is posted after the stop"
    );

    assert!(activity.flush(HANG_GUARD));
    let log = activity.lines();
    let lines: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{log}");
    assert_eq!(lines[0]["what"], "computer.type", "{log}");
    assert_eq!(lines[1]["id"], lines[0]["id"], "{log}");
    assert_eq!(lines[1]["how"], "cancelled", "{log}");

    // The same call sent again is answered from its record, not typed again.
    cerebellum::handle_frame_for_test(typing_request(812), &tx, &planes)
        .await
        .unwrap();
    let again = next_reply(&mut rx).await;
    assert_eq!(again.header.corr, 812);
    let again: Value = serde_json::from_slice(&again.body).unwrap();
    assert_eq!(again["outcome"], body["outcome"], "{again}");
    assert_eq!(again["remedy"], body["remedy"], "{again}");
    assert_eq!(sequence.events.lock().unwrap().len(), 2);
}
