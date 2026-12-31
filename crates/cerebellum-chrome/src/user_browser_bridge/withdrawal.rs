//! The end of a connection whose peer stopped being trusted.

#[cfg(any(target_os = "linux", windows))]
use cerebellum_bridge_protocol::peer_trust::OpenPeer;
use tokio::sync::watch;

/// Tells a connection that its peer's signing key was withdrawn, or that the
/// key list became unusable. The peer counts as open until this is dropped.
pub(super) struct Withdrawal {
    signal: Option<watch::Receiver<bool>>,
    #[cfg(any(target_os = "linux", windows))]
    _open: Option<OpenPeer>,
}

impl Withdrawal {
    /// For peers without a listed key: macOS checks Apple's signature instead.
    #[cfg(any(target_os = "macos", test, all(unix, chrome_fixtures)))]
    pub(super) fn never() -> Self {
        Self {
            signal: None,
            #[cfg(any(target_os = "linux", windows))]
            _open: None,
        }
    }

    #[cfg(all(unix, test))]
    pub(super) fn signalled_by(signal: watch::Receiver<bool>) -> Self {
        let mut withdrawal = Self::never();
        withdrawal.signal = Some(signal);
        withdrawal
    }

    /// Wait for the withdrawal. Without one, this never ends.
    pub(super) async fn withdrawn(&mut self) {
        if let Some(signal) = &mut self.signal {
            if signal.wait_for(|withdrawn| *withdrawn).await.is_ok() {
                return;
            }
        }
        std::future::pending().await
    }
}

#[cfg(any(target_os = "linux", windows))]
impl From<OpenPeer> for Withdrawal {
    fn from(open: OpenPeer) -> Self {
        let (withdrawn, signal) = watch::channel(false);
        open.on_withdrawn(move || {
            withdrawn.send_replace(true);
        });
        Self {
            signal: Some(signal),
            _open: Some(open),
        }
    }
}
