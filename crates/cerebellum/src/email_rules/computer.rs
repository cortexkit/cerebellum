use std::{sync::OnceLock, time::Duration};

use cerebellum_core::peer_route::Opener;

use super::ComputerId;

const REQUEST: &[u8] = br#"{"method":"callosum.computers_read","params":{}}"#;
const READ_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(crate) struct ComputerUnavailable;

pub(crate) struct ComputerReader(Reader);

enum Reader {
    Live(Box<dyn Opener>),
    /// The attended programs run without a daemon that could name the computer.
    #[cfg(all(
        feature = "desk-probe",
        target_os = "macos",
        any(test, mail_address_reviewed)
    ))]
    Attended(ComputerId),
}

impl ComputerReader {
    pub(crate) fn new(opener: Box<dyn Opener>) -> Self {
        Self(Reader::Live(opener))
    }

    /// Always names this computer, without asking a daemon.
    #[cfg(all(
        feature = "desk-probe",
        target_os = "macos",
        mail_address_reviewed,
        not(test)
    ))]
    pub(crate) fn made_up(id: ComputerId) -> Self {
        Self(Reader::Attended(id))
    }

    async fn read(&self) -> Result<ComputerId, ComputerUnavailable> {
        #[allow(
            clippy::infallible_destructuring_match,
            reason = "The attended variant is available only in Mac desk-probe builds"
        )]
        let opener = match &self.0 {
            Reader::Live(opener) => opener,
            #[cfg(all(
                feature = "desk-probe",
                target_os = "macos",
                any(test, mail_address_reviewed)
            ))]
            Reader::Attended(id) => return Ok(id.clone()),
        };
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

pub(crate) async fn computer_self_on(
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
