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
        self.0.set_read_timeout(Some(remaining))?;
        self.0.read(bytes)
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.write_all(bytes)
    }
}
