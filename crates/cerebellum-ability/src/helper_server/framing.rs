use std::{
    io::{self, ErrorKind},
    time::{Duration, Instant},
};

use super::{Clock, Reply, Request};

// Every bound id may occupy six bytes of JSON per input byte (control
// characters). Leave room for the rest of the call and its cursor as well.
pub const REQUEST_MAX: usize = 8 * 1024 * 1024;
pub const REPLY_MAX: usize = 4 * 1024 * 1024;
pub const IDLE_LIMIT: Duration = Duration::from_secs(30);
pub(super) const IDLE_BACKSTOP: Duration = IDLE_LIMIT.saturating_mul(2);

pub trait Transport {
    /// Read at most `bytes.len()` bytes by the given deadline. Zero means EOF;
    /// a deadline with no data returns `TimedOut` or `WouldBlock`.
    fn read(&mut self, bytes: &mut [u8], deadline: Instant) -> io::Result<usize>;

    /// Deliver all the supplied bytes, or return an error.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
}

pub(super) fn write_reply(transport: &mut impl Transport, reply: &Reply) -> io::Result<()> {
    let body = serde_json::to_vec(reply)?;
    if body.len() > REPLY_MAX {
        return Err(ErrorKind::InvalidData.into());
    }
    transport.write_all(&(body.len() as u32).to_be_bytes())?;
    transport.write_all(&body)
}

pub(super) fn read_request(
    transport: &mut impl Transport,
    clock: &impl Clock,
    deadline: Option<Instant>,
    _changes: bool,
) -> io::Result<Incoming> {
    let mut header = [0; 4];
    read_exact(transport, clock, &mut header, deadline)?;
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > REQUEST_MAX {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut body = vec![0; len];
    read_exact(transport, clock, &mut body, deadline)?;
    decode_request(&body, _changes)
}

pub(super) enum Incoming {
    Read(Request),
    #[cfg(any(organizer_changes_reviewed, test))]
    Change(super::pim_changes::PimChangeRequest),
}

pub(super) fn decode_request(body: &[u8], _changes: bool) -> io::Result<Incoming> {
    let read = serde_json::from_slice(body).map(Incoming::Read);
    #[cfg(any(organizer_changes_reviewed, test))]
    if _changes && read.is_err() {
        if let Ok(request) = super::pim_changes::PimChangeRequest::from_frame(body) {
            return Ok(Incoming::Change(request));
        }
    }
    read.map_err(io::Error::other)
}

fn read_exact(
    transport: &mut impl Transport,
    clock: &impl Clock,
    mut bytes: &mut [u8],
    deadline: Option<Instant>,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let now = clock.now();
        // A pending consent is not idle. Renew its read window without losing
        // the bytes already read, but never renew an ordinary frame's deadline.
        let until = deadline.unwrap_or(now + IDLE_BACKSTOP);
        if now >= until {
            return Err(ErrorKind::TimedOut.into());
        }
        match transport.read(bytes, until) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(count) => bytes = &mut bytes[count..],
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) if deadline.is_none() && is_timeout(&error) => continue,
            Err(error) => return Err(error),
        }
    }
    if deadline.is_some_and(|until| clock.now() >= until) {
        return Err(ErrorKind::TimedOut.into());
    }
    Ok(())
}

pub(super) fn discard_input(transport: &mut impl Transport, clock: &impl Clock) -> io::Result<()> {
    // On macOS, a socket read that races the peer's write shutdown can time
    // out even though the next read sees EOF. Recheck only during refusal
    // cleanup, without renewing the deadline or decoding the discarded bytes.
    const EOF_RECHECK: Duration = Duration::from_secs(1);
    let mut now = clock.now();
    let deadline = now + IDLE_BACKSTOP;
    let mut bytes = [0; 4096];
    while now < deadline {
        let until = deadline.min(now + EOF_RECHECK);
        let read = transport.read(&mut bytes, until);
        now = clock.now();
        match read {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            // An immediate WouldBlock on a disconnected socket must not spin.
            Err(error) if is_timeout(&error) && now >= until => continue,
            Err(error) if is_timeout(&error) => break,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn is_timeout(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock)
}
