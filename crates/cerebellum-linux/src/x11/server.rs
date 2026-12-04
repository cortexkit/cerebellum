//! Filesystem X socket and process evidence retained across X11 connections.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::bridge::{read_peer_credentials, PeerCredentials, PidFd};
use crate::identity::{socket_pidfd, IdentityReader, ProcessDirectory, SocketPeerProcess};
use crate::session::{NoSupportedSession, SessionRefusal};

pub(crate) const SOCKET_DIRECTORY: &str = "/tmp/.X11-unix";

/// A filesystem socket and its server, bound to the selected logind session.
/// The token cannot be constructed from a display name by an X11 caller.
#[derive(Clone, Debug)]
pub struct ProvenX11Server(Arc<ServerPeer>);

impl PartialEq for ProvenX11Server {
    fn eq(&self, other: &Self) -> bool {
        self.0.key == other.0.key
            && self.0.number == other.0.number
            && self.0.screen == other.0.screen
            && self.0.authority == other.0.authority
    }
}

impl Eq for ProvenX11Server {}

#[derive(Debug, PartialEq, Eq)]
struct PeerKey {
    path: PathBuf,
    socket: (u64, u64),
    pid: u32,
    uid: u32,
    pidfd: bool,
    image_generation: String,
    executable: PathBuf,
}

#[derive(Debug)]
pub(crate) struct ServerPeer {
    key: PeerKey,
    socket: File,
    executable: File,
    process: SocketPeerProcess,
    number: u16,
    screen: usize,
    authority: Option<PathBuf>,
}

impl ServerPeer {
    pub(crate) fn probe(
        directory: &Path,
        display: &str,
        authority: Option<PathBuf>,
        admit_peer: impl FnOnce(&PeerCredentials) -> Result<(), SessionRefusal>,
    ) -> Result<Self, SessionRefusal> {
        let (number, screen) = local_display(display).ok_or(NoSupportedSession)?;
        let path = directory.join(format!("X{number}"));
        let socket = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|_| NoSupportedSession)?;
        let meta = socket.metadata().map_err(|_| NoSupportedSession)?;
        let inode = socket_identity(&meta).ok_or(NoSupportedSession)?;
        let stream = connect_socket(&socket).map_err(|_| NoSupportedSession)?;
        let peer = read_peer_credentials(stream.as_fd()).map_err(|_| NoSupportedSession)?;
        admit_peer(&peer)?;
        let pid = u32::try_from(peer.pid)
            .ok()
            .filter(|&pid| pid != 0)
            .ok_or(NoSupportedSession)?;
        let process =
            SocketPeerProcess::open(stream.as_fd(), pid).map_err(|_| NoSupportedSession)?;
        // SO_PEERCRED uses the caller's PID namespace. A procfs mount from an
        // ancestor namespace could otherwise read an unrelated numeric PID.
        if process.procfs.read_thread_group_ids().as_deref().ok() != Some(&[std::process::id()]) {
            return Err(NoSupportedSession);
        }
        let (exe, image_generation) = process
            .read(ProcessDirectory::executable_snapshot)
            .map_err(|_| NoSupportedSession)?;
        let executable = fs::read_link(fd_path(&exe)).map_err(|_| NoSupportedSession)?;
        let server = Self {
            key: PeerKey {
                path,
                socket: inode,
                pid,
                uid: peer.uid,
                pidfd: process.pidfd.is_some(),
                image_generation,
                executable,
            },
            socket,
            executable: exe,
            process,
            number,
            screen,
            authority,
        };
        server.check_current()?;
        Ok(server)
    }

    pub(crate) fn pid(&self) -> u32 {
        self.key.pid
    }

    pub(crate) fn check_current(&self) -> Result<(), SessionRefusal> {
        let image = self
            .process
            .read(ProcessDirectory::image_generation)
            .map_err(|_| NoSupportedSession)?;
        let socket = fs::symlink_metadata(&self.key.path).map_err(|_| NoSupportedSession)?;
        if image != self.key.image_generation
            || socket_identity(&socket) != Some(self.key.socket)
            || fs::read_link(fd_path(&self.executable)).ok().as_ref() != Some(&self.key.executable)
        {
            return Err(NoSupportedSession);
        }
        Ok(())
    }

    pub(crate) fn check_xorg(&self, identity: &IdentityReader) -> Result<(), SessionRefusal> {
        if !matches!(
            self.key.executable.to_str(),
            Some("/usr/lib/xorg/Xorg" | "/usr/libexec/Xorg")
        ) {
            return Err(NoSupportedSession);
        }
        let proof = self
            .process
            .read(|proc| identity.prove_in(proc))
            .map_err(|_| NoSupportedSession)?;
        if proof.path != self.key.executable
            || proof.generation_evidence() != self.key.image_generation
            || !matches!(proof.subject.split_once(':'), Some(("dpkg" | "rpm", _)))
        {
            return Err(NoSupportedSession);
        }
        self.check_current()
    }

    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.key == other.key && self.check_current().is_ok() && other.check_current().is_ok()
    }

    pub(crate) fn seal(self: Arc<Self>) -> ProvenX11Server {
        ProvenX11Server(self)
    }

    fn validate_socket(&self, stream: &UnixStream) -> Result<(), SessionRefusal> {
        let peer = read_peer_credentials(stream.as_fd()).map_err(|_| NoSupportedSession)?;
        if u32::try_from(peer.pid).ok() != Some(self.key.pid) || peer.uid != self.key.uid {
            return Err(NoSupportedSession);
        }
        let pidfd =
            socket_pidfd(PidFd::open_peer(stream.as_fd())).map_err(|_| NoSupportedSession)?;
        match (&self.process.pidfd, &pidfd) {
            (Some(original), Some(peer)) => {
                // Distinct pidfd opens need not share a file description (or
                // have unique inodes on older kernels). Two live pidfds naming
                // the same PID in one procfs cannot name different processes.
                let same_pid = [original, peer].into_iter().all(|fd| {
                    fd.read_pid_with(|fd| self.process.procfs.read_fdinfo(fd))
                        .ok()
                        .flatten()
                        .and_then(|pid| u32::try_from(pid).ok())
                        == Some(self.key.pid)
                });
                if !same_pid || peer.read_ready().map_err(|_| NoSupportedSession)? {
                    return Err(NoSupportedSession);
                }
            }
            (None, None) => {}
            _ => return Err(NoSupportedSession),
        }
        // This also checks the retained pidfd is still live after sampling the
        // new peer. Without SO_PEERPIDFD the held proc directory supplies the
        // original start generation and executable identity.
        self.check_current()
    }
}

