use super::admission::{admit, Admission, PeerIdentity};
use super::{Reason, UserBrowserBridge};
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};

#[cfg(any(test, all(unix, chrome_fixtures)))]
use super::admission::{check_legacy_parent, CheckParent, PeerEvidence, VerifyPeer};
#[cfg(any(test, all(unix, chrome_fixtures)))]
use super::withdrawal::Withdrawal;
#[cfg(any(test, all(unix, chrome_fixtures)))]
use super::BridgeListener;
#[cfg(any(test, all(unix, chrome_fixtures)))]
use std::path::Path;

pub(super) struct SocketListener {
    bridge: UserBrowserBridge,
    task: tokio::task::JoinHandle<()>,
    path: PathBuf,
    inode: u64,
    device: u64,
}

#[derive(Clone, Copy)]
pub(super) enum SocketPermissions {
    Private,
    #[cfg(all(target_os = "linux", feature = "bridge-test-identities"))]
    Permissive,
}

impl SocketListener {
    pub(super) fn bind(
        bridge: UserBrowserBridge,
        path: PathBuf,
        admission: Admission,
    ) -> io::Result<Self> {
        Self::bind_with_permissions(bridge, path, admission, SocketPermissions::Private)
    }

    pub(super) fn bind_with_permissions(
        bridge: UserBrowserBridge,
        path: PathBuf,
        admission: Admission,
        permissions: SocketPermissions,
    ) -> io::Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket has no parent"))?;
        let (directory_mode, socket_mode, permission_error) = match permissions {
            SocketPermissions::Private => {
                cerebellum_core::private_fs::create_dir_all_durable(parent)?;
                (
                    0o700,
                    0o600,
                    "bridge directory must be owned by the current user with mode 0700",
                )
            }
            #[cfg(all(target_os = "linux", feature = "bridge-test-identities"))]
            SocketPermissions::Permissive => {
                // The fixture must supply its own directory; never widen an existing one.
                (
                    0o755,
                    0o666,
                    "test bridge directory must be owned by the current user with mode 0755",
                )
            }
        };
        let directory = std::fs::symlink_metadata(parent)?;
        let mode_mask = if cfg!(target_os = "linux") {
            0o7777
        } else {
            0o777
        };
        if !directory.is_dir()
            || directory.uid() != current_uid()
            || directory.mode() & mode_mask != directory_mode
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                permission_error,
            ));
        }
        if let Ok(metadata) = std::fs::symlink_metadata(&path) {
            if !metadata.file_type().is_socket() || metadata.uid() != current_uid() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "existing bridge path is not an owned socket",
                ));
            }
            match std::os::unix::net::UnixStream::connect(&path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "a bridge server is already listening",
                    ))
                }
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(&path)?
                }
                Err(error) => return Err(error),
            }
        }
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(socket_mode))?;
        let metadata = std::fs::symlink_metadata(&path)?;
        let instance = bridge.clone();
        let task = tokio::spawn(async move {
            accept_peers(instance, admission, connection_time, || async {
                listener.accept().await.map(|(stream, _)| stream)
            })
            .await;
        });
        Ok(Self {
            bridge,
            task,
            path,
            inode: metadata.ino(),
            device: metadata.dev(),
        })
    }
}

/// When the peer connected, for the comparison with the start of its process.
#[cfg(target_os = "linux")]
fn connection_time() -> u64 {
    // Every process counts as started after time zero, so an unreadable clock
    // refuses the peers that need this comparison.
    cerebellum_bridge_protocol::linux::read_boot_ticks().unwrap_or(0)
}

/// Only the Linux check uses the time.
#[cfg(not(target_os = "linux"))]
fn connection_time() -> u64 {
    0
}

