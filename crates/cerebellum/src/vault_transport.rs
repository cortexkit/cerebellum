//! Open a fresh authenticated peer route using the module’s live registration.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use subc_protocol::{BindIdentity, EnvelopeHeader, Flags, FrameType, Priority, PROTOCOL_VERSION};
use subc_transport::{authenticate_client, connection_file, read_frame};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::browser::fill::LoginMaterialSource;
use crate::cingulate_daemon::{module_provides, read_module_provides};
use crate::login_capture::secret_use::{
    CatalogQuery, VaultCatalog, VaultLoginSource, SECRET_USE_DEADLINE,
};
use crate::login_capture::vault::{BoxFuture, CookieVault, VaultReachError, VaultRoute};
use crate::login_capture::vault_wire::{self, ConsumerIdentity, RouteOpened};

struct DaemonVaultCatalog(PathBuf);

impl VaultCatalog for DaemonVaultCatalog {
    fn query(&self, query: CatalogQuery) -> BoxFuture<'_, Option<[bool; 2]>> {
        Box::pin(async move {
            match query {
                CatalogQuery::VaultFeatures => {
                    read_module_provides(
                        &self.0,
                        vault_wire::VAULT_MODULE_ID,
                        ["secret-workers-choice/v1", "secret-edit/v1"],
                    )
                    .await
                }
                CatalogQuery::AnnouncesAnswers => {
                    let [announces] =
                        module_provides(&self.0, "cingulate", ["consent-detach-vault/v1"]).await;
                    Some([announces, false])
                }
            }
        })
    }
}

/// The live vault source. Construction does no I/O; admission remains separate.
pub fn production_login_material_source(
    path: PathBuf,
    module_id: String,
) -> Arc<dyn LoginMaterialSource> {
    Arc::new(
        VaultLoginSource::new(
            Arc::new(ClaustrumVault::supervised(path.clone(), module_id)),
            SECRET_USE_DEADLINE,
        )
        .with_catalog(Arc::new(DaemonVaultCatalog(path))),
    )
}

/// The handshake's own bound, inside [`crate::login_capture::vault::DEPOSIT_DEADLINE`]: the same five
/// seconds the module connection gives it.
const AUTH_DEADLINE: Duration = Duration::from_secs(5);

/// Correlation id of the route.open request. The connection carries nothing
/// else on channel 0, so any fixed id is unique on it.
const OPEN_CORRELATION: u64 = 1;

/// The `harness` and `session` named in the route's bind identity. They are
/// attribution only (the daemon and the vault authorize on the stamped
/// principal), and say which part of this module opened the route.
const BIND_HARNESS: &str = "cerebellum";
const BIND_SESSION: &str = "browser.capture_login";

/// The production vault: claustrum, reached through the daemon this module
/// is registered with.
pub struct ClaustrumVault {
    connection_file: PathBuf,
    module_id: String,
    launch_nonce: Option<String>,
    target_module: String,
    bind_session: &'static str,
}

impl std::fmt::Debug for ClaustrumVault {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClaustrumVault")
            .field("connection_file", &self.connection_file)
            .field("module_id", &self.module_id)
            .field("presents_launch_nonce", &self.launch_nonce.is_some())
            .finish()
    }
}

impl ClaustrumVault {
    /// A vault reached through `connection_file`, presenting `launch_nonce`
    /// as `module_id`'s consumer identity. `None` opens the route without
    /// one, which the daemon stamps `Direct`.
    pub fn new(connection_file: PathBuf, module_id: String, launch_nonce: Option<String>) -> Self {
        Self {
            connection_file,
            module_id,
            launch_nonce,
            target_module: vault_wire::VAULT_MODULE_ID.to_owned(),
            bind_session: BIND_SESSION,
        }
    }

    /// The vault as this running module reaches it: its own connection file
    /// and module id, and the launch nonce the daemon spawned it with.
    pub(crate) fn supervised(connection_file: PathBuf, module_id: String) -> Self {
        let nonce = crate::launch_nonce::for_consumer_identity();
        Self::new(connection_file, module_id, nonce)
    }

    /// Reuse the authenticated, one-call transport for another management read.
    /// The caller owns the deadline and dropping the route closes its connection.
    pub(crate) fn management(connection_file: PathBuf, module_id: String, target: &str) -> Self {
        Self {
            target_module: target.to_owned(),
            bind_session: "computer.agent_cursor",
            ..Self::supervised(connection_file, module_id)
        }
    }

