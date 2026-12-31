#[cfg(test)]
use super::session::read_frame;
use super::session::{read_bounded_frame, refuse, serve_session};
use super::withdrawal::Withdrawal;
use super::{Reason, UserBrowserBridge, HOST_HELLO_DEADLINE};
#[cfg(target_os = "linux")]
use cerebellum_bridge_protocol::linux;
#[cfg(any(target_os = "linux", windows))]
use cerebellum_bridge_protocol::peer_trust::PeerTrust;
#[cfg(windows)]
use cerebellum_bridge_protocol::windows;
#[cfg(any(target_os = "macos", all(unix, any(test, chrome_fixtures))))]
use cerebellum_bridge_protocol::ParentAttestation;
use cerebellum_bridge_protocol::{
    Frame, HostParentAttestation, EXTENSION_ORIGIN, PROTOCOL_VERSION,
};
#[cfg(any(target_os = "macos", all(unix, any(test, chrome_fixtures))))]
use std::os::fd::OwnedFd;
#[cfg(any(test, all(unix, chrome_fixtures)))]
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};

pub(super) enum PeerIdentity {
    #[cfg(target_os = "macos")]
    MacOs(OwnedFd),
    #[cfg(target_os = "linux")]
    Linux(linux::PeerIdentity),
    #[cfg(windows)]
    Windows(windows::PeerIdentity),
    #[cfg(all(unix, any(test, chrome_fixtures)))]
    Test {
        #[cfg_attr(
            not(test),
            allow(dead_code, reason = "only the socket timing test reads this field")
        )]
        connected_at: u64,
    },
}

pub(super) enum PeerEvidence {
    #[cfg(target_os = "macos")]
    MacOs,
    #[cfg(target_os = "linux")]
    Linux(linux::VerifiedHost),
    #[cfg(windows)]
    Windows(windows::VerifiedHost),
    #[cfg(any(test, all(unix, chrome_fixtures)))]
    Test {
        #[cfg(unix)]
        _retained: Option<OwnedFd>,
    },
}

#[cfg(any(test, all(unix, chrome_fixtures)))]
pub(super) type VerifyPeer =
    Arc<dyn Fn(PeerIdentity) -> Result<(PeerEvidence, Withdrawal), Reason> + Send + Sync>;
#[cfg(any(test, all(unix, chrome_fixtures)))]
pub(super) type CheckParent =
    Arc<dyn Fn(PeerEvidence, HostParentAttestation) -> Result<(), Reason> + Send + Sync>;

#[derive(Clone)]
pub(super) enum Admission {
    #[cfg(target_os = "macos")]
    MacOs,
    #[cfg(target_os = "linux")]
    Linux {
        trust: PeerTrust,
        workers: blocking::VerificationWorkers,
    },
    #[cfg(windows)]
    Windows {
        trust: PeerTrust,
        workers: blocking::VerificationWorkers,
    },
    #[cfg(any(test, all(unix, chrome_fixtures)))]
    Injected {
        verify_peer: VerifyPeer,
        check_parent: CheckParent,
        workers: blocking::VerificationWorkers,
    },
}

enum Rejection {
    Refuse(Reason),
    Close,
}

#[cfg(windows)]
pub(super) const WINDOWS_HELLO_LIMIT: usize = 4 * 1024;

impl From<Reason> for Rejection {
    fn from(reason: Reason) -> Self {
        Self::Refuse(reason)
    }
}

pub(super) async fn admit(
    bridge: UserBrowserBridge,
    mut stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    identity: Result<PeerIdentity, Reason>,
    admission: Admission,
) {
    match authenticate(&mut stream, identity, admission).await {
        Ok(withdrawal) => serve_session(bridge, stream, withdrawal).await,
        Err(Rejection::Refuse(reason)) => refuse(&mut stream, reason).await,
        Err(Rejection::Close) => (),
    }
}

async fn authenticate(
    stream: &mut (impl AsyncRead + Unpin),
    identity: Result<PeerIdentity, Reason>,
    admission: Admission,
) -> Result<Withdrawal, Rejection> {
    // Reject a different user before opening or verifying the peer's executable.
    let (evidence, mut withdrawal) = admission.verify_peer(identity?).await?;
    // The peer counts as connected from here on: if its key is withdrawn before
    // the session starts, the connection just closes.
    tokio::select! {
        biased;
        _ = withdrawal.withdrawn() => return Err(Rejection::Close),
        admitted = check_hello(stream, evidence, admission) => admitted?,
    }
    Ok(withdrawal)
}

