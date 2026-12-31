//! The route to Cingulate: opened by cerebellum itself, under the calling
//! agent's session scope, for the life of one held call.
//!
//! Cingulate takes the requester's identity from the daemon's stamp on this
//! route and nothing else: the principal (`reserved:cerebellum`, from the
//! self claim, or legacy launch nonce) and the session scope the
//! route was admitted under (whose agent becomes the card's subject). The
//! daemon admits cerebellum under an agent's scope only because core lists
//! `reserved:cerebellum` as a carrier of that scope with `cingulate` as its one
//! target, so the scope selector here must be the inbound call's own.
//!
//! The answers to all of this module's cards are read on a route of the
//! module's own instead: it is opened without a scope, so it names no agent,
//! and Cingulate lets it read, close and report on cards but file none.
//!
//! The opener is hand-rolled on `subc-transport`, as the vault deposit's is
//! (`login_capture::vault`): one connection, one route, a handful of
//! request/reply pairs, then dropped. A general client's reconnects, route
//! caches and background reader serve long-lived consumers, and this route
//! must not outlive the call it was opened for.

use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;
use subc_protocol::scope::ScopeSelector;
use subc_protocol::{BindIdentity, Flags, Frame, FrameType, Priority, RouteTarget};
use subc_transport::{authenticate_client, connection_file, read_frame, write_frame};
use tokio::net::TcpStream;

use crate::cingulate_client::features::{
    from_catalog, module_provides_from_catalog, CingulateFeatures,
};
use crate::cingulate_client::live_call::LiveCall;
use crate::cingulate_client::route::{BoxFuture, CallError, CingulateOpener, CingulateRoute};
use crate::cingulate_client::wire::{self, Refusal};

/// The handshake's own bound: the same five seconds the module connection
/// gives it.
const AUTH_DEADLINE: Duration = Duration::from_secs(5);

pub(crate) const CATALOG_DEADLINE: Duration = Duration::from_secs(5);

/// How long one request may wait for its reply. A `consent.await` waits up
/// to [`wire::AWAIT_CAP_MS`] on Cingulate's side, so this is that plus room
/// for the reply to travel; anything longer is a wedged route.
const REPLY_DEADLINE: Duration = Duration::from_millis(wire::AWAIT_CAP_MS + 15_000);

/// Correlation id of the route.open request; nothing else rides channel 0.
const OPEN_CORRELATION: u64 = 1;

/// Attribution only: the daemon and Cingulate authorize on the stamped
/// principal and scope, never on these.
const BIND_HARNESS: &str = "cerebellum";
const BIND_SESSION: &str = "consent";

/// Cingulate reached through the daemon this module is registered with.
pub struct DaemonCingulate {
    connection_file: PathBuf,
    module_id: String,
    launch_nonce: Option<String>,
}

impl std::fmt::Debug for DaemonCingulate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DaemonCingulate")
            .field("connection_file", &self.connection_file)
            .field("module_id", &self.module_id)
            .field("presents_launch_nonce", &self.launch_nonce.is_some())
            .finish()
    }
}

#[derive(Serialize)]
struct ConsumerIdentity<'a> {
    module_id: &'a str,
    launch_nonce: &'a str,
}

/// `route.open` as the daemon decodes it, with the scope the route asks to be
/// admitted under. The module's own route has none.
#[derive(Serialize)]
struct RouteOpenRequest<'a> {
    op: &'static str,
    target: RouteTarget,
    identity: &'a BindIdentity,
    #[serde(skip_serializing_if = "Option::is_none")]
    consumer_identity: Option<ConsumerIdentity<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'a ScopeSelector>,
}

impl DaemonCingulate {
    pub fn new(connection_file: PathBuf, module_id: String, launch_nonce: Option<String>) -> Self {
        Self {
            connection_file,
            module_id,
            launch_nonce,
        }
    }

    /// Cingulate as this running module reaches it: its own connection file
    /// and module id, and the launch nonce the daemon spawned it with, which
    /// is what makes the daemon stamp the route `reserved:cerebellum`.
    pub fn supervised(connection_file: PathBuf, module_id: String) -> Self {
        let nonce = crate::launch_nonce::for_consumer_identity();
        Self::new(connection_file, module_id, nonce)
    }

