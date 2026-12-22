//! Shared wire markers for an isolated suspended-launch supervisor and its consumer.

use std::time::Duration;
use subc_protocol::session::AppLaunchSuspended;
use subc_protocol::{Flags, Frame, FrameType};
use subc_transport::write_frame;
use tokio::io::AsyncWrite;

pub const LIMIT: Duration = Duration::from_secs(30);
pub const CONNECTION_ENV: &str = "CK_TEST_DAEMON_POLICY_CONNECTION";
pub const FIXTURE_ENV: &str = "CK_TEST_DAEMON_POLICY_FIXTURE";
pub const HELLO_CORR: u64 = 10;
pub const PAIR_READY: u64 = 11;
pub const CHECKED: u64 = 12;
pub const FINISH: u64 = 13;
pub const MODULE_ID: &str = "daemon-image-policy-fixture";
pub const LAUNCH_ID: &str = "owned-fixture";
pub const EXPECTED_IMAGE: &str = "expected.exe";

pub fn launch_request(fixture: &std::path::Path) -> AppLaunchSuspended {
    AppLaunchSuspended {
        image: fixture
            .join(EXPECTED_IMAGE)
            .into_os_string()
            .into_string()
            .unwrap(),
        arguments: vec![],
        working_directory: fixture.to_str().unwrap().into(),
    }
}

pub fn frame(ty: FrameType, corr: u64, body: Vec<u8>) -> Frame {
    Frame::build(ty, Flags(0), 0, 0, corr, body).unwrap()
}

pub fn envelope(frame: &Frame) -> (FrameType, u16, u32, u64) {
    (
        frame.header.ty,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
    )
}

pub fn marker(corr: u64) -> Frame {
    frame(FrameType::Request, corr, b"{}".to_vec())
}

pub async fn send(pipe: &mut (impl AsyncWrite + Unpin), frame: Frame) {
    write_frame(pipe, &frame)
        .await
        .expect("send isolated registration fixture frame");
}