async fn accept_peers<A, F>(
    instance: UserBrowserBridge,
    admission: Admission,
    connection_time: impl Fn() -> u64,
    mut accept: A,
) where
    A: FnMut() -> F,
    F: std::future::Future<Output = io::Result<UnixStream>>,
{
    let slots = Arc::new(tokio::sync::Semaphore::new(8));
    let mut peers = tokio::task::JoinSet::new();
    let mut retry = Duration::from_millis(10);
    loop {
        tokio::select! {
            accepted = accept() => {
                let (stream, connected_at) = match accepted {
                    Ok(stream) => {
                        // Before anything else: a process that starts after this
                        // reading can't pass for the peer. One that started while
                        // the connection waited to be accepted still can.
                        let connected_at = connection_time();
                        retry = Duration::from_millis(10);
                        (stream, connected_at)
                    }
                    Err(_) => {
                        // Descriptor pressure and aborted connections can clear
                        // without a rebind. Back off up to one second rather
                        // than spinning on a persistent error.
                        tokio::time::sleep(retry).await;
                        retry = (retry * 2).min(Duration::from_secs(1));
                        continue;
                    }
                };
                let Ok(slot) = slots.clone().try_acquire_owned() else { continue; };
                let bridge = instance.clone();
                let admission = admission.clone();
                peers.spawn(async move {
                    let _slot = slot;
                    let identity = peer_identity(&stream, connected_at, &admission);
                    admit(bridge, stream, identity, admission).await;
                });
            }
            _ = peers.join_next(), if !peers.is_empty() => {},
        }
    }
}

