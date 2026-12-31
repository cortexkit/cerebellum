//! Authenticate the catalog client as the running module before opening its route.

use std::path::PathBuf;

use serde_json::json;
use subc_protocol::{BindIdentity, RouteTarget};

use crate::ability_catalog::{reader::CallError, route::DaemonCatalog, SERVICE};

pub(crate) fn from_config(config: &crate::ModuleConfig) -> DaemonCatalog {
    for_connection_file(
        config.connection_file_path.clone(),
        config.module_id.clone(),
    )
}

pub(crate) fn for_connection_file(connection_file: PathBuf, module_id: String) -> DaemonCatalog {
    DaemonCatalog::new(
        connection_file,
        module_id,
        |stream, cutoff| {
            Box::pin(async move {
                crate::registration::bind_consumer(stream, cutoff)
                    .await
                    .map_err(|_| CallError::Transport)?;
                Ok(())
            })
        },
        open_body,
    )
}

fn open_body(module_id: &str) -> Vec<u8> {
    let target = RouteTarget::ManagementSurface {
        module_id: "entorhinal".into(),
    };
    let identity = BindIdentity::new("cerebellum", SERVICE);
    if subc_os::registration_channel::supervised() {
        return crate::channel_route::open(target, &identity, None);
    }
    let mut body = json!({"op": "route.open", "target": target, "identity": identity});
    if let Some(nonce) = crate::launch_nonce::for_consumer_identity() {
        body["consumer_identity"] = json!({"module_id": module_id, "launch_nonce": nonce});
    }
    serde_json::to_vec(&body).expect("the route open body serializes")
}
