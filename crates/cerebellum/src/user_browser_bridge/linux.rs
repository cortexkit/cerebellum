use super::admission::Admission;
use super::socket::{SocketListener, SocketPermissions};
use super::{Reason, UserBrowserBridge};
use cerebellum_bridge_protocol::linux::{self, PeerIdentity, PeerObservationError, VerifiedHost};
use cerebellum_bridge_protocol::peer_trust::{OpenPeer, PeerTrust};
use cerebellum_bridge_protocol::{bridge_enabled, linux_socket_path, HostParentAttestation};
use std::io;
use std::os::fd::AsFd;
use std::path::PathBuf;

#[cfg(feature = "bridge-test-identities")]
mod test_hooks;
#[cfg(test)]
mod tests;

const REVISION: Option<&str> = option_env!("CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION");

pub(super) fn build_enabled() -> bool {
    bridge_enabled(REVISION)
}

pub(super) fn bind(bridge: UserBrowserBridge) -> io::Result<SocketListener> {
    let trust = PeerTrust::for_build(|| ());
    bind_with(bridge, REVISION, trust, linux::probe_kernel, endpoint)
}

fn bind_with(
    bridge: UserBrowserBridge,
    revision: Option<&str>,
    trust: PeerTrust,
    probe: impl FnOnce() -> io::Result<()>,
    endpoint: impl FnOnce() -> io::Result<(PathBuf, SocketPermissions)>,
) -> io::Result<SocketListener> {
    if !bridge_enabled(revision) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native messaging is not enabled in this build",
        ));
    }
    probe()?;
    let (path, permissions) = endpoint()?;
    let admission = Admission::linux(trust, &bridge);
    match permissions {
        SocketPermissions::Private => SocketListener::bind(bridge, path, admission),
        #[cfg(feature = "bridge-test-identities")]
        SocketPermissions::Permissive => {
            SocketListener::bind_with_permissions(bridge, path, admission, permissions)
        }
    }
}

fn endpoint() -> io::Result<(PathBuf, SocketPermissions)> {
    #[cfg(feature = "bridge-test-identities")]
    if let Some(endpoint) = test_hooks::endpoint_override()? {
        return Ok(endpoint);
    }
    Ok((linux_socket_path()?, SocketPermissions::Private))
}

pub(super) fn observe_peer(socket: &impl AsFd, connected_at: u64) -> Result<PeerIdentity, Reason> {
    linux::observe_peer(socket, connected_at).map_err(|error| match error {
        PeerObservationError::WrongUser => Reason::WrongUser,
        PeerObservationError::Observation(_) => Reason::UnsignedPeer,
    })
}

pub(super) fn verify_host(
    identity: PeerIdentity,
    trust: &PeerTrust,
) -> Result<(VerifiedHost, OpenPeer), Reason> {
    #[cfg(feature = "bridge-test-identities")]
    test_hooks::checkpoint("step-3", identity.test_source()).map_err(|_| Reason::UnsignedPeer)?;
    identity
        .verify_host(trust)
        .map_err(|_| Reason::UnsignedPeer)
}

pub(super) fn check_parent(
    host: VerifiedHost,
    parent: &HostParentAttestation,
    trust: &PeerTrust,
) -> Result<(), Reason> {
    #[cfg(feature = "bridge-test-identities")]
    test_hooks::checkpoint("step-3-parent", host.test_source())
        .map_err(|_| Reason::ParentAttestationInvalid)?;
    host.recheck_parent(parent, trust)
        .map_err(|_| Reason::ParentAttestationInvalid)
}