impl Drop for SocketListener {
    fn drop(&mut self) {
        self.bridge.shutdown();
        self.task.abort();
        // Do not remove a path another process substituted after this bind.
        if let Ok(metadata) = std::fs::symlink_metadata(&self.path) {
            if metadata.ino() == self.inode && metadata.dev() == self.device {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

fn current_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
fn peer_identity(
    stream: &UnixStream,
    connected_at: u64,
    admission: &Admission,
) -> Result<PeerIdentity, Reason> {
    match admission {
        #[cfg(target_os = "linux")]
        Admission::Linux { .. } => {
            super::linux::observe_peer(stream, connected_at).map(PeerIdentity::Linux)
        }
        #[cfg(target_os = "macos")]
        Admission::MacOs => {
            use std::os::fd::AsFd;
            require_same_uid(stream)?;
            stream
                .as_fd()
                .try_clone_to_owned()
                .map(PeerIdentity::MacOs)
                .map_err(|_| Reason::UnsignedPeer)
        }
        // The listener must be able to close the socket while a test check is stalled.
        #[cfg(any(test, all(unix, chrome_fixtures)))]
        Admission::Injected { .. } => {
            require_same_uid(stream)?;
            Ok(PeerIdentity::Test { connected_at })
        }
    }
}

#[cfg(any(target_os = "macos", test, all(unix, chrome_fixtures)))]
fn require_same_uid(stream: &UnixStream) -> Result<(), Reason> {
    if stream
        .peer_cred()
        .is_ok_and(|credentials| credentials.uid() == current_uid())
    {
        Ok(())
    } else {
        Err(Reason::WrongUser)
    }
}

#[cfg(any(test, all(unix, chrome_fixtures)))]
pub(super) use super::session::{read_frame, write_frame};

#[cfg(any(test, all(unix, chrome_fixtures)))]
impl BridgeListener {
    fn bind_at(
        bridge: UserBrowserBridge,
        path: PathBuf,
        verifier: VerifyPeer,
        check_parent: CheckParent,
    ) -> io::Result<Self> {
        let socket =
            SocketListener::bind(bridge, path, Admission::injected(verifier, check_parent))?;
        Ok(Self { _socket: socket })
    }
}

#[cfg(any(test, all(unix, chrome_fixtures)))]
pub(super) fn test_listener(
    bridge: UserBrowserBridge,
    path: &Path,
    signed: bool,
) -> io::Result<BridgeListener> {
    #[cfg(target_os = "macos")]
    if !signed {
        let socket = SocketListener::bind(bridge, path.to_path_buf(), Admission::MacOs)?;
        return Ok(BridgeListener { _socket: socket });
    }

    let verifier: VerifyPeer = if signed {
        Arc::new(|_| Ok((PeerEvidence::Test { _retained: None }, Withdrawal::never())))
    } else {
        Arc::new(|_| Err(Reason::UnsignedPeer))
    };
    BridgeListener::bind_at(
        bridge,
        path.to_path_buf(),
        verifier,
        Arc::new(check_legacy_parent),
    )
}

#[cfg(test)]
mod admission_tests;

#[cfg(any(test, chrome_fixtures))]
pub(crate) mod test_fixture;

#[cfg(test)]
mod accept_tests {
    use super::*;
    use cerebellum_bridge_protocol::Frame;

    #[tokio::test(start_paused = true)]
    async fn audit_accept_errors_back_off_and_still_serve_the_next_peer() {
        let (server, mut client) = UnixStream::pair().unwrap();
        let attempts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let times = attempts.clone();
        let mut server = Some(server);
        let task = tokio::spawn(accept_peers(
            UserBrowserBridge::new(),
            Admission::injected(
                Arc::new(|_| Err(Reason::ProtocolError)),
                Arc::new(check_legacy_parent),
            ),
            connection_time,
            move || {
                let index = {
                    let mut times = times.lock().unwrap();
                    let index = times.len();
                    times.push(tokio::time::Instant::now());
                    index
                };
                let stream = if index == 8 { server.take() } else { None };
                async move {
                    if index < 8 {
                        Err(io::Error::from(io::ErrorKind::ConnectionAborted))
                    } else if let Some(stream) = stream {
                        Ok(stream)
                    } else {
                        std::future::pending().await
                    }
                }
            },
        ));
        let reply = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut client))
            .await
            .expect("accept retries must reach a reconnected peer")
            .expect("the listener must not exit on an accept error");
        assert!(matches!(reply, Frame::HostRefused { .. }));
        let times = attempts.lock().unwrap();
        assert!(times.len() >= 9);
        for (index, pair) in times[..9].windows(2).enumerate() {
            assert_eq!(
                pair[1] - pair[0],
                Duration::from_millis((10u64 << index).min(1000))
            );
        }
        task.abort();
    }

    /// The process of the peer is opened in a task of its own, which can start
    /// late. The clock has to be read before that, directly after the accept.
    #[tokio::test]
    async fn the_time_read_directly_after_an_accept_reaches_the_check() {
        let (server, mut client) = UnixStream::pair().unwrap();
        let steps = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = |step: &'static str| {
            let steps = steps.clone();
            move || steps.lock().unwrap().push(step)
        };
        let (accepting, reading_clock, verifying) = (log("accept"), log("clock"), log("verify"));
        let checked = Arc::new(std::sync::Mutex::new(None));
        let seen = checked.clone();
        let mut server = Some(server);
        let task = tokio::spawn(accept_peers(
            UserBrowserBridge::new(),
            Admission::injected(
                Arc::new(move |identity| {
                    verifying();
                    if let PeerIdentity::Test { connected_at } = identity {
                        *seen.lock().unwrap() = Some(connected_at);
                    }
                    Err(Reason::UnsignedPeer)
                }),
                Arc::new(check_legacy_parent),
            ),
            move || {
                reading_clock();
                1234
            },
            move || {
                accepting();
                let stream = server.take();
                async move {
                    match stream {
                        Some(stream) => Ok(stream),
                        None => std::future::pending().await,
                    }
                }
            },
        ));
        tokio::time::timeout(Duration::from_secs(10), read_frame(&mut client))
            .await
            .expect("the peer must get its refusal")
            .unwrap();
        task.abort();
        assert_eq!(
            steps.lock().unwrap()[..4],
            ["accept", "clock", "accept", "verify"]
        );
        assert_eq!(*checked.lock().unwrap(), Some(1234));
    }
}
