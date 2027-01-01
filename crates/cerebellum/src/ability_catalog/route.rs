//! Exchange catalog requests on the module's admitted Entorhinal route.
//! Each check drops its own route after the last read.

use std::{future::Future, num::NonZeroU64, path::PathBuf, pin::Pin, time::Duration};

use cerebellum_ability::package::parse_json_with_unique_members;
use cortexkit_role_agent_data::waiting_for::METHOD;
use serde::Deserialize;
use serde_json::{json, Value};
use subc_protocol::{ErrorBody, Flags, Frame, FrameType, Priority};
use subc_transport::{authenticate_client, connection_file, read_frame, write_frame};
use tokio::{
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::{timeout_at, Instant},
};

use super::reader::{CallError, CatalogReadReply, CatalogReadRoute};
pub(crate) use super::reader::{CatalogOpener, OpenedRoute};
use crate::mail_restrictions::{ACCESS, ACK, RESTRICTIONS};

const AUTH_DEADLINE: Duration = Duration::from_secs(5);
const OPEN_CORRELATION: u64 = 1;
pub(crate) const AGENT_RESOLVE: &str = "agent.resolve";

pub(crate) trait MailOpener: CatalogOpener {
    fn open_mail_ack<'a>(
        &'a self,
        owner: &'a str,
        revision: NonZeroU64,
        cutoff: Instant,
    ) -> OpenedAck<'a>;
}

pub(crate) type OpenedAck<'a> =
    Pin<Box<dyn Future<Output = Result<PreparedAck, CallError>> + Send + 'a>>;

pub(crate) struct AckHandoff(oneshot::Sender<Frame>, Frame);

impl AckHandoff {
    /// Called only at the grant owner's locked handoff. No stream work happens here.
    pub(crate) fn send(self) -> bool {
        self.0.send(self.1).is_ok()
    }
}

pub(crate) struct PreparedAck {
    handoff: Option<AckHandoff>,
    reply: JoinHandle<Result<Value, CallError>>,
}

impl PreparedAck {
    pub(crate) fn new<F>(
        frame: Frame,
        cutoff: Instant,
        write_and_receive: impl FnOnce(Frame) -> F + Send + 'static,
    ) -> Self
    where
        F: Future<Output = Result<Value, CallError>> + Send + 'static,
    {
        let (send, receive) = oneshot::channel();
        let reply = tokio::spawn(async move {
            timeout_at(cutoff, async move {
                let frame = receive.await.map_err(|_| CallError::Transport)?;
                if Instant::now() >= cutoff {
                    return Err(CallError::Transport);
                }
                write_and_receive(frame).await
            })
            .await
            .map_err(|_| CallError::Transport)?
        });
        Self {
            handoff: Some(AckHandoff(send, frame)),
            reply,
        }
    }

    pub(crate) fn handoff(&mut self) -> AckHandoff {
        self.handoff.take().expect("only one frame per Mail route")
    }

    pub(crate) async fn reply(mut self) -> Result<Value, CallError> {
        (&mut self.reply).await.map_err(|_| CallError::Transport)?
    }
}

impl Drop for PreparedAck {
    fn drop(&mut self) {
        self.reply.abort();
    }
}

pub(crate) struct DaemonCatalog {
    connection_file: PathBuf,
    module_id: String,
    bind_consumer: BindConsumer,
    build_open: fn(&str) -> Vec<u8>,
}

pub(crate) type BindConsumer =
    for<'a> fn(
        &'a mut TcpStream,
        Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), CallError>> + Send + 'a>>;

impl DaemonCatalog {
    pub(crate) fn new(
        connection_file: PathBuf,
        module_id: String,
        bind_consumer: BindConsumer,
        build_open: fn(&str) -> Vec<u8>,
    ) -> Self {
        Self {
            connection_file,
            module_id,
            bind_consumer,
            build_open,
        }
    }

    fn open_body(&self) -> Vec<u8> {
        (self.build_open)(&self.module_id)
    }

    async fn authenticate(&self) -> Result<TcpStream, CallError> {
        let info =
            connection_file::read(&self.connection_file).map_err(|_| CallError::Transport)?;
        let endpoint = info.endpoints.first().ok_or(CallError::Transport)?;
        let mut stream = TcpStream::connect((endpoint.host.as_str(), endpoint.port))
            .await
            .map_err(|_| CallError::Transport)?;
        let _ = stream.set_nodelay(true);
        authenticate_client(&mut stream, &info, AUTH_DEADLINE)
            .await
            .map_err(|_| CallError::Transport)?;
        Ok(stream)
    }

