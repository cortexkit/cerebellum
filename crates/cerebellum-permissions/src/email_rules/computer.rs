use std::{sync::OnceLock, time::Duration};

use cerebellum_core::peer_route::Opener;

use super::ComputerId;

const REQUEST: &[u8] = br#"{"method":"callosum.computers_read","params":{}}"#;
const READ_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub struct ComputerUnavailable;

pub struct ComputerReader(Box<dyn Opener>);

impl ComputerReader {
    pub fn new(opener: Box<dyn Opener>) -> Self {
        Self(opener)
    }

    async fn read(&self) -> Result<ComputerId, ComputerUnavailable> {
        let opener = &self.0;
        // A refusal (including no recorded identity or no caller admission)
        // is not an identity. Never fall back to a fingerprint or peer id.
        tokio::time::timeout(READ_LIMIT, async {
            let mut route = opener.open().await.map_err(|_| ComputerUnavailable)?;
            let reply = route.call(REQUEST).await.map_err(|_| ComputerUnavailable)?;
            decode(&reply)
        })
        .await
        .map_err(|_| ComputerUnavailable)?
    }
}

pub async fn computer_self_on(
    reader: &OnceLock<ComputerReader>,
) -> Result<ComputerId, ComputerUnavailable> {
    reader.get().ok_or(ComputerUnavailable)?.read().await
}

fn decode(bytes: &[u8]) -> Result<ComputerId, ComputerUnavailable> {
    #[derive(serde::Deserialize)]
    struct Local {
        machine_id: String,
    }

    #[derive(serde::Deserialize)]
    struct Reply {
        #[serde(rename = "self")]
        local: Local,
    }

    let reply: Reply = serde_json::from_slice(bytes).map_err(|_| ComputerUnavailable)?;
    ComputerId::from_connected_devices_self(reply.local.machine_id).ok_or(ComputerUnavailable)
}

#[cfg(test)]
mod tests;
