//! A background typing call stopped part-way, from the wire to the journal: the
//! scripted platform posts no real input.

use super::{turn_stop_driver, *};
use crate::test_support::HANG_GUARD;
use cerebellum_computer::app_state::source::{
    AppStateReadError, AppStateSource, ElementActionError, ElementHandle, RawAppState, ReadBounds,
};
use cerebellum_computer::platform::ProcessGrant;
use subc_protocol::{Frame, FrameType};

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
        crate::wire::control_flags(),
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

/// The dispatcher's own cancellation row, as the journal keeps it.
fn journaled_cancellation(plane: &ScriptedComputerPlane) -> Value {
    let bytes = plane
        .audit
        .request(|audit| Ok(audit.journal().export_bytes()))
        .wait(None)
        .unwrap();
    serde_json::Deserializer::from_slice(&bytes)
        .into_iter::<Value>()
        .filter_map(|entry| {
            let material = entry.unwrap().get("completed_result")?.clone();
            let material: Vec<u8> = serde_json::from_value(material).unwrap();
            let result: Value = serde_json::from_slice(&material).unwrap();
            result
                .to_string()
                .contains("posts_returned")
                .then_some(result)
        })
        .last()
        .expect("the stopped typing has a finalized row")
}

#[tokio::test]
async fn a_stopped_typing_call_says_how_many_key_events_were_sent() {
    let mut planes = crate::computer_consent_wire_tests::planes();
    Arc::make_mut(&mut planes.computer_admitted).insert("computer.type".into());
    let sequence = Arc::new(turn_stop_driver::Sequence::default());
    let script = sequence.clone();
    let plane = Arc::new(
        ComputerPlane::with_synthetic_driver(
            computer_audit(crate::JournalPersistence::Isolated).unwrap(),
            move || turn_stop_driver::Driver::scripted(script.clone()),
        )
        .with_permission_liveness(live_for_test())
        .with_session_lock_for_test(Some(false))
        .with_app_state_source(Arc::new(NoFocusedField)),
    );
    planes.computer_for_test = Some(plane.clone());
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let request = typing_request(811);
    crate::handle_frame_for_test(request.clone(), &tx, &planes)
        .await
        .unwrap();
    let service = planes.consent_test.as_ref().unwrap();
    let question = service.card(7, 1).await;
    assert!(service.answer(
        question.header.corr,
        crate::cingulate_client::ScriptedAnswer::Answered(json!({"decision":"allow_30m"}))
    ));
    tokio::select! {
        _ = sequence.posted.notified() => {},
        early = rx.recv() => panic!(
            "typing must reach the scripted platform: {}",
            String::from_utf8_lossy(&early.unwrap().body)
        ),
        _ = tokio::time::sleep(HANG_GUARD) => panic!("the scripted typing never paused"),
    }
    crate::handle_frame_for_test(crate::turn_stop_vectors::cancel(&request), &tx, &planes)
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

    let row = journaled_cancellation(&plane).to_string();
    assert!(row.contains(r#""posts_returned":2"#), "{row}");
    assert!(row.to_lowercase().contains("cancelled"), "{row}");

    // The same call sent again is answered from its record, not typed again.
    crate::handle_frame_for_test(typing_request(812), &tx, &planes)
        .await
        .unwrap();
    let again = next_reply(&mut rx).await;
    assert_eq!(again.header.corr, 812);
    let again: Value = serde_json::from_slice(&again.body).unwrap();
    assert_eq!(again["outcome"], body["outcome"], "{again}");
    assert_eq!(again["remedy"], body["remedy"], "{again}");
    assert_eq!(sequence.events.lock().unwrap().len(), 2);
}