    async fn connect(&self) -> Result<DaemonRoute, CallError> {
        let mut stream = self.authenticate().await?;
        (self.bind_consumer)(&mut stream, AUTH_DEADLINE).await?;
        DaemonRoute::open(stream, self.open_body()).await
    }
}

impl CatalogOpener for DaemonCatalog {
    fn open(&self) -> OpenedRoute<'_> {
        Box::pin(async move { Ok(Box::new(self.connect().await?) as Box<dyn CatalogReadRoute>) })
    }
}

impl MailOpener for DaemonCatalog {
    fn open_mail_ack<'a>(
        &'a self,
        owner: &'a str,
        revision: NonZeroU64,
        cutoff: Instant,
    ) -> OpenedAck<'a> {
        Box::pin(async move { self.connect().await?.prepare_ack(owner, revision, cutoff) })
    }
}

struct DaemonRoute {
    stream: TcpStream,
    channel: u16,
    epoch: u32,
    next_correlation: u64,
}

impl DaemonRoute {
    async fn open(mut stream: TcpStream, body: Vec<u8>) -> Result<Self, CallError> {
        let open = Frame::build(
            FrameType::Request,
            cerebellum_permissions::permission_scope::correlations::control_flags(),
            0,
            0,
            OPEN_CORRELATION,
            body,
        )
        .map_err(|_| CallError::Transport)?;
        write_frame(&mut stream, &open)
            .await
            .map_err(|_| CallError::Transport)?;
        let reply = receive(&mut stream, 0, 0, OPEN_CORRELATION).await?;
        #[derive(Deserialize)]
        struct Address {
            route_channel: u16,
            route_epoch: u32,
        }
        let address: Address =
            serde_json::from_slice(&reply.body).map_err(|_| CallError::Transport)?;
        if reply.header.ty != FrameType::Response || address.route_channel == 0 {
            return Err(CallError::Transport);
        }
        Ok(Self {
            stream,
            channel: address.route_channel,
            epoch: address.route_epoch,
            next_correlation: 1,
        })
    }

    fn prepare_ack(
        mut self,
        owner: &str,
        revision: NonZeroU64,
        cutoff: Instant,
    ) -> Result<PreparedAck, CallError> {
        let frame = self.request(
            ACK,
            json!({"agent_id": owner, "restriction_revision": revision.to_string()}),
        )?;
        Ok(PreparedAck::new(frame, cutoff, move |frame| async move {
            self.exchange(ACK, frame).await
        }))
    }

    fn request(&mut self, method: &'static str, params: Value) -> Result<Frame, CallError> {
        let corr = self.next_correlation;
        self.next_correlation += 1;
        let body = serde_json::to_vec(&json!({"method": method, "params": params}))
            .map_err(|_| CallError::Transport)?;
        Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Background, false),
            self.channel,
            self.epoch,
            corr,
            body,
        )
        .map_err(|_| CallError::Transport)
    }

    async fn exchange(&mut self, method: &str, request: Frame) -> Result<Value, CallError> {
        write_frame(&mut self.stream, &request)
            .await
            .map_err(|_| CallError::Transport)?;
        let reply = receive(
            &mut self.stream,
            self.channel,
            self.epoch,
            request.header.corr,
        )
        .await?;
        match reply.header.ty {
            FrameType::Response => decode_response(method, &reply.body),
            FrameType::Error => {
                let error: ErrorBody =
                    serde_json::from_slice(&reply.body).map_err(|_| CallError::Transport)?;
                Err(CallError::Refused(error.code, error.detail))
            }
            _ => Err(CallError::Transport),
        }
    }
}

impl CatalogReadRoute for DaemonRoute {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        Box::pin(async move {
            if method == ACK {
                // Acknowledgments must go through the grant owner's synchronous handoff.
                return Err(CallError::Transport);
            }
            let request = self.request(method, params)?;
            self.exchange(method, request).await
        })
    }
}

pub(crate) fn decode_response(method: &str, body: &[u8]) -> Result<Value, CallError> {
    #[derive(Deserialize)]
    struct ResultEnvelope {
        result: Value,
    }

    let mail = matches!(method, RESTRICTIONS | ACCESS | ACK);
    if mail
        || matches!(
            method,
            METHOD | AGENT_RESOLVE | "catalog.install_generation"
        )
    {
        // Check before parsing into Value, which would let the last `waiting`,
        // `status` or `active` field hide an earlier, contradictory value.
        // Require a named result; a derived struct also accepts a positional array.
        let mut unique = parse_json_with_unique_members(body).map_err(|_| CallError::Transport)?;
        return unique
            .as_object_mut()
            .and_then(|object| {
                if mail && object.contains_key("error") {
                    return None;
                }
                object.remove("result")
            })
            .ok_or(CallError::Transport);
    }
    let envelope: ResultEnvelope =
        serde_json::from_slice(body).map_err(|_| CallError::Transport)?;
    Ok(envelope.result)
}

