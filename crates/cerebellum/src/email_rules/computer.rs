use std::time::Duration;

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

/// The id of this computer in a test, in place of what Connected Devices says.
#[cfg(any(test, app_commands_test_support))]
#[derive(Default)]
pub(crate) struct Fixture {
    pub(crate) self_id: Option<ComputerId>,
    /// What it is from now on, in place of `self_id`.
    #[cfg(test)]
    pub(crate) self_now: std::sync::Mutex<Option<Option<ComputerId>>>,
}

pub(crate) async fn computer_self_on(
    management: &crate::management::ManagementPlane,
) -> Result<ComputerId, ComputerUnavailable> {
    #[cfg(test)]
    if let Some(now) = &*management.abilities.email_fixture.self_now.lock().unwrap() {
        return now.clone().ok_or(ComputerUnavailable);
    }
    #[cfg(any(test, app_commands_test_support))]
    if let Some(id) = &management.abilities.email_fixture.self_id {
        return Ok(id.clone());
    }
    management
        .abilities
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
