//! Open an X11 display named by an environment, without a selected session.

use std::io;
use std::path::Path;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};
use x11rb::reexports::x11rb_protocol::connect::Connect;
use x11rb::reexports::x11rb_protocol::parse_display::parse_display;
use x11rb::rust_connection::DefaultStream;

use super::server::SOCKET_DIRECTORY;
use super::{auth_cookie, MIT_COOKIE};
use crate::bridge::PeerCredentials;
use crate::session::connect_peer;

trait Wire: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Wire for T {}

/// Connect to `display` with the cookie `authority` holds for it, complete the
/// X11 connection set-up and disconnect.
///
/// An error means this account can't open the display. A plain connection
/// wouldn't show that: every account may connect to the socket in
/// `/tmp/.X11-unix`, and the server refuses only in its set-up reply. The caller
/// bounds the wait, because a server may accept and then stay silent.
///
/// `admit` sees who listens on a local socket, before the cookie is sent. A TCP
/// port doesn't tell who listens, so a display with a host name is refused
/// unless `tcp` is set.
pub async fn open_display(
    display: &str,
    authority: Option<&Path>,
    tcp: bool,
    admit: &(dyn Fn(&PeerCredentials) -> bool + Sync),
) -> io::Result<()> {
    let parsed = parse_display(Some(display)).map_err(io::Error::other)?;
    // An authority file lists each cookie under the family and host of its
    // server. x11rb tells these two only while it wraps a stream, so it gets a
    // duplicate that is dropped again.
    let (stream, (family, host)): (Box<dyn Wire>, _) = if parsed.host.starts_with('/') {
        // Some X libraries take this as the path of the socket, others don't.
        return Err(io::ErrorKind::InvalidInput.into());
    } else if parsed.host.is_empty() || parsed.protocol.as_deref() == Some("unix") {
        let stream = connect_local(parsed.display, admit).await?.into_std()?;
        let (_, peer) = DefaultStream::from_unix_stream(stream.try_clone()?)?;
        (Box::new(UnixStream::from_std(stream)?), peer)
    } else if tcp {
        let port = parsed.display.checked_add(6000);
        let port = port.ok_or(io::ErrorKind::InvalidInput)?;
        let stream = TcpStream::connect((parsed.host.as_str(), port)).await?;
        let stream = stream.into_std()?;
        let (_, peer) = DefaultStream::from_tcp_stream(stream.try_clone()?)?;
        (Box::new(TcpStream::from_std(stream)?), peer)
    } else {
        return Err(io::ErrorKind::PermissionDenied.into());
    };
    let cookie = match authority.map(Path::to_owned) {
        // A home directory that hangs must not hold up the caller's limit.
        Some(path) => {
            tokio::task::spawn_blocking(move || auth_cookie(&path, family, &host, parsed.display))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
        }
        None => None,
    };
    set_up(stream, cookie, parsed.screen.into()).await
}

/// Connect to the socket a browser would use for this display number. Its X
/// library tries the abstract name first, then the file. It would even go on to
/// TCP port 6000 and up, where anyone may listen, but only without a socket, and
/// then there is no display here.
async fn connect_local(
    number: u16,
    admit: &(dyn Fn(&PeerCredentials) -> bool + Sync),
) -> io::Result<UnixStream> {
    let file = format!("{SOCKET_DIRECTORY}/X{number}");
    match connect_peer(Path::new(&format!("\0{file}")), admit).await {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            connect_peer(Path::new(&file), admit).await
        }
        result => result,
    }
}