impl ProvenX11Server {
    /// Bind a private test display without relying on the operator's logind.
    #[cfg(any(test, feature = "x11-test-support"))]
    pub fn for_fixture(display: &str, authority: Option<&Path>) -> Result<Self, SessionRefusal> {
        Self::for_fixture_at(Path::new(SOCKET_DIRECTORY), display, authority)
    }

    #[cfg(any(test, feature = "x11-test-support"))]
    pub fn for_fixture_at(
        directory: &Path,
        display: &str,
        authority: Option<&Path>,
    ) -> Result<Self, SessionRefusal> {
        ServerPeer::probe(directory, display, authority.map(Path::to_owned), |peer| {
            (peer.uid == crate::bridge::read_effective_uid())
                .then_some(())
                .ok_or(NoSupportedSession)
        })
        .map(|peer| Arc::new(peer).seal())
    }

    pub(super) fn connect(&self) -> Result<UnixStream, SessionRefusal> {
        self.0.check_current()?;
        let stream = connect_socket(&self.0.socket).map_err(|_| NoSupportedSession)?;
        self.0.validate_socket(&stream)?;
        Ok(stream)
    }

    pub(super) fn setup(&self) -> (u16, usize, Option<&Path>) {
        (self.0.number, self.0.screen, self.0.authority.as_deref())
    }
}