    async fn open_route(&self) -> Result<ClaustrumRoute, VaultReachError> {
        let connection = connection_file::read(&self.connection_file)
            .map_err(|_| VaultReachError::Unreachable)?;
        let endpoint = connection
            .endpoints
            .first()
            .ok_or(VaultReachError::Unreachable)?;
        let mut stream = TcpStream::connect(format!("{}:{}", endpoint.host, endpoint.port))
            .await
            .map_err(|_| VaultReachError::Unreachable)?;
        // One request and then a wait for its reply: there is no following
        // write for Nagle to coalesce with, only an ACK to wait for.
        let _ = stream.set_nodelay(true);
        authenticate_client(&mut stream, &connection, AUTH_DEADLINE)
            .await
            .map_err(|_| VaultReachError::Unreachable)?;
        crate::registration::bind_consumer(&mut stream, AUTH_DEADLINE)
            .await
            .map_err(VaultReachError::Claim)?;

        let identity = BindIdentity::new(BIND_HARNESS, self.bind_session);
        let open = if subc_os::registration_channel::supervised() {
            vault_wire::SecretBytes::from_channel_route(crate::channel_route::open(
                subc_protocol::RouteTarget::ManagementSurface {
                    module_id: self.target_module.clone(),
                },
                &identity,
                None,
            ))
        } else {
            let consumer = self
                .launch_nonce
                .as_deref()
                .map(|launch_nonce| ConsumerIdentity {
                    module_id: &self.module_id,
                    launch_nonce,
                });
            vault_wire::management_route_open_request(&identity, consumer, &self.target_module)
                .map_err(|_| VaultReachError::Unreachable)?
        };
        send_request(
            &mut stream,
            crate::control_flags(),
            0,
            0,
            OPEN_CORRELATION,
            open.as_bytes(),
        )
        .await
        .map_err(|_| VaultReachError::Unreachable)?;
        drop(open);
        loop {
            let frame = match read_frame(&mut stream).await {
                Ok(Some(frame)) => frame,
                Ok(None) | Err(_) => return Err(VaultReachError::Unreachable),
            };
            if frame.header.channel != 0 || frame.header.corr != OPEN_CORRELATION {
                continue;
            }
            match frame.header.ty {
                FrameType::Response => {
                    let Some(RouteOpened {
                        route_channel,
                        route_epoch,
                    }) = vault_wire::parse_route_opened(&frame.body)
                    else {
                        return Err(VaultReachError::RouteRefused { code: None });
                    };
                    return Ok(ClaustrumRoute {
                        stream,
                        channel: route_channel,
                        epoch: route_epoch,
                        next_correlation: 1,
                    });
                }
                FrameType::Error => {
                    return Err(VaultReachError::RouteRefused {
                        code: vault_wire::error_frame_code(&frame.body),
                    })
                }
                _ => continue,
            }
        }
    }
}

impl CookieVault for ClaustrumVault {
    fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
        Box::pin(async move {
            self.open_route()
                .await
                .map(|route| Box::new(route) as Box<dyn VaultRoute>)
        })
    }
}

/// One open route to claustrum on its own connection.
struct ClaustrumRoute {
    stream: TcpStream,
    channel: u16,
    epoch: u32,
    next_correlation: u64,
}

impl VaultRoute for ClaustrumRoute {
    fn call<'a>(
        &'a mut self,
        request: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, VaultReachError>> {
        Box::pin(async move {
            let correlation = self.next_correlation;
            self.next_correlation += 1;
            let flags = Flags::new(false, Priority::Interactive, false);
            send_request(
                &mut self.stream,
                flags,
                self.channel,
                self.epoch,
                correlation,
                request,
            )
            .await
            .map_err(|_| VaultReachError::CallFailed { code: None })?;
            loop {
                let frame = match read_frame(&mut self.stream).await {
                    Ok(Some(frame)) => frame,
                    Ok(None) | Err(_) => return Err(VaultReachError::CallFailed { code: None }),
                };
                if frame.header.channel != self.channel || frame.header.corr != correlation {
                    continue;
                }
                match frame.header.ty {
                    FrameType::Response => return Ok(frame.body),
                    FrameType::Error => {
                        return Err(VaultReachError::CallFailed {
                            code: vault_wire::error_frame_code(&frame.body),
                        });
                    }
                    _ => continue,
                }
            }
        })
    }
}

/// Write one request frame as its header and then its body, straight to the
/// socket.
///
/// Not `subc_transport::write_frame`: that joins header and body into a fresh
/// buffer it frees unwiped, which for the deposit is one more copy of the
/// cookie. Writing the two parts in turn leaves the caller's buffer the only
/// copy in this process.
async fn send_request(
    stream: &mut TcpStream,
    flags: Flags,
    channel: u16,
    epoch: u32,
    correlation: u64,
    body: &[u8],
) -> std::io::Result<()> {
    let len = u32::try_from(body.len())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let header = EnvelopeHeader {
        len,
        ver: PROTOCOL_VERSION,
        ty: FrameType::Request,
        flags,
        channel,
        epoch,
        corr: correlation,
    };
    stream.write_all(&header.encode()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon that is not there is reported as unreachable, promptly.
    #[tokio::test]
    async fn a_missing_connection_file_is_unreachable() {
        let vault = ClaustrumVault::new(
            PathBuf::from("/nonexistent/ck-cerebellum-test/subc-connection.json"),
            "cerebellum".to_string(),
            Some("nonce".to_string()),
        );
        let error = vault.open().await.err().expect("no daemon to reach");
        assert_eq!(error, VaultReachError::Unreachable);
    }

    #[test]
    fn the_debug_form_never_prints_the_nonce() {
        let vault = ClaustrumVault::new(
            PathBuf::from("/tmp/c.json"),
            "cerebellum".to_string(),
            Some("planted-nonce-77".to_string()),
        );
        let debug = format!("{vault:?}");
        assert!(!debug.contains("planted-nonce-77"), "{debug}");
        assert!(debug.contains("presents_launch_nonce: true"), "{debug}");
    }
}