async fn check_hello(
    stream: &mut (impl AsyncRead + Unpin),
    evidence: PeerEvidence,
    admission: Admission,
) -> Result<(), Rejection> {
    #[cfg(windows)]
    let limit = WINDOWS_HELLO_LIMIT;
    #[cfg(not(windows))]
    let limit = cerebellum_bridge_protocol::MAX_FRAME_BYTES;
    let hello = tokio::time::timeout(HOST_HELLO_DEADLINE, read_bounded_frame(stream, limit)).await;
    let Ok(Ok(Frame::HostHello {
        protocol,
        extension_origin,
        parent,
    })) = hello
    else {
        return Err(Reason::ProtocolError.into());
    };
    if protocol != PROTOCOL_VERSION {
        return Err(Reason::ProtocolMismatch.into());
    }
    if extension_origin != EXTENSION_ORIGIN {
        return Err(Reason::ExtensionOriginMismatch.into());
    }
    admission.check_parent(evidence, parent).await
}

impl Admission {
    #[cfg(target_os = "linux")]
    pub(super) fn linux(trust: PeerTrust, bridge: &UserBrowserBridge) -> Self {
        Self::Linux {
            trust,
            workers: blocking::VerificationWorkers::new(bridge.0.gauges),
        }
    }

    #[cfg(windows)]
    pub(super) fn windows(trust: PeerTrust, bridge: &UserBrowserBridge) -> Self {
        Self::Windows {
            trust,
            workers: blocking::VerificationWorkers::new(bridge.0.gauges),
        }
    }

    #[cfg(any(test, all(unix, chrome_fixtures)))]
    pub(super) fn injected(verify_peer: VerifyPeer, check_parent: CheckParent) -> Self {
        static GAUGES: super::ConnectionGauges = super::ConnectionGauges::new();
        Self::Injected {
            verify_peer,
            check_parent,
            workers: blocking::VerificationWorkers::isolated(&GAUGES),
        }
    }

    async fn verify_peer(
        &self,
        identity: PeerIdentity,
    ) -> Result<(PeerEvidence, Withdrawal), Rejection> {
        match self {
            #[cfg(target_os = "macos")]
            Self::MacOs => tokio::task::spawn_blocking(move || verify_signed_host(identity))
                .await
                .map_err(|_| Rejection::Close)?
                .map(|evidence| (evidence, Withdrawal::never()))
                .map_err(Into::into),
            #[cfg(target_os = "linux")]
            Self::Linux { trust, workers } => {
                #[cfg(not(any(test, all(unix, chrome_fixtures))))]
                let PeerIdentity::Linux(identity) = identity;
                #[cfg(any(test, all(unix, chrome_fixtures)))]
                let PeerIdentity::Linux(identity) = identity
                else {
                    return Err(Reason::UnsignedPeer.into());
                };
                let trust = trust.clone();
                workers
                    .run(Reason::UnsignedPeer, move || {
                        super::linux::verify_host(identity, &trust)
                            .map(|(host, open)| (PeerEvidence::Linux(host), open.into()))
                    })
                    .await
            }
            #[cfg(windows)]
            Self::Windows { trust, workers } => {
                let PeerIdentity::Windows(identity) = identity;
                let trust = trust.clone();
                workers
                    .run(Reason::UnsignedPeer, move || {
                        super::windows::verify_host(identity, &trust)
                            .map(|(host, open)| (PeerEvidence::Windows(host), open.into()))
                    })
                    .await
            }
            #[cfg(any(test, all(unix, chrome_fixtures)))]
            Self::Injected {
                verify_peer,
                workers,
                ..
            } => {
                let verify_peer = verify_peer.clone();
                workers
                    .run(Reason::UnsignedPeer, move || verify_peer(identity))
                    .await
            }
        }
    }

