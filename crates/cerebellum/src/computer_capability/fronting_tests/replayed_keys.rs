//! A keyed chord sent again over a route that reads the other reply format.

use super::*;

const PLAIN: u16 = 8;
const CONTENT: u16 = 7;

fn chord(channel: u16, corr: u64) -> subc_protocol::Frame {
    subc_protocol::Frame::build_with_version(
        crate::PROTOCOL_VERSION,
        subc_protocol::FrameType::Request,
        crate::wire::control_flags(),
        channel,
        1,
        corr,
        serde_json::to_vec(&json!({
            "name": "computer_use",
            "call_key": "pf:replayed-chord",
            "arguments": {
                "action": "keys", "target": support::TARGET_BUNDLE_ID, "keys": ["command", "c"],
            },
        }))
        .unwrap(),
    )
    .unwrap()
}

/// The keys were sent once. Asking for the answer again in the format with
/// text parts must say so, as the first answer in that format would have, and
/// must not call it an error, or the agent sends the keys a second time.
#[tokio::test]
async fn a_repeated_chord_still_says_its_keys_were_sent_in_the_other_reply_format() {
    let mut planes = crate::computer_consent_wire_tests::planes();
    crate::model_view_tests::bind_content_reader(&planes);
    let mut facts = planes.routes.get(CONTENT, 1).unwrap();
    facts.consumer_capabilities = vec!["elicitation".into()];
    planes.routes.insert(PLAIN, 1, facts.clone());
    let desk = mail_desk();
    let screen = Screen::new(&desk);
    let driver_screen = screen.clone();
    planes.computer_for_test = Some(Arc::new(
        ComputerPlane::with_synthetic_driver(
            computer_audit(crate::JournalPersistence::Isolated).unwrap(),
            move || {
                turn_stop_driver::Driver::fronted(Box::new(FakeDriver {
                    screen: driver_screen.clone(),
                    hooks: None,
                    pointer_guard: None,
                    typed_text_guard: None,
                }))
            },
        )
        .with_permission_liveness(support::live_permissions())
        .with_session_lock_for_test(Some(false))
        .with_app_state_source(desk.source())
        .with_app_use(super::super::app_use::LiveAppUse::approved_for_test(
            AppUse::Background,
        ))
        .with_fronting_lock(FrontingLock::isolated())
        .with_fronting_bracket_admitted(true),
    ));
    Arc::make_mut(&mut planes.computer_admitted).insert("computer.keys".into());
    let carrier = support::ScriptedCarrier::answering(&["computer_30m"]);
    let mut consent = support::relayed(&carrier);
    consent.caller = crate::computer_grants::GrantCaller::new(
        facts.identity.conversation_key.clone(),
        facts.identity.agent_project_id.clone(),
        false,
    );
    planes
        .management
        .computer_grants()
        .require(
            &crate::computer_grants::GrantNeed::Takeover,
            &consent,
            &crate::CancelHandle::pending(),
        )
        .await
        .unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let mut replies = Vec::new();
    for (channel, corr) in [(PLAIN, 821), (CONTENT, 822)] {
        crate::handle_frame_for_test(chord(channel, corr), &tx, &planes)
            .await
            .unwrap();
        let reply = tokio::time::timeout(crate::test_support::HANG_GUARD, rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.header.corr, corr);
        replies.push(serde_json::from_slice::<Value>(&reply.body).unwrap());
    }

    let [first, again] = &replies[..] else {
        panic!("two answers");
    };
    assert_eq!(first["outcome"], "delivery_unconfirmed", "{first}");
    assert_eq!(&again["structuredContent"], first, "{again}");
    assert!(again.get("isError").is_none(), "{again}");
    assert!(again.get("errorCode").is_none(), "{again}");
    assert!(
        again["content"].as_array().unwrap().iter().any(|part| {
            part["text"].as_str().is_some_and(|text| {
                text.contains("Keys were sent to the app, but their effect couldn't be confirmed.")
            })
        }),
        "{again}"
    );
    assert_eq!(
        screen.log(),
        ["front:4242", "post", "restore:100"],
        "the chord was posted once"
    );
}
