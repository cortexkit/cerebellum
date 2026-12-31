//! Deposit cookies through the supplied vault route, with bounded retries.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::vault_wire::{self, DepositReply, Deposited, SecretBytes};

/// The whole deposit, from connecting to the daemon to the vault's answer,
/// including every retry.
///
/// The person has just finished signing in and the agent's call is still
/// open, so this bounds how long both wait after the browser has closed. A
/// healthy deposit is a loopback connect, an HMAC handshake, one route open
/// and one store write: tens of milliseconds. The slack covers a daemon that
/// has to start or warm claustrum on the route open (seconds) and the retry
/// backoff below (under two seconds). Fifteen seconds is well past all of
/// that, and short enough that a wedged daemon is reported while the person is
/// still at the screen.
pub const DEPOSIT_DEADLINE: Duration = Duration::from_secs(15);

/// The pause before each retry of a transient refusal: three retries, about
/// 1.75 s in all. A transient refusal is the store being busy or failing a
/// write, which clears in a fraction of a second when it clears at all;
/// waiting longer only delays the reply that says to try again.
pub const RETRY_BACKOFF: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_millis(1_000),
];

pub use cerebellum_core::peer_route::{
    BoxFuture, Opener as CookieVault, ReachError as VaultReachError, Route as VaultRoute,
};

/// How a deposit ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepositEnd {
    Stored(Deposited),
    Cancelled,
    /// The vault refused. For a transient refusal, after the retries ran out.
    Refused(vault_wire::VaultRefusal),
    Unreachable,
    RouteRefused {
        code: Option<String>,
    },
    CallFailed {
        code: Option<String>,
    },
    /// The vault could not decode the request (an unknown, missing or
    /// mistyped field) and said so with a transport Error frame carrying
    /// [`vault_wire::INVALID_PARAMS`]. Nothing was written, and only a bug in
    /// this module's request causes it.
    RequestRejected,
    /// The deadline passed. `sent` says whether any request had been written,
    /// so whether the vault may have stored the login after all.
    DeadlineExceeded {
        sent: bool,
    },
    /// The vault answered outside the contract, or for another id.
    Malformed,
}

/// Deposit one request, retrying the transient class, all within `deadline`.
///
/// Takes the request by value so it is dropped, and so wiped, when the deposit
/// ends, whatever the ending: retries reuse the one buffer rather than
/// rebuilding it, because the cookie it was built from is already gone.
pub async fn deposit(
    admit: impl Fn() -> Result<
        cerebellum_computer::dispatch::MayAct,
        cerebellum_computer::dispatch::MayNotAct,
    >,
    vault: &dyn CookieVault,
    request: SecretBytes,
    credential_id: &str,
    deadline: Duration,
    backoff: &[Duration],
) -> DepositEnd {
    let sent = AtomicBool::new(false);
    let started = Instant::now();
    let attempt = async {
        let mut route = match vault.open().await {
            Ok(route) => route,
            Err(VaultReachError::Unreachable | VaultReachError::Claim(_)) => {
                return DepositEnd::Unreachable
            }
            Err(VaultReachError::RouteRefused { code }) => {
                return DepositEnd::RouteRefused { code }
            }
            Err(VaultReachError::CallFailed { code }) => return DepositEnd::CallFailed { code },
        };
        let mut retries = backoff.iter();
        loop {
            let Ok(admission) = admit() else {
                return DepositEnd::Cancelled;
            };
            sent.store(true, Ordering::Release);
            let reply = match crate::browser::activity::perform(admission, || {
                route.call(request.as_bytes())
            })
            .await
            {
                Ok(reply) => reply,
                Err(VaultReachError::CallFailed { code: Some(code) })
                    if code == vault_wire::INVALID_PARAMS =>
                {
                    return DepositEnd::RequestRejected
                }
                Err(VaultReachError::CallFailed { code })
                | Err(VaultReachError::RouteRefused { code }) => {
                    return DepositEnd::CallFailed { code }
                }
                Err(VaultReachError::Unreachable | VaultReachError::Claim(_)) => {
                    return DepositEnd::CallFailed { code: None }
                }
            };
            match vault_wire::parse_deposit_reply(&reply) {
                Ok(DepositReply::Deposited(deposited)) if deposited.id == credential_id => {
                    return DepositEnd::Stored(deposited)
                }
                // A reply naming another id answers some other request.
                Ok(DepositReply::Deposited(_)) | Err(_) => return DepositEnd::Malformed,
                Ok(DepositReply::Refused(refusal)) if refusal.is_transient() => {
                    match retries.next() {
                        // Only a retry that can still finish inside the
                        // deadline is worth its wait.
                        Some(wait) if started.elapsed() + *wait < deadline => {
                            tokio::time::sleep(*wait).await;
                        }
                        _ => return DepositEnd::Refused(refusal),
                    }
                }
                Ok(DepositReply::Refused(refusal)) => return DepositEnd::Refused(refusal),
            }
        }
    };
    let end = tokio::time::timeout(deadline, attempt)
        .await
        .unwrap_or_else(|_| DepositEnd::DeadlineExceeded {
            sent: sent.load(Ordering::Acquire),
        });
    drop(request);
    end
}