    async fn check_parent(
        &self,
        evidence: PeerEvidence,
        parent: HostParentAttestation,
    ) -> Result<(), Rejection> {
        match self {
            #[cfg(target_os = "macos")]
            Self::MacOs => check_legacy_parent(evidence, parent).map_err(Into::into),
            #[cfg(target_os = "linux")]
            Self::Linux { trust, workers } => {
                #[cfg(not(any(test, all(unix, chrome_fixtures))))]
                let PeerEvidence::Linux(evidence) = evidence;
                #[cfg(any(test, all(unix, chrome_fixtures)))]
                let PeerEvidence::Linux(evidence) = evidence
                else {
                    return Err(Reason::ParentAttestationInvalid.into());
                };
                let trust = trust.clone();
                workers
                    .run(Reason::ParentAttestationInvalid, move || {
                        super::linux::check_parent(evidence, &parent, &trust)
                    })
                    .await
            }
            #[cfg(windows)]
            Self::Windows { trust, workers } => {
                #[cfg(not(test))]
                let PeerEvidence::Windows(evidence) = evidence;
                #[cfg(test)]
                let PeerEvidence::Windows(evidence) = evidence
                else {
                    return Err(Reason::ParentAttestationInvalid.into());
                };
                let trust = trust.clone();
                workers
                    .run(Reason::ParentAttestationInvalid, move || {
                        super::windows::check_parent(evidence, &parent, &trust)
                    })
                    .await
            }
            #[cfg(any(test, all(unix, chrome_fixtures)))]
            Self::Injected {
                check_parent,
                workers,
                ..
            } => {
                let check_parent = check_parent.clone();
                workers
                    .run(Reason::ParentAttestationInvalid, move || {
                        check_parent(evidence, parent)
                    })
                    .await
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn verify_signed_host(identity: PeerIdentity) -> Result<PeerEvidence, Reason> {
    #[cfg(not(any(test, all(unix, chrome_fixtures))))]
    let PeerIdentity::MacOs(socket) = identity;
    #[cfg(any(test, all(unix, chrome_fixtures)))]
    let PeerIdentity::MacOs(socket) = identity
    else {
        return Err(Reason::UnsignedPeer);
    };
    cerebellum_macos::peer_satisfies_requirement(
        &socket,
        cerebellum_bridge_protocol::HOST_REQUIREMENT,
        HOST_HELLO_DEADLINE,
    )
    .map(|_| PeerEvidence::MacOs)
    .map_err(|_| Reason::UnsignedPeer)
}

#[cfg(any(target_os = "macos", all(unix, any(test, chrome_fixtures))))]
pub(super) fn check_legacy_parent(
    _evidence: PeerEvidence,
    parent: HostParentAttestation,
) -> Result<(), Reason> {
    if parent.as_legacy().is_some_and(valid_parent) {
        Ok(())
    } else {
        Err(Reason::ParentAttestationInvalid)
    }
}

#[cfg(any(target_os = "macos", all(unix, any(test, chrome_fixtures))))]
fn valid_parent(parent: &ParentAttestation) -> bool {
    if parent.pid == 0 || parent.start_time_micros == 0 {
        return false;
    }
    match (&parent.team_id, &parent.probe_cdhash) {
        (Some(team), None) => team == "EQHXZ8M8AV",
        #[cfg(feature = "chrome-for-testing-parent-probe")]
        (None, Some(hash)) => hash == "8f2a5ce4af6d1cd71fe66113dd809e4d106c3106",
        _ => false,
    }
}

#[cfg(any(target_os = "linux", windows, test, all(unix, chrome_fixtures)))]
mod blocking;
#[cfg(any(target_os = "linux", windows))]
pub(super) use blocking::insert_pool_metrics;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wrong_user_is_refused_before_the_verifier_or_hello() {
        let (server, mut client) = tokio::io::duplex(1024);
        let bridge = UserBrowserBridge::new();
        let admission = Admission::injected(
            Arc::new(|_| panic!("a different user's image must not be verified")),
            Arc::new(|_, _| panic!("a different user's parent must not be checked")),
        );
        admit(bridge.clone(), server, Err(Reason::WrongUser), admission).await;
        assert_eq!(
            read_frame(&mut client).await.unwrap(),
            Frame::HostRefused {
                reason: "wrong_user".into(),
            }
        );
        assert_eq!(bridge.connected_epoch(), None);
    }
}
