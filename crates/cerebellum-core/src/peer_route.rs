//! The interface for a single peer route and its byte requests.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

pub const CATALOG_DEADLINE: Duration = Duration::from_secs(5);

/// Errors name the failed step, never a credential value or a daemon reply body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimError {
    MintUnavailable,
    MintRefused,
    MintMalformed,
    PresentFailed,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Why the peer could not be reached or asked. Carries daemon codes only,
/// never anything from a request or reply body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReachError {
    /// The local service could not create or present an outbound identity claim.
    Claim(ClaimError),
    /// No connection to the daemon: the connection file, the connect or the
    /// handshake failed, or the daemon closed the connection before the route
    /// opened.
    Unreachable,
    /// The daemon refused the route.open, with its code when it gave one.
    RouteRefused { code: Option<String> },
    /// The request was sent on an open route and no reply came back: the
    /// connection closed, or the daemon answered with an error frame.
    CallFailed { code: Option<String> },
}

/// Opens a route to a peer.
pub trait Opener: Send + Sync {
    /// Open one route to the peer.
    fn open(&self) -> BoxFuture<'_, Result<Box<dyn Route>, ReachError>>;
}

/// One open route to the peer. Dropping it closes the route.
pub trait Route: Send {
    /// Send one request body and return the reply body.
    fn call<'a>(&'a mut self, request: &'a [u8]) -> BoxFuture<'a, Result<Vec<u8>, ReachError>>;
}
