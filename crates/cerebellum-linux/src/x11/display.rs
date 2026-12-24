//! Open an X11 display named by an environment, without a selected session.

use std::io;
use std::path::Path;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};
use x11rb::reexports::x11rb_protocol::connect::Connect;
use x11rb::reexports::x11rb_protocol::parse_display::{parse_display, ConnectAddress};
use x11rb::rust_connection::DefaultStream;

use super::{auth_cookie, MIT_COOKIE};

/// Connect to `display` with the cookie `authority` holds for it, complete the
/// X11 connection set-up and disconnect.
///
/// An error means this account can't open the display. A plain connection
/// wouldn't show that: every account may connect to the socket in
/// `/tmp/.X11-unix`, and the server refuses only in its set-up reply. The caller
/// bounds the wait, because a server may accept and then stay silent.
pub async fn open_display(display: &str, authority: Option<&Path>) -> io::Result<()> {
    let parsed = parse_display(Some(display)).map_err(io::Error::other)?;
    // The library adds the display number to TCP port 6000 without a check.
    if parsed.display.checked_add(6000).is_none() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut failure = io::Error::from(io::ErrorKind::InvalidInput);
    for address in parsed.connect_instruction() {
        // Like an X11 client, take the first address that connects. Its answer
        // counts, whatever another address would say.
        let (stream, (family, host)) = match connect(&address).await {
            Ok(connected) => connected,
            Err(error) => {
                failure = error;
                continue;
            }
        };
        let cookie = authority
            .and_then(|path| auth_cookie(path, family, &host, parsed.display).ok())
            .flatten();
        return set_up(stream, cookie, parsed.screen.into()).await;
    }
    Err(failure)
}

trait Wire: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Wire for T {}

type Connected = (
    Box<dyn Wire>,
    (x11rb::reexports::x11rb_protocol::xauth::Family, Vec<u8>),
);

/// The stream, and its peer as an authority file names it. x11rb tells the peer
/// only while it wraps a stream, so it gets a duplicate that is dropped again.
async fn connect(address: &ConnectAddress<'_>) -> io::Result<Connected> {
    match address {
        ConnectAddress::Socket(path) => {
            let stream = UnixStream::connect(path).await?.into_std()?;
            let (_, peer) = DefaultStream::from_unix_stream(stream.try_clone()?)?;
            Ok((Box::new(UnixStream::from_std(stream)?), peer))
        }
        ConnectAddress::Hostname(host, port) => {
            let stream = TcpStream::connect((*host, *port)).await?.into_std()?;
            let (_, peer) = DefaultStream::from_tcp_stream(stream.try_clone()?)?;
            Ok((Box::new(TcpStream::from_std(stream)?), peer))
        }
        _ => Err(io::ErrorKind::Unsupported.into()),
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

        let number = 20_000 + std::process::id() % 30_000;
        let socket = Path::new(super::super::server::SOCKET_DIRECTORY).join(format!("X{number}"));
        let _ = std::fs::DirBuilder::new()
            .mode(0o1777)
            .create(socket.parent().unwrap());
        let _ = std::fs::remove_file(&socket);
        let local = UnixListener::bind(&socket).unwrap();
        let (tcp, forwarded) = tcp_display().await;
        for (authority, opens) in [(None, false), (Some(&other), false), (Some(&ours), true)] {
            let authority = authority.map(PathBuf::as_path);
            let display = format!(":{number}");
            let (opened, ()) = tokio::join!(open_display(&display, authority), async {
                serve(local.accept().await.unwrap().0).await;
            });
            assert_eq!(opened.is_ok(), opens, "{authority:?}: {opened:?}");
            let (opened, ()) = tokio::join!(open_display(&forwarded, authority), async {
                serve(tcp.accept().await.unwrap().0).await;
            });
            assert_eq!(opened.is_ok(), opens, "{authority:?}: {opened:?}");
        }
        std::fs::remove_file(&socket).unwrap();
    }

    #[tokio::test]
    async fn a_display_without_a_server_or_a_usable_name_does_not_open() {
        let (listener, stale) = tcp_display().await;
        drop(listener);
        for display in [stale.as_str(), "", ":", "nonsense", ":59536", ":0.x"] {
            assert!(open_display(display, None).await.is_err(), "{display}");
        }
    }

    #[tokio::test]
    async fn a_silent_server_leaves_the_wait_to_the_callers_limit() {
        let (listener, display) = tcp_display().await;
        let limit = Duration::from_millis(50);
        let waited = tokio::time::timeout(limit, open_display(&display, None)).await;
        assert!(waited.is_err(), "{waited:?}");
        drop(listener);
    }
}
