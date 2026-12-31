//! The running module's connections to Connected Devices and Approvals.

use std::path::PathBuf;

use serde_json::Value;
use subc_client_rs::consumer::{ConsumerOptions, SubscribeOptions, Subscription};
use subc_client_rs::SubcConsumer;
use subc_protocol::{BindIdentity, RouteTarget};

use crate::cingulate_daemon::read_module_provides;
use crate::fleet_permissions::approvals::{self, Approvals};
use crate::fleet_permissions::carrier::{
    self, Answered, Carrier, KeyBookWatch, Later, NoAnswer, LIMIT, MODULE, NAMED_RESYNC,
};
use crate::login_capture::vault::CookieVault;
use crate::vault_transport::ClaustrumVault;

pub(crate) struct ConnectedDevices {
    calls: ClaustrumVault,
    connection_file: PathBuf,
}

impl ConnectedDevices {
    pub(crate) fn supervised(connection_file: PathBuf, module_id: String) -> Self {
        Self {
            calls: ClaustrumVault::management(connection_file.clone(), module_id, MODULE),
            connection_file,
        }
    }
}

impl Carrier for ConnectedDevices {
    fn call(&self, method: &'static str, params: Value) -> Answered<'_> {
        Box::pin(async move {
            tokio::time::timeout(LIMIT, async {
                let mut route = self.calls.open().await.map_err(|_| NoAnswer)?;
                let reply = route.call(&carrier::request(method, &params)).await;
                carrier::decode_reply(&reply.map_err(|_| NoAnswer)?)
            })
            .await
            .map_err(|_| NoAnswer)?
        })
    }

    fn names_resync(&self) -> Later<'_, bool> {
        Box::pin(async move {
            let provides = read_module_provides(&self.connection_file, MODULE, [NAMED_RESYNC]);
            matches!(
                tokio::time::timeout(LIMIT, provides).await,
                Ok(Some([true]))
            )
        })
    }

    fn watch_key_book(&self) -> Later<'_, Result<Box<dyn KeyBookWatch>, NoAnswer>> {
        Box::pin(async move {
            tokio::time::timeout(LIMIT, async {
                let options = ConsumerOptions::default();
                let connection = SubcConsumer::connect(&self.connection_file, options)
                    .await
                    .map_err(|_| NoAnswer)?;
                let messages = connection
                    .subscribe(
                        RouteTarget::ManagementSurface {
                            module_id: MODULE.to_owned(),
                        },
                        BindIdentity::new("cerebellum", "shared_permissions"),
                        carrier::key_book_request(),
                        SubscribeOptions::default(),
                    )
                    .await
                    .map_err(|_| NoAnswer)?;
                Ok(Box::new(Watching {
                    messages,
                    _connection: connection,
                }) as Box<dyn KeyBookWatch>)
            })
            .await
            .map_err(|_| NoAnswer)?
        })
    }
}

struct Watching {
    messages: Subscription,
    _connection: SubcConsumer,
}

impl KeyBookWatch for Watching {
    fn next(&mut self) -> Later<'_, Option<Vec<u8>>> {
        Box::pin(async { self.messages.events().recv().await })
    }
}

pub(crate) struct RunningApprovals(ClaustrumVault);

impl RunningApprovals {
    pub(crate) fn supervised(connection_file: PathBuf, module_id: String) -> Self {
        Self(ClaustrumVault::management(
            connection_file,
            module_id,
            "cingulate",
        ))
    }
}

impl Approvals for RunningApprovals {
    fn card_check(&self) -> Later<'_, Option<Value>> {
        Box::pin(async move {
            let mut route = self.0.open().await.ok()?;
            approvals::decode_reply(&route.call(approvals::REQUEST).await.ok()?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Carrier, ConnectedDevices};
    use subc_protocol::FrameType;

    /// Reads the real catalog entry, and again each time.
    #[tokio::test]
    async fn only_connected_devices_itself_says_whether_it_gives_the_name_back() {
        use subc_control::{CatalogEntry, ClientControlRequest, ClientControlResponse};
        use subc_protocol::{manifest::CapabilityDeclarations, Frame};
        use subc_transport::connection_file::{self, ConnectionInfo, Endpoint, SCHEMA_VERSION};
        use subc_transport::{authenticate_server, read_frame, write_frame};

        let entries = [
            (
                "callosum",
                vec!["other/v1", "fleet-resync-request/v1"],
                true,
            ),
            ("callosum", vec!["fleet-resync-request/v10"], false),
            ("callosum", vec![], false),
            ("cingulate", vec!["fleet-resync-request/v1"], false),
            ("callosum", vec!["fleet-resync-request/v1"], true),
        ];
        let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-resync-names");
        let path = scratch.path().join("connection.json");
        let devices = ConnectedDevices::supervised(path.clone(), "cerebellum".into());
        assert!(!devices.names_resync().await, "nobody is there");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let info = ConnectionInfo {
            schema: SCHEMA_VERSION,
            wire_version: None,
            endpoints: vec![Endpoint {
                host: "127.0.0.1".into(),
                port: listener.local_addr().unwrap().port(),
            }],
            key: vec![0x42; 32],
            daemon_id: [0x21; 16],
            pid: std::process::id(),
            daemon_ver: "0.49.0".into(),
        };
        connection_file::write_atomic(&path, &info).unwrap();
        let served = entries.clone();
        let daemon = tokio::spawn(async move {
            for (module, provides, _) in served {
                let (mut stream, _) = listener.accept().await.unwrap();
                let limit = crate::test_support::HANG_GUARD;
                let (key, id) = (&info.key, &info.daemon_id);
                authenticate_server(&mut stream, key, id, &info.daemon_ver, limit)
                    .await
                    .unwrap();
                let asked = read_frame(&mut stream).await.unwrap().unwrap();
                assert_eq!(
                    serde_json::from_slice::<ClientControlRequest>(&asked.body).unwrap(),
                    ClientControlRequest::CatalogList {
                        module_id: Some("callosum".into())
                    }
                );
                let entry = CatalogEntry::new(module, vec![], vec![]);
                let entry = entry.with_capabilities(Some(CapabilityDeclarations {
                    provides: provides.into_iter().map(Into::into).collect(),
                    requires: vec![],
                    must_never_reach: vec![],
                }));
                let reply = ClientControlResponse::CatalogList {
                    generation: 1,
                    modules: vec![entry],
                    subc_ops: vec![],
                };
                let reply = Frame::build(
                    FrameType::Response,
                    crate::control_flags(),
                    0,
                    0,
                    asked.header.corr,
                    serde_json::to_vec(&reply).unwrap(),
                );
                write_frame(&mut stream, &reply.unwrap()).await.unwrap();
            }
        });
        for (module, provides, expected) in entries {
            let says = devices.names_resync().await;
            assert_eq!(says, expected, "{module} {provides:?}");
        }
        daemon.await.unwrap();
    }
}