    fn open_body(&self, scope: Option<&ScopeSelector>) -> Vec<u8> {
        let identity = BindIdentity::new(BIND_HARNESS, BIND_SESSION);
        if subc_os::registration_channel::supervised() {
            return crate::channel_route::open(
                RouteTarget::ManagementSurface {
                    module_id: wire::CINGULATE_MODULE_ID.into(),
                },
                &identity,
                scope,
            );
        }
        let request = RouteOpenRequest {
            op: "route.open",
            target: RouteTarget::ManagementSurface {
                module_id: wire::CINGULATE_MODULE_ID.to_string(),
            },
            identity: &identity,
            consumer_identity: self
                .launch_nonce
                .as_deref()
                .map(|launch_nonce| ConsumerIdentity {
                    module_id: &self.module_id,
                    launch_nonce,
                }),
            scope,
        };
        serde_json::to_vec(&request).expect("the route.open body always serializes")
    }

    async fn open_route(&self, scope: Option<&ScopeSelector>) -> Result<DaemonRoute, CallError> {
        let unreachable = || CallError::Transport { code: None };
        let connection = connection_file::read(&self.connection_file).map_err(|_| unreachable())?;
        let endpoint = connection.endpoints.first().ok_or_else(unreachable)?;
        let mut stream = TcpStream::connect(format!("{}:{}", endpoint.host, endpoint.port))
            .await
            .map_err(|_| unreachable())?;
        let _ = stream.set_nodelay(true);
        authenticate_client(&mut stream, &connection, AUTH_DEADLINE)
            .await
            .map_err(|_| unreachable())?;
        crate::registration::bind_consumer(&mut stream, AUTH_DEADLINE)
            .await
            .map_err(CallError::Claim)?;
        let open = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            0,
            0,
            OPEN_CORRELATION,
            self.open_body(scope),
        )
        .map_err(|_| unreachable())?;
        write_frame(&mut stream, &open)
            .await
            .map_err(|_| unreachable())?;
        let reply = tokio::time::timeout(REPLY_DEADLINE, async {
            loop {
                match read_frame(&mut stream).await {
                    Ok(Some(frame))
                        if frame.header.channel == 0 && frame.header.corr == OPEN_CORRELATION =>
                    {
                        return Some(frame)
                    }
                    Ok(Some(_)) => continue,
                    Ok(None) | Err(_) => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()
        .ok_or_else(unreachable)?;
        match reply.header.ty {
            FrameType::Response => {
                #[derive(serde::Deserialize)]
                struct Opened {
                    route_channel: u16,
                    route_epoch: u32,
                }
                let opened: Opened =
                    serde_json::from_slice(&reply.body).map_err(|_| unreachable())?;
                let features = discover(&mut stream).await;
                Ok(DaemonRoute {
                    features,
                    stream,
                    channel: opened.route_channel,
                    epoch: opened.route_epoch,
                    next_correlation: 1,
                })
            }
            // The daemon's own code (`scope_not_carrier`, `scope_ended` and
            // the like) says why the route was refused; it is kept verbatim.
            _ => Err(CallError::Transport {
                code: serde_json::from_slice::<serde_json::Value>(&reply.body)
                    .ok()
                    .and_then(|body| body.get("code")?.as_str().map(str::to_string)),
            }),
        }
    }
}

/// A connection for one read of the catalog. The daemon serves `catalog.list` to
/// any authenticated client, so this connection presents no claim and must open
/// no route.
async fn connect_for_catalog(connection_file: &std::path::Path) -> Option<TcpStream> {
    let connection = connection_file::read(connection_file).ok()?;
    let endpoint = connection.endpoints.first()?;
    let mut stream = TcpStream::connect(format!("{}:{}", endpoint.host, endpoint.port))
        .await
        .ok()?;
    let _ = stream.set_nodelay(true);
    authenticate_client(&mut stream, &connection, AUTH_DEADLINE)
        .await
        .ok()?;
    Some(stream)
}

async fn discover(stream: &mut TcpStream) -> Option<CingulateFeatures> {
    // Each route opening reads Cingulate's catalog on its connection.
    // A missing declaration or an error is not cached across routes.
    from_catalog(&read_entry(stream, "cingulate").await?)
}

/// Read this running module's declaration once for all the requested capabilities.
/// If the entry can't be read, none of them count as advertised.
pub(crate) async fn module_provides<const N: usize>(
    connection_file: &std::path::Path,
    module_id: &str,
    capabilities: [&str; N],
) -> [bool; N] {
    read_module_provides(connection_file, module_id, capabilities)
        .await
        .unwrap_or([false; N])
}

/// Distinguish an unavailable declaration from one that lacks a capability.
pub(crate) async fn read_module_provides<const N: usize>(
    connection_file: &std::path::Path,
    module_id: &str,
    capabilities: [&str; N],
) -> Option<[bool; N]> {
    let mut stream = connect_for_catalog(connection_file).await?;
    let body = read_entry(&mut stream, module_id).await?;
    module_provides_from_catalog(&body, module_id, capabilities)
}

/// The body of the daemon's answer to `catalog.list` for one module.
async fn read_entry(stream: &mut TcpStream, module_id: &str) -> Option<Vec<u8>> {
    tokio::time::timeout(CATALOG_DEADLINE, async {
        let request = subc_control::ClientControlRequest::CatalogList {
            module_id: Some(module_id.into()),
        };
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            0,
            0,
            2,
            serde_json::to_vec(&request).ok()?,
        )
        .ok()?;
        write_frame(stream, &frame).await.ok()?;
        loop {
            let reply = read_frame(stream).await.ok()??;
            if reply.header.channel == 0 && reply.header.corr == 2 {
                return (reply.header.ty == FrameType::Response).then_some(reply.body);
            }
        }
    })
    .await
    .ok()
    .flatten()
}

impl CingulateOpener for DaemonCingulate {
    fn open<'a>(
        &'a self,
        live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async move {
            self.open_route(Some(live.scope()))
                .await
                .map(|route| Box::new(route) as Box<dyn CingulateRoute>)
        })
    }