async fn set_up(
    mut stream: Box<dyn Wire>,
    cookie: Option<Vec<u8>>,
    screen: usize,
) -> io::Result<()> {
    let name = cookie
        .as_ref()
        .map_or_else(Vec::new, |_| MIT_COOKIE.to_vec());
    let (mut reply, request) = Connect::with_authorization(name, cookie.unwrap_or_default());
    stream.write_all(&request).await?;
    loop {
        match stream.read(reply.buffer()).await? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            read if reply.advance(read) => break,
            _ => {}
        }
    }
    let setup = reply.into_setup().map_err(io::Error::other)?;
    if screen < setup.roots.len() {
        Ok(())
    } else {
        Err(io::ErrorKind::NotFound.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::net::{TcpListener, UnixListener};

    const COOKIE: [u8; 16] = *b"0123456789abcdef";

    /// The smallest set-up reply that accepts a client and names one screen.
    fn accepted() -> Vec<u8> {
        let mut reply = vec![0_u8; 80];
        reply[0] = 1;
        reply[2] = 11;
        reply[6..8].copy_from_slice(&18_u16.to_ne_bytes());
        reply[28] = 1;
        reply
    }

    fn refused() -> Vec<u8> {
        let mut reply = vec![0, 4, 11, 0, 0, 0, 0, 0];
        reply[6..8].copy_from_slice(&1_u16.to_ne_bytes());
        reply.extend(b"nope");
        reply
    }

    /// Answer one client as an X server does that admits only `COOKIE`.
    async fn serve(mut client: impl AsyncRead + AsyncWrite + Unpin) {
        let mut request = vec![0; 1024];
        let read = client.read(&mut request).await.unwrap();
        let admitted = request[..read].windows(16).any(|part| part == COOKIE);
        let reply = if admitted { accepted() } else { refused() };
        client.write_all(&reply).await.unwrap();
    }

    /// A TCP listener and the display name that leads to it.
    async fn tcp_display() -> (TcpListener, String) {
        loop {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            if let Some(number) = port.checked_sub(6000) {
                return (listener, format!("127.0.0.1:{number}.0"));
            }
        }
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(case: &str) -> Self {
            let path = PathBuf::from(format!("/tmp/ck-display-{case}-{}", std::process::id()));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .unwrap();
            Self(path)
        }

        /// An authority file with `cookie` for every display.
        fn authority(&self, name: &str, cookie: &[u8; 16]) -> PathBuf {
            let mut entry = u16::MAX.to_be_bytes().to_vec();
            for field in [&b""[..], b"", MIT_COOKIE, cookie] {
                entry.extend((field.len() as u16).to_be_bytes());
                entry.extend(field);
            }
            let path = self.0.join(name);
            std::fs::write(&path, entry).unwrap();
            path
        }
    }

    /// The listeners here never answer, so a display that was connected to by
    /// mistake would wait forever.
    async fn refused_at_once<T>(opening: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), opening)
            .await
            .expect("a server that must not be asked was asked")
    }

    /// A display number of this test alone, with its socket file.
    struct LocalDisplay {
        name: String,
        file: PathBuf,
    }

    impl LocalDisplay {
        fn new(case: u32) -> Self {
            let number = 20_000 + 4 * (std::process::id() % 7_000) + case;
            let _ = std::fs::DirBuilder::new()
                .mode(0o1777)
                .create(SOCKET_DIRECTORY);
            let file = Path::new(SOCKET_DIRECTORY).join(format!("X{number}"));
            let _ = std::fs::remove_file(&file);
            let name = format!(":{number}");
            Self { name, file }
        }
    }

    impl Drop for LocalDisplay {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.file);
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A display of another account accepts the connection and refuses the
    /// set-up. Only the right cookie opens it, by socket and by host name.
    #[tokio::test]
    async fn only_an_accepted_set_up_opens_a_display() {
        let scratch = Scratch::new("setup");
        let ours = scratch.authority("ours", &COOKIE);
        let other = scratch.authority("other", b"fedcba9876543210");

        let display = LocalDisplay::new(1);
        let local = UnixListener::bind(&display.file).unwrap();
        let (tcp, forwarded) = tcp_display().await;
        for (authority, opens) in [(None, false), (Some(&other), false), (Some(&ours), true)] {
            let authority = authority.map(PathBuf::as_path);
            let (opened, ()) = tokio::join!(
                open_display(&display.name, authority, true, &|_| true),
                async {
                    serve(local.accept().await.unwrap().0).await;
                }
            );
            assert_eq!(opened.is_ok(), opens, "{authority:?}: {opened:?}");
            let (opened, ()) = tokio::join!(
                open_display(&forwarded, authority, true, &|_| true),
                async {
                    serve(tcp.accept().await.unwrap().0).await;
                }
            );
            assert_eq!(opened.is_ok(), opens, "{authority:?}: {opened:?}");
        }
    }

    #[tokio::test]
    async fn a_display_without_a_server_or_a_usable_name_does_not_open() {
        let (listener, stale) = tcp_display().await;
        drop(listener);
        for display in [stale.as_str(), "", ":", "nonsense", ":59536", ":0.x"] {
            assert!(
                open_display(display, None, true, &|_| true).await.is_err(),
                "{display}"
            );
        }
    }

    #[tokio::test]
    async fn a_silent_server_leaves_the_wait_to_the_callers_limit() {
        let (listener, display) = tcp_display().await;
        let limit = Duration::from_millis(50);
        let waited =
            tokio::time::timeout(limit, open_display(&display, None, true, &|_| true)).await;
        assert!(waited.is_err(), "{waited:?}");
        drop(listener);
    }

    /// Another account can answer in place of a server that has ended. It must
    /// not get the cookie either, so the refusal comes before anything is sent.
    #[tokio::test]
    async fn a_listener_of_another_account_is_refused_before_anything_is_sent() {
        let scratch = Scratch::new("stranger");
        let ours = scratch.authority("ours", &COOKIE);
        let display = LocalDisplay::new(2);
        let listener = UnixListener::bind(&display.file).unwrap();
        let opened = open_display(&display.name, Some(&ours), true, &|_| false);
        let (opened, sent) = tokio::join!(opened, async {
            let mut sent = [0; 64];
            let (mut client, _) = listener.accept().await.unwrap();
            let read = client.read(&mut sent).await.unwrap();
            sent[..read].to_vec()
        });
        assert_eq!(opened.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(sent.is_empty(), "{sent:?}");
    }

    /// The browser's X library takes the abstract name first, so a stranger
    /// there counts although the socket file belongs to this account.
    #[tokio::test]
    async fn a_stranger_on_the_abstract_name_refuses_the_display() {
        let display = LocalDisplay::new(3);
        let abstract_name = format!("\0{}", display.file.display());
        let _stranger = UnixListener::bind(abstract_name).unwrap();
        let own = UnixListener::bind(&display.file).unwrap();
        let seen = std::sync::atomic::AtomicUsize::new(0);
        let only_the_second =
            |_: &PeerCredentials| seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0;
        let opened =
            refused_at_once(open_display(&display.name, None, true, &only_the_second)).await;
        assert_eq!(opened.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        let file = tokio::time::timeout(Duration::from_millis(50), own.accept()).await;
        assert!(file.is_err(), "the socket file was tried");
    }

    #[tokio::test]
    async fn tcp_is_used_only_for_a_host_name_and_only_when_allowed() {
        let (listener, forwarded) = tcp_display().await;
        let number = listener.local_addr().unwrap().port() - 6000;
        for (display, tcp) in [(format!(":{number}"), true), (forwarded.clone(), false)] {
            let opened = refused_at_once(open_display(&display, None, tcp, &|_| true)).await;
            assert!(opened.is_err(), "{display}");
        }
        let (_, ()) = tokio::join!(open_display(&forwarded, None, true, &|_| true), async {
            serve(listener.accept().await.unwrap().0).await;
        });
        let more = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
        assert!(more.is_err(), "another connection reached the TCP port");
    }
}
