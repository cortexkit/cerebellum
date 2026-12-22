use super::*;
use subc_protocol::Flags;

const CORR: u64 = 1 << 52;
const CREATE: &[u8] = br#"{"launch_id":"fixture","pid":21,"creation_time":23,"process_handle":24,"thread_handle":25}"#;

fn reply(ty: FrameType, channel: u16, epoch: u32, body: &[u8]) -> Frame {
    Frame::build(ty, Flags(0), channel, epoch, CORR, body.to_vec()).unwrap()
}

#[test]
fn create_reply_shape_and_active_operation_are_both_required() {
    let response = reply(FrameType::Response, 0, 0, CREATE);
    assert!(matches!(
        Reply::parse(&response, None),
        Ok(Reply::Unsolicited)
    ));
    assert!(matches!(
        Reply::parse(&response, Some(Expected::Create)),
        Ok(Reply::Created(_))
    ));
    assert!(Reply::parse(&response, Some(Expected::Settle)).is_err());

    for (channel, epoch) in [(1, 0), (0, 1)] {
        let response = reply(FrameType::Response, channel, epoch, CREATE);
        assert!(Reply::parse(&response, Some(Expected::Create)).is_err());
    }
    for body in [
        br#"{"process_handle":24}"#.as_slice(),
        br#"{"op":"app.launch_suspended","launch_id":"fixture","pid":21,"creation_time":23,"process_handle":24,"thread_handle":25}"#,
        br#"{"launch_id":"fixture","pid":21,"creation_time":23,"process_handle":24,"process_handle":27,"thread_handle":25}"#,
        b"{}",
    ] {
        assert!(Reply::parse(&reply(FrameType::Response, 0, 0, body), Some(Expected::Create)).is_err());
    }
}

#[test]
fn authentic_control_error_and_empty_settlement_are_distinct() {
    let error = reply(
        FrameType::Error,
        0,
        0,
        br#"{"code":"app_launch_unknown","message":"unknown launch"}"#,
    );
    assert!(matches!(
        Reply::parse(&error, Some(Expected::Create)),
        Ok(Reply::Rejected)
    ));
    assert!(matches!(
        Reply::parse(&error, Some(Expected::Settle)),
        Ok(Reply::Settled)
    ));
    assert!(matches!(Reply::parse(&error, None), Ok(Reply::Unsolicited)));
    let ack = reply(FrameType::Response, 0, 0, b"{}");
    assert!(matches!(
        Reply::parse(&ack, Some(Expected::Settle)),
        Ok(Reply::Settled)
    ));
    assert!(matches!(Reply::parse(&ack, None), Ok(Reply::Unsolicited)));
    let malformed = reply(FrameType::Error, 0, 0, CREATE);
    assert!(Reply::parse(&malformed, Some(Expected::Create)).is_err());
}

