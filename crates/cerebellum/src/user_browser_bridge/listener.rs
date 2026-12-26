#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use super::UserBrowserBridge;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use std::io;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use std::time::Duration;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub(crate) struct ListenerTask(tokio::task::JoinHandle<()>);

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
impl ListenerTask {
    pub(crate) fn start(bridge: UserBrowserBridge) -> Option<Self> {
        // A build without native messaging has no listener to recover.
        build_enabled().then(|| Self::with_bind(bridge, BridgeListener::bind))
    }

    fn with_bind<T: Send + 'static>(
        bridge: UserBrowserBridge,
        mut bind: impl FnMut(UserBrowserBridge) -> io::Result<T> + Send + 'static,
    ) -> Self {
        *bridge.0.listener_starting.lock().unwrap() = Some(tokio::time::Instant::now());
        Self(tokio::spawn(async move {
            let mut delay = Duration::from_secs(3);
            let _listener = loop {
                if let Ok(listener) = bind(bridge.clone()) {
                    *bridge.0.listener_starting.lock().unwrap() = None;
                    break listener;
                }
                tokio::time::sleep(delay).await;
                delay = Duration::from_secs(60);
            };
            // Owning the listener keeps its accept loop running without a retry timer.
            std::future::pending::<()>().await;
        }))
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn build_enabled() -> bool {
    #[cfg(target_os = "linux")]
    return super::linux::build_enabled();
    #[cfg(windows)]
    return super::windows::build_enabled();
    #[cfg(target_os = "macos")]
    true
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
impl Drop for ListenerTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Owns the private endpoint and its accept loop. Dropping it stops the listener
/// and connection; it never sends signals to Chrome or closes any browser tab.
pub struct BridgeListener {
    #[cfg(any(target_os = "macos", target_os = "linux", all(unix, test)))]
    pub(super) _socket: super::socket::SocketListener,
    #[cfg(windows)]
    _pipe: super::windows::PipeListener,
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows, all(unix, test))))]
    _unavailable: std::convert::Infallible,
}

impl BridgeListener {
    #[cfg(target_os = "macos")]
    pub fn bind(bridge: UserBrowserBridge) -> io::Result<Self> {
        let path = cortexkit_paths::cortexkit_run_dir()
            .map_err(io::Error::other)?
            .join("cerebellum/user-browser.sock");
        let socket =
            super::socket::SocketListener::bind(bridge, path, super::admission::Admission::MacOs)?;
        Ok(Self { _socket: socket })
    }

    #[cfg(target_os = "linux")]
    pub fn bind(bridge: UserBrowserBridge) -> io::Result<Self> {
        let socket = super::linux::bind(bridge)?;
        Ok(Self { _socket: socket })
    }

    #[cfg(windows)]
    pub fn bind(bridge: UserBrowserBridge) -> io::Result<Self> {
        let pipe = super::windows::bind(bridge)?;
        Ok(Self { _pipe: pipe })
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux", windows)))]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn a_build_without_native_messaging_has_no_listener_to_retry() {
        if !build_enabled() {
            let bridge = UserBrowserBridge::new();
            assert!(ListenerTask::start(bridge.clone()).is_none());
            assert_eq!(
                bridge.not_connected_remedy(),
                super::super::NOT_CONNECTED_REMEDY
            );
            assert_eq!(bridge.listener_health_message(), None);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_listener_retries_until_ready_and_reports_a_long_wait() {
        use tokio::time::{advance, timeout, Instant};

        let bridge = UserBrowserBridge::new();
        let start = Instant::now();
        let (attempts, mut times) = tokio::sync::mpsc::unbounded_channel();
        let mut count = 0;
        let _task = ListenerTask::with_bind(bridge.clone(), move |_| {
            count += 1;
            attempts.send(start.elapsed()).unwrap();
            if count == 6 {
                Ok(())
            } else {
                Err(io::ErrorKind::AddrInUse.into())
            }
        });
        assert_eq!(times.recv().await, Some(Duration::ZERO));
        assert!(bridge
            .not_connected_remedy()
            .contains("Try again in a minute."));
        assert_eq!(bridge.listener_health_message(), None);
        for seconds in [3, 63, 123, 183] {
            let attempt = timeout(Duration::from_secs(90), times.recv()).await;
            assert_eq!(attempt.unwrap(), Some(Duration::from_secs(seconds)));
        }
        assert!(bridge.listener_health_message().is_some());
        let attempt = timeout(Duration::from_secs(90), times.recv()).await;
        assert_eq!(attempt.unwrap(), Some(Duration::from_secs(243)));
        assert!(bridge.listener_health_message().is_none());
        assert_eq!(
            bridge.not_connected_remedy(),
            super::super::NOT_CONNECTED_REMEDY
        );
        advance(Duration::from_secs(120)).await;
        assert!(times.try_recv().is_err());
    }
}
