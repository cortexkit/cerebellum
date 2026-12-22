use std::{path::PathBuf, time::Duration};

use crate::login_capture::vault::{ClaustrumVault, CookieVault};

use super::ComputerId;

const REQUEST: &[u8] = br#"{"method":"callosum.computers_read","params":{}}"#;
const READ_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(crate) struct ComputerUnavailable;

pub(crate) struct ComputerReader(ClaustrumVault);

impl ComputerReader {
    pub(crate) fn supervised(connection_file: PathBuf, module_id: String) -> Self {
        Self(ClaustrumVault::management(
            connection_file,
            module_id,
            "callosum",
        ))
    }

    async fn read(&self) -> Result<ComputerId, ComputerUnavailable> {
        // A refusal (including no recorded identity or no caller admission)
        // is not an identity. Never fall back to a fingerprint or peer id.
        tokio::time::timeout(READ_LIMIT, async {
            let mut route = self.0.open().await.map_err(|_| ComputerUnavailable)?;
            let reply = route.call(REQUEST).await.map_err(|_| ComputerUnavailable)?;
            decode(&reply)
        })
        .await
        .map_err(|_| ComputerUnavailable)?
    }
}

pub(crate) async fn computer_self(
    planes: &crate::Planes,
) -> Result<ComputerId, ComputerUnavailable> {
    computer_self_on(&planes.management).await
}

pub(crate) async fn computer_self_on(
    management: &crate::management::ManagementPlane,
) -> Result<ComputerId, ComputerUnavailable> {
    #[cfg(test)]
    if let Some(now) = &*management.email_fixture.self_now.lock().unwrap() {
        return now.clone().ok_or(ComputerUnavailable);
    }
    #[cfg(any(test, app_commands_test_support))]
    if let Some(id) = &management.email_fixture.self_id {
        return Ok(id.clone());
    }
    management
        .email_computer
        .get()
        .ok_or(ComputerUnavailable)?
        .read()
        .await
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