#[test]
fn ordinary_routed_response_is_not_a_launch_reply() {
    let route = reply(FrameType::Response, 7, 42, br#"{"result":"ok"}"#);
    assert!(matches!(
        Reply::parse(&route, Some(Expected::Create)),
        Ok(Reply::OtherTraffic)
    ));
}

fn launch_request() -> AppLaunchSuspended {
    AppLaunchSuspended {
        image: r"C:\fixture\Editor.exe".into(),
        arguments: vec![],
        working_directory: r"C:\fixture".into(),
    }
}

#[test]
fn writer_capacity_failure_retires_both_inactive_slots_and_the_first_permit() {
    let replies = LaunchReplies(Arc::new(Mutex::new(Slots::default())));
    Slots::lock(&replies.0).set_support(Support::Ready);
    let (writer, frames) = tokio::sync::mpsc::channel(1);
    for _ in 0..10 {
        assert!(replies.reserve_create(&writer, launch_request()).is_none());
        assert_eq!(writer.capacity(), 1);
        assert!(frames.is_empty());
    }
    let (writer, _) = tokio::sync::mpsc::channel(2);
    assert!(replies.reserve_create(&writer, launch_request()).is_none());
    let (writer, _frames) = tokio::sync::mpsc::channel(2);
    assert!(replies.reserve_create(&writer, launch_request()).is_some());
}

#[test]
fn writer_handoff_activates_only_the_create_and_waiter_loss_retires_settlement() {
    let replies = LaunchReplies(Arc::new(Mutex::new(Slots::default())));
    Slots::lock(&replies.0).set_support(Support::Ready);
    let (writer, mut frames) = tokio::sync::mpsc::channel(2);
    let stopped = replies.reserve_create(&writer, launch_request()).unwrap();
    assert_eq!(writer.capacity(), 0);
    assert_eq!(Slots::lock(&replies.0).expected(CORR), None);
    assert!(matches!(
        stopped.handoff(|| Err("stopped")),
        Some(Err("stopped"))
    ));
    assert!(frames.is_empty());
    assert_eq!(writer.capacity(), 2);

    let prepared = replies.reserve_create(&writer, launch_request()).unwrap();
    let sent = prepared.handoff(|| Ok::<_, ()>(())).unwrap().unwrap();
    let frame = frames.try_recv().unwrap();
    let corr = CORR + 2;
    assert_eq!(
        (
            frame.header.ty,
            frame.header.channel,
            frame.header.epoch,
            frame.header.corr
        ),
        (FrameType::Request, 0, 0, corr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&frame.body).unwrap(),
        serde_json::json!({
            "op": "app.launch_suspended", "image": r"C:\fixture\Editor.exe", "arguments": [], "working_directory": r"C:\fixture"
        })
    );
    assert_eq!(
        Slots::lock(&replies.0).expected(corr),
        Some(Expected::Create)
    );
    assert_eq!(Slots::lock(&replies.0).expected(corr + 1), None);
    assert_eq!(writer.capacity(), 1);
    drop(sent);
    assert_eq!(writer.capacity(), 2);
    assert!(frames.is_empty());
    let mut slots = Slots::lock(&replies.0);
    assert_eq!(slots.expected(corr + 1), None);
    assert!(matches!(slots.take_create(corr, false), Some(None)));
    assert!(slots.take_create(corr, false).is_none());
}

/// An owned reader with one active create, and the daemon's end of its stream.
fn reader_awaiting_a_create() -> (RegistrationReader, SentCreate, tokio::io::DuplexStream) {
    let replies = LaunchReplies(Arc::new(Mutex::new(Slots::default())));
    Slots::lock(&replies.0).set_support(Support::Ready);
    let (writer, _frames) = tokio::sync::mpsc::channel(2);
    let sent = replies
        .reserve_create(&writer, launch_request())
        .unwrap()
        .handoff(|| Ok::<_, ()>(()))
        .unwrap()
        .unwrap();
    let (module, daemon) = tokio::io::duplex(4096);
    let (reader, _) = tokio::io::split(Box::new(module) as Stream);
    let reader = RegistrationReader {
        reader: Some(reader),
        hello_corr: None,
        replies,
    };
    (reader, sent, daemon)
}

#[tokio::test]
async fn handles_on_a_wrong_frame_type_close_the_registration_without_adoption() {
    for ty in [FrameType::Push, FrameType::Request, FrameType::StreamData] {
        for body in [
            CREATE,
            br#"{"process_handle":24}"#.as_slice(),
            br#"{"thread_handle":25}"#,
        ] {
            let (reader, sent, mut daemon) = reader_awaiting_a_create();
            subc_transport::write_frame(&mut daemon, &reply(ty, 0, 0, body))
                .await
                .unwrap();
            let (result, reader) = reader.read_one().await;
            assert_eq!(result.unwrap_err(), MALFORMED_REPLY, "{ty:?}");
            assert_eq!(reader.replies.support(), LaunchSupport::LostReader);
            // The waiting launch learns that the reader is gone. It gets
            // neither an app nor a refusal that would prove no child exists.
            assert!(matches!(
                sent.receive(Duration::ZERO),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
            ));
            // The read half is dropped too, so nothing can be read later.
            let (result, _) = reader.read_one().await;
            assert!(matches!(result, Ok(None)));
        }
    }
}

#[tokio::test]
async fn a_daemon_request_sharing_an_active_create_number_reaches_dispatch() {
    let (reader, sent, mut daemon) = reader_awaiting_a_create();
    let request = reply(FrameType::Request, 0, 0, br#"{"op":"health.check"}"#);
    subc_transport::write_frame(&mut daemon, &request)
        .await
        .unwrap();
    let (result, reader) = reader.read_one().await;
    assert_eq!(result.unwrap(), Some(request));
    // The create still waits for its own reply on the open registration.
    assert_eq!(reader.replies.support(), LaunchSupport::Ready);
    assert_eq!(
        Slots::lock(&reader.replies.0).expected(CORR),
        Some(Expected::Create)
    );
    assert!(matches!(
        sent.receive(Duration::ZERO),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
}
