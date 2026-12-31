use super::*;
use serde_json::json;

pub const ROUTE: Route = Route {
    channel: 7,
    epoch: 9,
};

pub fn launch(
    bridge: &UserBrowserBridge,
    name: &str,
    cancel: &CancelHandle,
) -> tokio::task::JoinHandle<ActionOutcome> {
    let bridge = bridge.clone();
    let command = json!({"action": name});
    let cancel = cancel.clone();
    tokio::spawn(async move { bridge.invoke(ROUTE, command, cancel).await })
}

#[cfg(unix)]
mod unix {
    use super::super::socket::{read_frame, test_listener, write_frame};
    use super::*;
    use cerebellum_bridge_protocol::{
        Frame, ParentAttestation, EXTENSION_ORIGIN, PROTOCOL_VERSION,
    };
    use cerebellum_permissions::test_support::HANG_GUARD;
    use std::path::PathBuf;
    use tokio::net::UnixStream;

    pub struct Fixture {
        pub bridge: UserBrowserBridge,
        pub(crate) listener: Option<BridgeListener>,
        pub(crate) directory: PathBuf,
        pub(crate) path: PathBuf,
    }

    impl Fixture {
        pub fn new(signed: bool) -> Self {
            Self::on(UserBrowserBridge::new(), signed)
        }

        pub(crate) fn on(bridge: UserBrowserBridge, signed: bool) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let directory = std::env::temp_dir().join(format!(
                "ck-bridge-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            cerebellum_core::private_fs::create_dir(&directory).unwrap();
            let path = directory.join("user-browser.sock");
            let listener = Some(test_listener(bridge.clone(), &path, signed).unwrap());
            Self {
                bridge,
                listener,
                directory,
                path,
            }
        }

        pub async fn connect(&self) -> (UnixStream, u64) {
            let mut stream = UnixStream::connect(&self.path).await.unwrap();
            write_frame(&mut stream, &hello()).await.unwrap();
            match bounded_read(&mut stream).await {
                Frame::HostAccepted {
                    protocol: PROTOCOL_VERSION,
                    epoch,
                } => {
                    session::read_contract(&mut stream, epoch).await;
                    (stream, epoch)
                }
                frame => panic!("unexpected admission {frame:?}"),
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.listener.take();
            std::fs::remove_dir_all(&self.directory).unwrap();
        }
    }

    pub(crate) fn hello() -> Frame {
        Frame::HostHello {
            protocol: PROTOCOL_VERSION,
            extension_origin: EXTENSION_ORIGIN.into(),
            parent: ParentAttestation {
                team_id: Some("EQHXZ8M8AV".into()),
                probe_cdhash: None,
                pid: 1,
                start_time_micros: 2,
            }
            .into(),
        }
    }
    pub(crate) async fn bounded_read(stream: &mut UnixStream) -> Frame {
        tokio::time::timeout(HANG_GUARD, read_frame(stream))
            .await
            .expect("extension double timed out")
            .unwrap()
    }
    pub async fn next(stream: &mut UnixStream) -> Message {
        match bounded_read(stream).await {
            Frame::Relay { message } => serde_json::from_value(message).unwrap(),
            frame => panic!("unexpected frame {frame:?}"),
        }
    }
    pub async fn reply(stream: &mut UnixStream, message: &Message, body: MessageBody) {
        let value = serde_json::to_value(Message {
            id: message.id,
            epoch: message.epoch,
            body,
        })
        .unwrap();
        write_frame(stream, &Frame::Relay { message: value })
            .await
            .unwrap();
    }
}

#[cfg(all(unix, test))]
pub(crate) use unix::{bounded_read, hello};
#[cfg(unix)]
pub use unix::{next, reply, Fixture};