    fn open_own(&self) -> BoxFuture<'_, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async move {
            self.open_route(None)
                .await
                .map(|route| Box::new(route) as Box<dyn CingulateRoute>)
        })
    }

    /// The same catalog read a route opening makes, on a connection of its own
    /// that is closed when the read ends. Nothing is cached: each caller reads
    /// afresh.
    fn features(&self) -> BoxFuture<'_, Option<CingulateFeatures>> {
        Box::pin(async move {
            let mut stream = connect_for_catalog(&self.connection_file).await?;
            discover(&mut stream).await
        })
    }
}

/// One open route to Cingulate on its own connection.
struct DaemonRoute {
    features: Option<CingulateFeatures>,
    stream: TcpStream,
    channel: u16,
    epoch: u32,
    next_correlation: u64,
}

impl CingulateRoute for DaemonRoute {
    fn features(&self) -> Option<CingulateFeatures> {
        self.features
    }
    fn call<'a>(
        &'a mut self,
        method: &'a str,
        params: serde_json::Value,
    ) -> BoxFuture<'a, Result<serde_json::Value, CallError>> {
        Box::pin(async move {
            let broken = || CallError::Transport { code: None };
            let correlation = self.next_correlation;
            self.next_correlation += 1;
            let frame = Frame::build(
                FrameType::Request,
                Flags::new(false, Priority::Interactive, false),
                self.channel,
                self.epoch,
                correlation,
                wire::envelope(method, params),
            )
            .map_err(|_| broken())?;
            write_frame(&mut self.stream, &frame)
                .await
                .map_err(|_| broken())?;
            let reply = tokio::time::timeout(REPLY_DEADLINE, async {
                loop {
                    match read_frame(&mut self.stream).await {
                        Ok(Some(frame))
                            if frame.header.channel == self.channel
                                && frame.header.corr == correlation =>
                        {
                            return Some(frame)
                        }
                        Ok(Some(_)) => continue,
                        Ok(None) | Err(_) => return None,
                    }
                }
            })
            .await
            .ok()
            .flatten()
            .ok_or_else(broken)?;
            match reply.header.ty {
                FrameType::Response => wire::result_of(&reply.body).ok_or_else(broken),
                FrameType::Error => {
                    Err(Refusal::from_error_body(&reply.body)
                        .map_or_else(broken, CallError::Refused))
                }
                _ => Err(broken()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cingulate_client::features::test_answer_uptime;
    use subc_protocol::{manifest::CapabilityDeclarations, Principal};

    /// The route asks to be admitted under the inbound call's own scope, at
    /// Cingulate's management surface, and presents the launch nonce so the
    /// daemon stamps `reserved:cerebellum`.
    #[test]
    fn the_route_open_presents_cingulate_the_scope_and_the_nonce() {
        let cingulate = DaemonCingulate::new(
            PathBuf::from("/run/subc/connection.json"),
            "cerebellum".into(),
            Some("n0nce".into()),
        );
        let scope = ScopeSelector::new(
            Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            "sc_head_alf",
            Some(3),
        );
        let body: serde_json::Value =
            serde_json::from_slice(&cingulate.open_body(Some(&scope))).unwrap();
        assert_eq!(body["op"], "route.open");
        assert_eq!(
            body["target"],
            serde_json::json!({"kind": "management_surface", "module_id": "cingulate"})
        );
        assert_eq!(
            body["consumer_identity"],
            serde_json::json!({"module_id": "cerebellum", "launch_nonce": "n0nce"})
        );
        assert_eq!(
            body["scope"],
            serde_json::json!({
                "owner": {"kind": "reserved", "module_id": "prefrontal"},
                "ref": "sc_head_alf",
                "scope_epoch": 3,
            })
        );
    }

    /// Without a scope the daemon stamps the module alone, which is what lets it
    /// read the cards of all of its sessions.
    #[test]
    fn the_modules_own_route_names_no_session() {
        let cingulate = DaemonCingulate::new(
            PathBuf::from("/run/subc/connection.json"),
            "cerebellum".into(),
            Some("n0nce".into()),
        );
        let body: serde_json::Value = serde_json::from_slice(&cingulate.open_body(None)).unwrap();
        assert_eq!(body["target"]["module_id"], "cingulate");
        assert_eq!(body["consumer_identity"]["module_id"], "cerebellum");
        assert!(body.get("scope").is_none(), "{body}");
    }

    #[test]
    fn the_debug_form_never_prints_the_nonce() {
        let cingulate = DaemonCingulate::new(
            PathBuf::from("/tmp/c.json"),
            "cerebellum".into(),
            Some("planted-nonce-77".into()),
        );
        let debug = format!("{cingulate:?}");
        assert!(!debug.contains("planted-nonce-77"), "{debug}");
    }

    #[tokio::test]
    async fn catalog_discovery_decodes_protocol_types_and_rechecks_absent_error_and_present_peers()
    {
        use subc_control::{CatalogEntry, ClientControlRequest, ClientControlResponse};
        use subc_transport::{read_frame, write_frame};
        for mode in [
            "answer-uptime-only",
            "no-catalog-reply",
            "absent",
            "error",
            "no-cingulate-entry",
            "undeclared",
            "present",
            "single-use-only",
            "no-expiry-only",
            "secret-use-only",
            "picks-only",
            "presence-only",
            "preview-only",
            "preview-once-only",
            "option-presence-only",
            "other-module",
            "unknown",
            "malformed",
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (mut server, _) = listener.accept().await.unwrap();
            let peer = tokio::spawn(async move {
                let frame = read_frame(&mut server).await.unwrap().unwrap();
                assert_eq!((frame.header.channel, frame.header.epoch), (0, 0));
                let request: ClientControlRequest = serde_json::from_slice(&frame.body).unwrap();
                assert_eq!(
                    request,
                    ClientControlRequest::CatalogList {
                        module_id: Some("cingulate".into())
                    }
                );
                if mode == "no-catalog-reply" {
                    return;
                }
                let mut entry = CatalogEntry::new(
                    if mode == "other-module" {
                        "unrelated"
                    } else {
                        "cingulate"
                    },
                    vec![],
                    vec![],
                )
                .with_capabilities(Some(CapabilityDeclarations {
                    provides: match mode {
                        // A capability list on an error frame is not an advertisement.
                        "present" | "error" => vec![
                            "consent-option-group/v1".into(),
                            "consent-single-use/v1".into(),
                            "consent-no-expiry/v1".into(),
                            "secret-use-approval/v1".into(),
                            "consent-card-picks/v1".into(),
                            "card-presence/v1".into(),
                            "answer-uptime/v1".into(),
                        ],
                        "answer-uptime-only" => vec!["answer-uptime/v1".into()],
                        "single-use-only" => vec!["consent-single-use/v1".into()],
                        "no-expiry-only" => vec!["consent-no-expiry/v1".into()],
                        "secret-use-only" => vec!["secret-use-approval/v1".into()],
                        "picks-only" => vec!["consent-card-picks/v1".into()],
                        "presence-only" => vec!["card-presence/v1".into()],
                        "preview-only" => vec!["transient-preview/v1".into()],
                        "preview-once-only" => vec!["transient-preview-once/v1".into()],
                        "option-presence-only" => vec!["option-presence/v1".into()],
                        "unknown" => vec![
                            "consent-single-use/v10".into(),
                            "consent-no-expiry/v10".into(),
                            "secret-use-approval/v10".into(),
                            "consent-card-picks/v10".into(),
                            "card-presence/v10".into(),
                            "transient-preview-once/v10".into(),
                            "option-presence/v10".into(),
                            "option-presence".into(),
                            "answer-uptime/v10".into(),
                            "answer-uptime/v1-extra".into(),
                            "Answer-uptime/v1".into(),
                        ],
                        "other-module" => vec![
                            "consent-option-group/v1".into(),
                            "consent-single-use/v1".into(),
                            "consent-no-expiry/v1".into(),
                            "secret-use-approval/v1".into(),
                            "consent-card-picks/v1".into(),
                            "card-presence/v1".into(),
                            "transient-preview-once/v1".into(),
                            "option-presence/v1".into(),
                            "answer-uptime/v1".into(),
                        ],
                        _ => vec![],
                    },
                    requires: vec![],
                    must_never_reach: vec![],
                }));
                if mode == "undeclared" {
                    entry = entry.with_capabilities(None);
                }
                let response = ClientControlResponse::CatalogList {
                    generation: 1,
                    modules: if mode == "no-cingulate-entry" {
                        vec![]
                    } else {
                        vec![entry]
                    },
                    subc_ops: vec![],
                };
                let body = if mode == "malformed" {
                    b"{}".to_vec()
                } else {
                    serde_json::to_vec(&response).unwrap()
                };
                let reply = subc_protocol::Frame::build(
                    if mode == "error" {
                        subc_protocol::FrameType::Error
                    } else {
                        subc_protocol::FrameType::Response
                    },
                    crate::control_flags(),
                    0,
                    0,
                    frame.header.corr,
                    body,
                )
                .unwrap();
                write_frame(&mut server, &reply).await.unwrap();
            });
            let features = discover(&mut client).await;
            assert_eq!(
                features,
                match mode {
                    "present" => Some(CingulateFeatures {
                        option_group: true,
                        single_use: true,
                        no_expiry: true,
                        secret_use_approval: true,
                        card_picks: true,
                        card_pick_layers: false,
                        card_presence: true,
                        transient_preview_once: false,
                        option_presence: false,
                        deny_revoke_check: false,
                        answer_uptime: true,
                        card_check_setting: false,
                        permissions_sign: false,
                        option_grant: false,
                        own_cards: false,
                        history_removals: Some(false),
                        history_given: Some(false),
                        card_words: false,
                        withdraw_person_stopped: false,
                    }),
                    "answer-uptime-only" => test_answer_uptime(),
                    "single-use-only" => Some(CingulateFeatures {
                        single_use: true,
                        ..Default::default()
                    }),
                    "no-expiry-only" => Some(CingulateFeatures {
                        no_expiry: true,
                        ..Default::default()
                    }),
                    "secret-use-only" => Some(CingulateFeatures {
                        secret_use_approval: true,
                        ..Default::default()
                    }),
                    "picks-only" => Some(CingulateFeatures {
                        card_picks: true,
                        ..Default::default()
                    }),
                    "presence-only" => Some(CingulateFeatures {
                        card_presence: true,
                        ..Default::default()
                    }),
                    "preview-once-only" => Some(CingulateFeatures {
                        transient_preview_once: true,
                        ..Default::default()
                    }),
                    "option-presence-only" => Some(CingulateFeatures {
                        option_presence: true,
                        ..Default::default()
                    }),
                    "absent" | "preview-only" | "no-cingulate-entry" | "undeclared"
                    | "other-module" | "unknown" => Some(CingulateFeatures::default()),
                    _ => None,
                }
                .map(|expected: CingulateFeatures| CingulateFeatures {
                    // Only an entry of Approvals can say no to it.
                    history_removals: (!matches!(mode, "no-cingulate-entry" | "other-module"))
                        .then_some(false),
                    history_given: (!matches!(mode, "no-cingulate-entry" | "other-module"))
                        .then_some(false),
                    ..expected
                }),
                "{mode}"
            );
            peer.await.unwrap();
        }
    }
}