async fn receive(
    stream: &mut TcpStream,
    channel: u16,
    epoch: u32,
    corr: u64,
) -> Result<Frame, CallError> {
    loop {
        let frame = read_frame(stream)
            .await
            .map_err(|_| CallError::Transport)?
            .ok_or(CallError::Transport)?;
        if (frame.header.channel, frame.header.epoch, frame.header.corr) == (channel, epoch, corr) {
            return Ok(frame);
        }
    }
}

#[cfg(test)]
pub(crate) mod for_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn k3_a_silent_tcp_peer_sees_eof_after_the_ack_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (client, peer) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept(),
        );
        let route = DaemonRoute {
            stream: client.unwrap(),
            channel: 2,
            epoch: 1,
            next_correlation: 1,
        };
        let (mut peer, _) = peer.unwrap();
        let budget = Duration::from_secs(2);
        let mut prepared = route
            .prepare_ack("synthetic-a", NonZeroU64::MIN, Instant::now() + budget)
            .unwrap();
        assert!(prepared.handoff().send());
        let serve = async {
            let frame = read_frame(&mut peer).await.unwrap().expect("the ack frame");
            let request: Value = serde_json::from_slice(&frame.body).unwrap();
            assert_eq!(request["method"], ACK);
            assert!(read_frame(&mut peer).await.unwrap().is_none());
        };
        let (result, ()) = tokio::time::timeout(crate::test_support::HANG_GUARD, async {
            tokio::join!(prepared.reply(), serve)
        })
        .await
        .unwrap();
        assert_eq!(result, Err(CallError::Transport));
    }

    #[tokio::test]
    async fn installation_requires_one_unambiguous_named_result() {
        const INSTALL: &str = "catalog.install_generation";
        let valid = br#"{"result":{"generation":2,"active":null,"ready":[],"locked":[]}}"#;
        assert_eq!(
            route_call(INSTALL, valid).await,
            Ok(json!({"generation":2,"active":null,"ready":[],"locked":[]}))
        );
        for ambiguous in [
            br#"[{"generation":2,"active":null,"ready":[],"locked":[]}]"#.as_slice(),
            br#"{"result":{},"result":{"generation":2,"active":null,"ready":[],"locked":[]}}"#,
            br#"{"result":{"generation":2,"active":{},"active":null,"ready":[],"locked":[]}}"#,
        ] {
            assert_eq!(
                route_call(INSTALL, ambiguous).await,
                Err(CallError::Transport)
            );
        }
    }

    #[tokio::test]
    async fn waiting_route_rejects_conflicting_duplicate_waiting_members() {
        let body = br#"{"result":{"agent_id":"agent-x","waiting":true,"waiting":false}}"#;
        assert_eq!(waiting_call(body).await, Err(CallError::Transport));
    }

    #[tokio::test]
    async fn waiting_route_requires_an_object_around_the_settled_answer() {
        let valid = br#"{"result":{"agent_id":"agent-x","waiting":false}}"#;
        assert_eq!(
            waiting_call(valid).await,
            Ok(json!({"agent_id":"agent-x","waiting":false}))
        );
        let positional = br#"[{"agent_id":"agent-x","waiting":false}]"#;
        assert_eq!(waiting_call(positional).await, Err(CallError::Transport));
    }

    async fn waiting_call(body: &[u8]) -> Result<Value, CallError> {
        route_call(METHOD, body).await
    }

    async fn route_call(method: &'static str, body: &[u8]) -> Result<Value, CallError> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut route = DaemonRoute {
            stream: TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap(),
            channel: 2,
            epoch: 1,
            next_correlation: 1,
        };
        let serve = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_frame(&mut stream).await.unwrap().unwrap();
            let reply = Frame::build(
                FrameType::Response,
                Flags::new(false, Priority::Background, false),
                request.header.channel,
                request.header.epoch,
                request.header.corr,
                body.to_vec(),
            )
            .unwrap();
            write_frame(&mut stream, &reply).await.unwrap();
        };
        let (reply, ()) = tokio::time::timeout(crate::test_support::HANG_GUARD, async {
            let params = if method == METHOD {
                json!({"agent_id":"agent-x"})
            } else {
                json!({})
            };
            tokio::join!(route.call(method, params), serve)
        })
        .await
        .expect("the loopback route check finished");
        reply
    }
}
