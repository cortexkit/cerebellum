//! `DaemonCatalog` opens the Entorhinal management route with the daemon's
//! module identity claim or a legacy launch nonce. Each check drops its own
//! route after the last read.

use std::{future::Future, path::PathBuf, pin::Pin, time::Duration};

use serde::Deserialize;
use serde_json::{json, Value};
use subc_protocol::{BindIdentity, ErrorBody, Flags, Frame, FrameType, Priority, RouteTarget};
use subc_transport::{authenticate_client, connection_file, read_frame, write_frame};
use tokio::net::TcpStream;

use super::reader::{CallError, CatalogReadReply, CatalogReadRoute};

const AUTH_DEADLINE: Duration = Duration::from_secs(5);
const OPEN_CORRELATION: u64 = 1;

pub(crate) type OpenedRoute<'a> =
    Pin<Box<dyn Future<Output = Result<Box<dyn CatalogReadRoute>, CallError>> + Send + 'a>>;

pub(crate) trait CatalogOpener: Send + Sync {
    fn open(&self) -> OpenedRoute<'_>;
}

pub(crate) struct DaemonCatalog {
    connection_file: PathBuf,
    module_id: String,
}

impl DaemonCatalog {
    pub(crate) fn from_config(config: &crate::ModuleConfig) -> Self {
        Self {
            connection_file: config.connection_file_path.clone(),
            module_id: config.module_id.clone(),
        }
    }

    fn open_body(&self) -> Vec<u8> {
        let target = RouteTarget::ManagementSurface {
            module_id: "entorhinal".into(),
        };
        let identity = BindIdentity::new("cerebellum", super::SERVICE);
        if subc_os::registration_channel::supervised() {
            return crate::channel_route::open(target, &identity, None);
        }
        let mut body = json!({"op": "route.open", "target": target, "identity": identity});
        if let Some(nonce) = crate::launch_nonce::for_consumer_identity() {
            body["consumer_identity"] = json!({"module_id": self.module_id, "launch_nonce": nonce});
        }
        serde_json::to_vec(&body).expect("the route open body serializes")
    }

    async fn connect(&self) -> Result<DaemonRoute, CallError> {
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
        crate::registration::bind_consumer(&mut stream, AUTH_DEADLINE)
            .await
            .map_err(|_| CallError::Transport)?;
        let open = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            0,
            0,
            OPEN_CORRELATION,
            self.open_body(),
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
        Ok(DaemonRoute {
            stream,
            channel: address.route_channel,
            epoch: address.route_epoch,
            next_correlation: 1,
        })
    }
}

impl CatalogOpener for DaemonCatalog {
    fn open(&self) -> OpenedRoute<'_> {
        Box::pin(async move { Ok(Box::new(self.connect().await?) as Box<dyn CatalogReadRoute>) })
    }
}

struct DaemonRoute {
    stream: TcpStream,
    channel: u16,
    epoch: u32,
    next_correlation: u64,
}

impl CatalogReadRoute for DaemonRoute {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        Box::pin(async move {
            let corr = self.next_correlation;
            self.next_correlation += 1;
            let body = serde_json::to_vec(&json!({"method": method, "params": params}))
                .map_err(|_| CallError::Transport)?;
            let request = Frame::build(
                FrameType::Request,
                Flags::new(false, Priority::Background, false),
                self.channel,
                self.epoch,
                corr,
                body,
            )
            .map_err(|_| CallError::Transport)?;
            write_frame(&mut self.stream, &request)
                .await
                .map_err(|_| CallError::Transport)?;
            let reply = receive(&mut self.stream, self.channel, self.epoch, corr).await?;
            match reply.header.ty {
                FrameType::Response => {
                    #[derive(Deserialize)]
                    struct ResultEnvelope {
                        result: Value,
                    }
                    let body: ResultEnvelope =
                        serde_json::from_slice(&reply.body).map_err(|_| CallError::Transport)?;
                    Ok(body.result)
                }
                FrameType::Error => {
                    let error: ErrorBody =
                        serde_json::from_slice(&reply.body).map_err(|_| CallError::Transport)?;
                    Err(CallError::Refused(error.code, error.detail))
                }
                _ => Err(CallError::Transport),
            }
        })
    }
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