pub(super) fn local_display(display: &str) -> Option<(u16, usize)> {
    let display = display
        .strip_prefix(':')
        .or_else(|| display.strip_prefix("unix/:"))
        .or_else(|| display.strip_prefix("unix:"))?;
    let (number, screen) = display.split_once('.').unwrap_or((display, "0"));
    if [number, screen]
        .iter()
        .any(|part| !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    Some((
        number.parse().ok()?,
        usize::from(screen.parse::<u16>().ok()?),
    ))
}

fn socket_identity(meta: &Metadata) -> Option<(u64, u64)> {
    meta.file_type()
        .is_socket()
        .then(|| (meta.dev(), meta.ino()))
}

fn fd_path(file: &File) -> PathBuf {
    format!("/proc/self/fd/{}", file.as_raw_fd()).into()
}

fn connect_socket(socket: &File) -> io::Result<UnixStream> {
    // Resolve the held filesystem inode, not a second lookup of the display
    // pathname. A rename between checks cannot redirect this connect.
    let path = fd_path(socket);
    let path = path.as_os_str().as_bytes();
    let mut address = libc::sockaddr_un {
        sun_family: libc::AF_UNIX as _,
        sun_path: [0; 108],
    };
    if path.len() + 1 > address.sun_path.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for (dest, &byte) in address.sun_path.iter_mut().zip(path) {
        *dest = byte as _;
    }
    let len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + path.len() + 1;
    // SAFETY: socket takes only values. A nonnegative result transfers one
    // fresh descriptor, owned here exactly once, even on connect failure.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: address is initialized and len lies within its storage. A full
    // backlog returns EAGAIN on the nonblocking socket rather than stalling.
    if unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&raw const address).cast(),
            len as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(UnixStream::from(fd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::UnixListener;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(case: &str) -> Self {
            let path = PathBuf::from(format!("/tmp/ck-x11-{case}-{}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn new_inode_is_refused_even_for_the_same_live_pid() {
        let directory = Scratch::new("inode");
        let path = directory.0.join("X1");
        let original = UnixListener::bind(&path).unwrap();
        let server = ProvenX11Server::for_fixture_at(&directory.0, ":1", None).unwrap();
        let _ = server.connect().unwrap();

        fs::rename(&path, directory.0.join("original")).unwrap();
        let replacement = UnixListener::bind(&path).unwrap();
        replacement.set_nonblocking(true).unwrap();
        assert!(matches!(server.connect(), Err(NoSupportedSession)));
        assert_eq!(
            replacement.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(original);
    }

    #[test]
    #[ignore = "requires two private Xvfb displays with RECORD enabled"]
    fn desktop_and_record_open_refuse_a_second_x_server() {
        use super::super::{Connection, Error};

        let first = std::env::var("CK_X11_PROOF_FIRST").unwrap();
        let second = std::env::var("CK_X11_PROOF_SECOND").unwrap();
        let socket = |display: &str| {
            let (number, _) = local_display(display).unwrap();
            Path::new(SOCKET_DIRECTORY).join(format!("X{number}"))
        };
        let directory = Scratch::new("two-servers");
        let (number, _) = local_display(&first).unwrap();
        let selected = directory.0.join(format!("X{number}"));
        fs::hard_link(socket(&first), &selected).unwrap();
        let proven = ProvenX11Server::for_fixture_at(&directory.0, &first, None).unwrap();
        let desktop = Connection::open_proven(&proven).unwrap();
        assert!(desktop.button_recorder().is_ok());
        let closed = Connection::open_proven(&proven).unwrap();
        closed.disconnect();
        assert!(closed.reopen_proven().is_ok());

        let other = ProvenX11Server::for_fixture(&second, None).unwrap();
        assert_ne!(other.0.pid(), proven.0.pid());
        // Check the peer independently of the inode guard: away from the
        // selected pathname, the second listener has the same UID and a live PID.
        assert_eq!(
            proven.0.validate_socket(&other.connect().unwrap()),
            Err(NoSupportedSession)
        );
        fs::remove_file(&selected).unwrap();
        fs::hard_link(socket(&second), &selected).unwrap();
        assert!(matches!(
            Connection::open_proven(&proven),
            Err(Error::SessionUnproven)
        ));
        assert!(matches!(
            closed.reopen_proven(),
            Err(Error::SessionUnproven)
        ));
        assert!(matches!(
            desktop.button_recorder(),
            Err(Error::SessionUnproven)
        ));
    }
}
