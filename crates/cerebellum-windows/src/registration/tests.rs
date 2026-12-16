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
