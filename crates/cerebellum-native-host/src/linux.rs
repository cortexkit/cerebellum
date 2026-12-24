use crate::relay::{establish_session, relay};
use cerebellum_bridge_protocol::linux::{
    attest_parent, observe_peer, read_boot_ticks, wait_out_start_tick,
};
use cerebellum_bridge_protocol::linux_socket_path;
use cerebellum_bridge_protocol::peer_trust::PeerTrust;
use cerebellum_bridge_protocol::HostParentAttestation;
use std::cell::Cell;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

mod connect;
#[cfg(feature = "bridge-test-identities")]
mod test_hooks;
#[cfg(test)]
mod tests;

/// Must be longer than the check's own `PACKAGE_CHECK_LIMIT`.
const CHECK_TIMEOUT: Duration = Duration::from_secs(1);

pub(super) fn run() -> io::Result<()> {
    let origin = crate::extension_origin(std::env::args_os())?;
    let trust = PeerTrust::for_build(|| ());
    let parent_trust = trust.clone();
    let (parent, connection) = check_on_worker(move || {
        #[cfg(feature = "bridge-test-identities")]
        test_hooks::checkpoint("step-1")?;
        let parent = attest_parent(&parent_trust);
        #[cfg(feature = "bridge-test-identities")]
        let parent = parent.inspect_err(crate::ci_diagnostics::parent_refusal);
        let parent = parent?;
        let path = socket_path()?;
        // SAFETY: geteuid takes no inputs and does not access caller-owned memory.
        check_endpoint(&path, unsafe { libc::geteuid() })?;
        let connection = connect::PendingConnection::new(&path)?;
        Ok((parent, connection))
    })?;

    let attestation = parent.attestation().clone();
    // The server counts as connected until the relay has ended.
    let mut server = None;
    let session = establish_timed_session(
        origin,
        attestation,
        || {
            wait_out_start_tick();
            // Only the caller connects. A late procfs check cannot open the
            // socket, and the checked parent stays pinned across connect.
            let _parent = check_on_worker(move || {
                parent.check_before_connect()?;
                Ok(parent)
            })?;
            connection.open(read_boot_ticks)
        },
        |socket, connected_at| {
            let peer_socket = socket.try_clone()?;
            let open = check_on_worker(move || {
                #[cfg(feature = "bridge-test-identities")]
                test_hooks::checkpoint("step-2")?;
                let peer = observe_peer(&peer_socket, connected_at).map_err(io::Error::other)?;
                #[cfg(feature = "bridge-test-identities")]
                test_hooks::record_peer("step-2", peer.test_source())?;
                drop(peer_socket);
                peer.verify_cerebellum(&trust)
            })?;
            crate::close_when_withdrawn(&open, socket)?;
            server = Some(open);
            Ok(())
        },
    );
    #[cfg(feature = "bridge-test-identities")]
    let session = session.inspect_err(crate::ci_diagnostics::handshake_failure);
    let (socket, epoch) = session?;
    let end = relay(socket, epoch, io::stdin(), &mut io::stdout().lock());
    drop(server);
    end.into_result()
}

/// [`establish_session`] with a connection that reports when it was made, which the
/// check of the server needs.
fn establish_timed_session(
    origin: String,
    attestation: HostParentAttestation,
    connect: impl FnOnce() -> io::Result<(UnixStream, u64)>,
    check_server: impl FnOnce(&UnixStream, u64) -> io::Result<()>,
) -> io::Result<(UnixStream, u64)> {
    let connection_time = Cell::new(0);
    establish_session(
        origin,
        || Ok(attestation),
        || {
            let (socket, connected_at) = connect()?;
            connection_time.set(connected_at);
            Ok(socket)
        },
        |socket| check_server(socket, connection_time.get()),
    )
}

fn socket_path() -> io::Result<PathBuf> {
    #[cfg(feature = "bridge-test-identities")]
    if let Some(path) = test_hooks::socket_override()? {
        return Ok(path);
    }
    linux_socket_path()
}

fn check_endpoint(path: &Path, euid: u32) -> io::Result<()> {
    let directory = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket has no parent directory",
        )
    })?;
    let dir = fs::symlink_metadata(directory)?;
    if !dir.is_dir() || !owned_with_mode(&dir, euid, 0o700) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "bridge socket directory must be owned by the current user and have mode 0700",
        ));
    }
    let socket = fs::symlink_metadata(path)?;
    if !socket.file_type().is_socket() || !owned_with_mode(&socket, euid, 0o600) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "bridge socket must be owned by the current user and have mode 0600",
        ));
    }
    Ok(())
}

fn owned_with_mode(metadata: &fs::Metadata, euid: u32, mode: u32) -> bool {
    metadata.uid() == euid && metadata.mode() & 0o7777 == mode
}

fn check_on_worker<T: Send + 'static>(
    check: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let deadline = Instant::now() + CHECK_TIMEOUT;
    let (tx, rx) = mpsc::channel();
    // The check owns its inputs; dropping the thread handle leaves it
    // detached so a stalled filesystem read cannot hold the process open.
    thread::Builder::new().spawn(move || {
        let _ = tx.send(check());
    })?;

    let result = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    match result {
        Ok(result) if Instant::now() < deadline => result,
        Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "bridge authentication check timed out",
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(io::Error::other("bridge authentication worker stopped"))
        }
    }
}
