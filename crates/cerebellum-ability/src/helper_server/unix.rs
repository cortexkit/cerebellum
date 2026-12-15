use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    time::Instant,
};

use super::Transport;

/// Blocking channel for the helper's inherited socket on fd 3. The caller
/// adopts the descriptor and supplies an owned stream.
pub struct UnixTransport(UnixStream);

impl UnixTransport {
    pub fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_nonblocking(false)?;
        Ok(Self(stream))
    }

    pub fn stream(&self) -> &UnixStream {
        &self.0
    }
}

impl Transport for UnixTransport {
    fn read(&mut self, bytes: &mut [u8], deadline: Instant) -> io::Result<usize> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match self.0.set_read_timeout(Some(remaining)) {
            Ok(()) => self.0.read(bytes),
            // macOS refuses socket options with EINVAL once the peer has
            // disconnected. A non-blocking read still reports what is left:
            // buffered bytes, end of stream, or nothing (`WouldBlock`), so
            // the read stays bounded without a timeout.
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                self.0.set_nonblocking(true)?;
                let read = self.0.read(bytes);
                self.0.set_nonblocking(false)?;
                read
            }
            Err(error) => Err(error),
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.write_all(bytes)
    }
}
