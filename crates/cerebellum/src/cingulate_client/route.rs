//! Routes the consent rules can open and use.

pub use cerebellum_core::peer_route::BoxFuture;

use super::live_call::LiveCall;
use super::wire::Refusal;

pub use crate::cingulate_daemon::DaemonCingulate;

/// Why a call to Cingulate produced no result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// The channel owner could not attest this outbound connection.
    Claim(crate::registration::ClaimError),
    /// Cingulate answered with an Error frame.
    Refused(Refusal),
    /// The daemon or the route failed: no connection, a refused route.open,
    /// a closed connection, or a reply outside the contract. Nothing about the
    /// card can be concluded from it.
    Transport { code: Option<String> },
    /// No live inbound call was held when the route was to be opened, so it
    /// was not opened.
    NotLive,
    /// The registry of raised cards could not be read, so no route is opened:
    /// raising a card would mean saving the registry over that file.
    RegistryUnreadable,
    /// The registry was written by a newer version of the module.
    RegistryNewer,
}

/// One open route to Cingulate. Dropping it closes the route.
pub trait CingulateRoute: Send {
    fn features(&self) -> Option<super::features::CingulateFeatures> {
        None
    }
    /// Send one request and return its `result` member.
    fn call<'a>(
        &'a mut self,
        method: &'a str,
        params: serde_json::Value,
    ) -> BoxFuture<'a, Result<serde_json::Value, CallError>>;
}

/// Opens routes to Cingulate. Production is [`DaemonCingulate`]; the wire
/// tests use a scripted double.
pub trait CingulateOpener: Send + Sync {
    /// Open one route under `live`'s session scope. Callers reach this only
    /// through `ConsentDesk::session`, which checks the call is still held.
    fn open<'a>(
        &'a self,
        live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>>;

    /// Open the module's own route, without any session. It can read and close
    /// the cards this module filed. The default is for openers that have none.
    fn open_own(&self) -> BoxFuture<'_, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async { Err(CallError::Transport { code: None }) })
    }

    /// Read the capabilities Cingulate advertises in the daemon's catalog,
    /// outside any agent's call. `None` when they can't be read: callers treat
    /// that as a peer that advertises nothing.
    fn features(&self) -> BoxFuture<'_, Option<super::features::CingulateFeatures>> {
        Box::pin(async { None })
    }
}
