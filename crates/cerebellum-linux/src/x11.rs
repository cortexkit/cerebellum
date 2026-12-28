//! Raw readings and scoped resource requests for a local X11 connection.
//!
//! The caller owns window selection, pixel attribution, freshness, and the
//! acquisition fence. This module never falls back to reading the root image.

use std::cell::RefCell;
use std::fs::OpenOptions;
use std::io::{self, IoSlice, Read};
use std::marker::PhantomData;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::errors::{ConnectionError, ReplyError, ReplyOrIdError};
use x11rb::protocol::composite::{self, ConnectionExt as _};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::res::{self, ConnectionExt as _};
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::sync::{self, ConnectionExt as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::{ErrorKind, Event};
use x11rb::reexports::x11rb_protocol::xauth::Family;
use x11rb::rust_connection::{DefaultStream, PollMode, RustConnection, Stream};
use x11rb::utils::RawFdContainer;
use x11rb::x11_utils::Serialize as _;

const MAX_PROPERTY_WINDOWS: u32 = 4096;
const MAX_CAPTURE_PIXELS: u32 = 16 * 1024 * 1024;
/// The I/O limit of one X11 exchange, and the setup allowance an owed
/// pointer release gets before its up goes out.
pub const IO_LIMIT: Duration = Duration::from_millis(75);
// x11rb assigns a sequence number before polling for writes. Once a read
// request starts, give its bytes a short chance to finish without shifting
// the reply deadline. An unfinished write can corrupt sequence or framing.
const READ_REQUEST_WRITE_GRACE: Duration = Duration::from_millis(8);
const OPERATION_LIMIT: Duration = Duration::from_secs(1);
const MIT_COOKIE: &[u8] = b"MIT-MAGIC-COOKIE-1";

mod button;
pub(crate) mod display;
mod keyboard;
mod record;
pub(crate) mod server;
#[cfg(feature = "desk-probe")]
mod write_trace;
pub use button::{PointerRelease, PreparedPointerPress, ReleaseWindow, ServerGrab};
pub use display::open_display;
pub use keyboard::{KeyboardGrab, KeyboardGrabMods};
pub use record::{
    AllowKind, AllowRequest, ButtonCapture, ButtonDelivery, ButtonRecorder, Recorded,
};
pub use server::ProvenX11Server;

#[cfg(feature = "x11-test-support")]
pub mod fixture;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Connection,
    SessionUnproven,
    WindowGone,
    Unreadable,
}

/// Why a key post wrote nothing to the X server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotSent<E> {
    /// The caller's last check refused the post.
    Refused(E),
    /// The I/O deadline had passed before the request was written.
    Deadline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputDrainError {
    /// The input observer's read-only sync expired before draining any events.
    SyncDeadline,
    Wire(Error),
}

// Measure issuance and the reply together unless the caller pipelines requests.
#[cfg(feature = "desk-probe")]
macro_rules! wire_step {
    ($function:expr, $request:expr, $read:expr) => {
        crate::desk_trace::Step::start($function, $request).run(|| Ok::<_, Error>($read))?
    };
}

#[cfg(not(feature = "desk-probe"))]
macro_rules! wire_step {
    ($function:expr, $request:expr, $read:expr) => {
        $read
    };
}

#[cfg(feature = "desk-probe")]
mod desk_probe;

impl From<x11rb::errors::ConnectionError> for Error {
    fn from(_: x11rb::errors::ConnectionError) -> Self {
        Self::Connection
    }
}

impl From<ReplyError> for Error {
    fn from(error: ReplyError) -> Self {
        match error {
            ReplyError::X11Error(e) if e.error_kind == ErrorKind::Window => Self::WindowGone,
            ReplyError::X11Error(_) => Self::Unreadable,
            ReplyError::ConnectionError(_) => Self::Connection,
        }
    }
}

impl From<ReplyOrIdError> for Error {
    fn from(error: ReplyOrIdError) -> Self {
        match error {
            ReplyOrIdError::ConnectionError(_) => Self::Connection,
            _ => Self::Unreadable,
        }
    }
}

fn checked_grab_probe(
    grab: impl FnOnce() -> Result<(), Error>,
    ungrab: impl FnOnce() -> Result<(), Error>,
    disconnect: impl FnOnce(),
) -> Result<(), Error> {
    // A failed reply can follow an installed grab. Check the matching ungrab
    // even on error; closing the connection releases anything still held.
    let result = grab();
    ungrab().inspect_err(|_| disconnect())?;
    result
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IoLimit {
    Deadline(Instant),
    Tight,
    ReadCleanup(Instant),
    FinishWrite(Instant),
    PointerRelease(*const BoundedStream),
    DrainReleaseWrite,
}

thread_local! {
    // One synchronous operation can touch more than one X connection (for
    // example, a fronted image read uses separate seat and picture sockets).
    static IO_LIMITS: RefCell<Vec<IoLimit>> = const { RefCell::new(Vec::new()) };
}

/// Share one deadline across the X requests of a synchronous operation.
pub fn operation_scope() -> IoScope {
    bracket_scope(operation_deadline())
}

/// Copy the current bound when handing an X11 operation to another thread.
pub fn operation_deadline() -> Instant {
    current_deadline().unwrap_or_else(|| Instant::now() + OPERATION_LIMIT)
}

/// The current absolute X11 deadline, if one is active on this thread.
pub fn current_deadline() -> Option<Instant> {
    io_limits().0
}

/// Bound X requests by the time remaining before the existing deadline.
pub fn bracket_scope(deadline: Instant) -> IoScope {
    IoScope::enter(IoLimit::Deadline(deadline))
}

/// Allow started read requests to complete their writes by the cleanup bound.
/// This grants no extra time to accept a reply or to send synthetic input.
pub fn read_cleanup_scope(cleanup_deadline: Instant) -> IoScope {
    IoScope::enter(IoLimit::ReadCleanup(cleanup_deadline))
}

/// Keep X I/O at the short limit even when nested in a longer operation.
pub fn tight_scope() -> IoScope {
    IoScope::enter(IoLimit::Tight)
}

/// Keeps the X11 I/O limit in effect on the current thread until dropped.
#[must_use]
pub struct IoScope {
    limit: IoLimit,
    thread_bound: PhantomData<Rc<()>>,
}

impl IoScope {
    fn enter(limit: IoLimit) -> Self {
        IO_LIMITS.with_borrow_mut(|active| active.push(limit));
        Self {
            limit,
            thread_bound: PhantomData,
        }
    }
}

impl Drop for IoScope {
    fn drop(&mut self) {
        IO_LIMITS.with_borrow_mut(|active| {
            if let Some(index) = active.iter().rposition(|limit| *limit == self.limit) {
                active.remove(index);
            }
        });
    }
}

fn active_io_limits(active: &[IoLimit]) -> &[IoLimit] {
    // An owed up has its own bounds. No enclosing scope can change them
    // or make it inherit an expired posting deadline.
    match active
        .iter()
        .rposition(|scope| matches!(scope, IoLimit::PointerRelease(_)))
    {
        Some(release) => &active[release + 1..],
        None => active,
    }
}

fn io_limits() -> (Option<Instant>, bool) {
    IO_LIMITS.with_borrow(|active| {
        let active = active_io_limits(active);
        let deadline = active
            .iter()
            .filter_map(|scope| match scope {
                IoLimit::Deadline(deadline) => Some(*deadline),
                _ => None,
            })
            .min();
        (deadline, active.contains(&IoLimit::Tight))
    })
}

fn finish_write_deadline() -> Option<Instant> {
    IO_LIMITS.with_borrow(|active| {
        active_io_limits(active)
            .iter()
            .filter_map(|scope| match scope {
                IoLimit::FinishWrite(end) => Some(*end),
                _ => None,
            })
            .min()
    })
}

fn pointer_release_active() -> bool {
    pointer_release_wire().is_some()
}

fn pointer_release_wire() -> Option<*const BoundedStream> {
    IO_LIMITS.with_borrow(|active| {
        active.iter().rev().find_map(|scope| match scope {
            IoLimit::PointerRelease(wire) => Some(*wire),
            _ => None,
        })
    })
}

fn poll_deadline(
    mode: PollMode,
    started: Instant,
    grabbed: bool,
    stream: *const BoundedStream,
) -> Instant {
    let (deadline, tight) = io_limits();
    let finish = mode.writable().then(finish_write_deadline).flatten();
    if let Some(end) = finish.filter(|_| pointer_release_wire() == Some(stream)) {
        // Closing the wire would leave the button held. Let the owed release
        // finish writes up to its hard bound rather than cut the grab short.
        return end;
    }
    let deadline = finish.or(deadline);
    let tight_end = started + IO_LIMIT;
    match deadline {
        Some(end) if tight || grabbed => end.min(tight_end),
        Some(end) => end,
        None => tight_end,
    }
}

// GrabServer belongs to the wire, so callers on another thread must not
// lengthen its I/O limit while the grab is armed.
struct GrabScope<'a>(&'a AtomicUsize, usize);

const KEYBOARD_GRAB: usize = 1 << (usize::BITS - 1);

impl Drop for GrabScope<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::AcqRel);
    }
}

struct BoundedStream(DefaultStream, AtomicUsize, AtomicBool);

impl From<DefaultStream> for BoundedStream {
    fn from(stream: DefaultStream) -> Self {
        Self(stream, AtomicUsize::new(0), AtomicBool::new(false))
    }
}

#[derive(Debug)]
struct ReadReplyTimeout;

impl std::fmt::Display for ReadReplyTimeout {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("timed out waiting for an X reply")
    }
}

impl std::error::Error for ReadReplyTimeout {}

fn read_reply_timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, ReadReplyTimeout)
}

fn read_reply_timed_out(error: &ReplyError) -> bool {
    matches!(error,
        ReplyError::ConnectionError(x11rb::errors::ConnectionError::IoError(io_error))
            if io_error.get_ref().is_some_and(|cause| cause.is::<ReadReplyTimeout>())
    )
}

fn check_deadline() -> io::Result<()> {
    check_deadline_at(current_deadline())
}

fn check_deadline_at(deadline: Option<Instant>) -> io::Result<()> {
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

fn check_request_deadline() -> Result<(), Error> {
    // x11rb allocates a sequence number before polling for writes. Refuse an
    // already-expired input request before it can consume that number.
    check_deadline().map_err(|_| Error::Connection)
}

impl BoundedStream {
    fn check_release_writer(&self) -> io::Result<()> {
        if pointer_release_wire().is_some_and(|wire| !std::ptr::eq(wire, self)) {
            // x11rb may have allocated a sequence for the refused request.
            // Do not write it or let the foreign wire reuse that history.
            self.shut_down();
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn check_write_deadline(&self) -> io::Result<()> {
        self.check_release_writer()?;
        match finish_write_deadline() {
            Some(end) => check_deadline_at(Some(end))
                .inspect_err(|error| self.shut_down_on_io_failure(error)),
            None => check_deadline(),
        }
    }

    fn wait_ready(&self, mode: PollMode) -> io::Result<()> {
        let started = Instant::now();
        let deadline = poll_deadline(mode, started, self.1.load(Ordering::Acquire) != 0, self);
        let mut fd = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: (if mode.readable() { libc::POLLIN } else { 0 })
                | (if mode.writable() { libc::POLLOUT } else { 0 }),
            revents: 0,
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                #[cfg(feature = "desk-probe")]
                note_poll_failure(started, mode, io::ErrorKind::TimedOut);
                return Err(io::ErrorKind::TimedOut.into());
            }
            // Millisecond rounding can turn a positive remaining budget into
            // a nonblocking poll and report a timeout before the deadline.
            let timeout = libc::timespec {
                tv_sec: left.as_secs().min(libc::time_t::MAX as u64) as libc::time_t,
                tv_nsec: left.subsec_nanos() as _,
            };
            // SAFETY: `fd` and `timeout` are live and initialized. The stream
            // owns the descriptor, and a null pointer leaves the signal mask alone.
            let n = unsafe { libc::ppoll(&mut fd, 1, &timeout, std::ptr::null()) };
            if n > 0 {
                return Ok(());
            }
            if n == 0 {
                #[cfg(feature = "desk-probe")]
                note_poll_failure(started, mode, io::ErrorKind::TimedOut);
                return Err(io::ErrorKind::TimedOut.into());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                #[cfg(feature = "desk-probe")]
                note_poll_failure(started, mode, error.kind());
                return Err(error);
            }
        }
    }

    fn shut_down(&self) {
        self.2.store(true, Ordering::Release);
        // SAFETY: this stream owns the live descriptor.
        unsafe { libc::shutdown(self.0.as_raw_fd(), libc::SHUT_RDWR) };
    }

    fn shut_down_on_io_failure(&self, error: &io::Error) {
        if !matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
        ) {
            // Callers can report a failed read without its wire error. Retire a
            // broken stream here so restore never relies on its lost history.
            self.shut_down();
        }
    }
}

impl Stream for BoundedStream {
    fn poll(&self, mode: PollMode) -> io::Result<()> {
        if mode.writable() {
            self.check_release_writer()?;
        }
        #[cfg(test)]
        let stalled = mode.writable() && button::tests::stall_expired_setup_write();
        #[cfg(not(test))]
        let stalled = false;
        let result = if stalled {
            Err(io::ErrorKind::TimedOut.into())
        } else {
            self.wait_ready(mode)
        };
        result.map_err(|error| {
            // A stalled reply does not damage the request stream. Let the
            // grab guard attempt a checked ungrab before closing the socket.
            if error.kind() == io::ErrorKind::TimedOut && !mode.writable() {
                return read_reply_timeout();
            }
            self.shut_down_on_io_failure(&error);
            error
        })
    }

    fn read(&self, buf: &mut [u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        // x11rb only enqueues the packets already read in this batch if its
        // nonblocking reader stops with WouldBlock. A blocking caller will
        // still get TimedOut from poll when it waits for an unread reply.
        // A nonblocking drain can make room for an admitted write. Only a
        // send or flush on the connection releasing the press can use the
        // write deadline for that drain.
        let draining = pointer_release_wire().is_some_and(|wire| std::ptr::eq(wire, self))
            && IO_LIMITS.with_borrow(|active| {
                active_io_limits(active).contains(&IoLimit::DrainReleaseWrite)
            });
        let deadline = draining
            .then(finish_write_deadline)
            .flatten()
            .or_else(current_deadline);
        check_deadline_at(deadline).map_err(|_| io::ErrorKind::WouldBlock)?;
        #[cfg(test)]
        if button::tests::drain_test_packet(buf) {
            return Ok(32);
        }
        let result = self.0.read(buf, fds);
        #[cfg(test)]
        if let Ok(n) = result {
            button::tests::watch_xid_lookup_reply(&buf[..n]);
        }
        match result {
            Ok(0) if !buf.is_empty() => self.shut_down(),
            Err(ref error) => self.shut_down_on_io_failure(error),
            _ => {}
        }
        result
    }

    fn write(&self, buf: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.check_write_deadline()?;
        #[cfg(test)]
        button::tests::test_release_write(buf.iter().copied())?;
        #[cfg(feature = "desk-probe")]
        let started = write_trace::start(self);
        let result = self
            .0
            .write(buf, fds)
            .inspect_err(|error| self.shut_down_on_io_failure(error));
        #[cfg(feature = "desk-probe")]
        write_trace::finish(started, &result);
        result
    }

    fn write_vectored(
        &self,
        buf: &[IoSlice<'_>],
        fds: &mut Vec<RawFdContainer>,
    ) -> io::Result<usize> {
        self.check_write_deadline()?;
        #[cfg(test)]
        button::tests::test_release_write(buf.iter().flat_map(|slice| slice.iter().copied()))?;
        #[cfg(feature = "desk-probe")]
        let started = write_trace::start(self);
        let result = self
            .0
            .write_vectored(buf, fds)
            .inspect_err(|error| self.shut_down_on_io_failure(error));
        #[cfg(feature = "desk-probe")]
        write_trace::finish(started, &result);
        result
    }
}

#[cfg(feature = "desk-probe")]
fn note_poll_failure(started: Instant, mode: PollMode, error: io::ErrorKind) {
    let direction = match (mode.readable(), mode.writable()) {
        (true, false) => "read readiness",
        (false, true) => "write readiness",
        _ => "read/write readiness",
    };
    crate::desk_trace::Step::at("BoundedStream::poll", direction, started)
        .result(Err::<(), _>(error))
        .ok();
}

fn auth_cookie(
    path: &Path,
    family: Family,
    host: &[u8],
    number: u16,
) -> io::Result<Option<Vec<u8>>> {
    const MAX_AUTHORITY: u64 = 1024 * 1024;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_AUTHORITY + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_AUTHORITY {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(find_cookie(&bytes, family, host, number))
}

fn find_cookie(mut bytes: &[u8], family: Family, host: &[u8], number: u16) -> Option<Vec<u8>> {
    fn word(bytes: &mut &[u8]) -> Option<u16> {
        let (prefix, remaining) = bytes.split_at_checked(2)?;
        *bytes = remaining;
        Some(u16::from_be_bytes([prefix[0], prefix[1]]))
    }
    fn field<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
        let len = word(bytes)?;
        let (prefix, remaining) = bytes.split_at_checked(usize::from(len))?;
        *bytes = remaining;
        Some(prefix)
    }
    let number = number.to_string();
    let mut wildcard = None;
    while !bytes.is_empty() {
        let entry_family = Family::from(word(&mut bytes)?);
        let entry_host = field(&mut bytes)?;
        let entry_display = field(&mut bytes)?;
        let protocol = field(&mut bytes)?;
        let secret = field(&mut bytes)?;
        if protocol != MIT_COOKIE
            || secret.len() != 16
            || !(entry_display.is_empty() || entry_display == number.as_bytes())
        {
            continue;
        }
        if entry_family == family && entry_host == host {
            return Some(secret.to_vec());
        }
        if entry_family == Family::WILD {
            wildcard.get_or_insert_with(|| secret.to_vec());
        }
    }
    wildcard
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
}

impl From<xproto::Rectangle> for Rect {
    fn from(r: xproto::Rectangle) -> Self {
        Self {
            x: r.x.into(),
            y: r.y.into(),
            width: r.width,
            height: r.height,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowFacts {
    pub input_output: bool,
    pub override_redirect: bool,
    pub viewable: bool,
    pub visual: u32,
    pub depth: u8,
    pub border: u16,
    pub rect: Rect,
}

pub struct Tree {
    pub root: u32,
    pub parent: u32,
    /// Bottom to top, the order returned by QueryTree.
    pub children: Vec<u32>,
}

#[derive(Clone, Copy)]
pub struct Facilities {
    pub composite: bool,
    pub damage: bool,
    pub resource: bool,
}

struct Atoms {
    clients: u32,
    client_list: u32,
    active: u32,
    restack: u32,
    compositor: u32,
}

pub struct Connection {
    wire: RustConnection<BoundedStream>,
    source: WireSource,
    screen: usize,
    atoms: Atoms,
    facilities: Facilities,
    shape: bool,
    probe_focus: std::sync::Mutex<Vec<(u64, xproto::NotifyMode)>>,
    /// Set while a grab probe, a pointer down or a pointer up uses
    /// this client's pointer routing; see `button::PointerRoute`.
    pointer_route: AtomicBool,
    #[cfg(feature = "x11-test-support")]
    read_count: std::sync::atomic::AtomicUsize,
    #[cfg(feature = "x11-test-support")]
    before_image_read: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(feature = "x11-test-support")]
    before_key_post: std::sync::Mutex<Option<fixture::keyboard::KeyPostHook>>,
    #[cfg(feature = "x11-test-support")]
    after_key_post: std::sync::Mutex<Option<fixture::keyboard::KeyPostHook>>,
    #[cfg(feature = "x11-test-support")]
    after_button_press: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(feature = "x11-test-support")]
    button_probe: std::sync::Mutex<fixture::button::Probe>,
}

enum WireSource {
    Proven(ProvenX11Server),
    #[cfg(test)]
    InMemoryFixture,
}

impl Connection {
    fn open_wire(
        server: &ProvenX11Server,
    ) -> Result<(RustConnection<BoundedStream>, usize), Error> {
        check_request_deadline()?;
        let (number, screen, authority) = server.setup();
        let stream = desk_step!(
            "Connection::open_wire",
            "connect and verify proven Unix socket peer",
            server.connect().map_err(|_| Error::SessionUnproven)
        )?;
        let (stream, (family, host)) = desk_step!(
            "Connection::open_wire",
            "prepare X socket stream",
            DefaultStream::from_unix_stream(stream)
        )
        .map_err(|_| Error::Connection)?;
        let cookie = authority.and_then(|path| {
            desk_step!(
                "Connection::open_wire",
                "read Xauthority",
                auth_cookie(path, family, &host, number)
            )
            .ok()
            .flatten()
        });
        let name = if cookie.is_some() {
            MIT_COOKIE.to_vec()
        } else {
            Vec::new()
        };
        let wire = desk_step!(
            "Connection::open_wire",
            "X11 setup/authentication",
            RustConnection::connect_to_stream_with_auth_info(
                BoundedStream::from(stream),
                screen,
                name,
                cookie.unwrap_or_default(),
            )
            .map_err(|_| Error::Connection)
        )?;
        #[cfg(test)]
        let wire = button::tests::shrink_initial_xid_range(wire)?;
        Ok((wire, screen))
    }

    /// Open a wire to the server and filesystem socket proven at session selection.
    pub fn open_proven(server: &ProvenX11Server) -> Result<Self, Error> {
        let _operation = operation_scope();
        let (wire, screen) = Self::open_wire(server)?;
        let atom = |name: &[u8]| -> Result<u32, Error> {
            Ok(wire.intern_atom(false, name)?.reply()?.atom)
        };
        let atoms = Atoms {
            clients: desk_step!(
                "Connection::open",
                "InternAtom _NET_CLIENT_LIST_STACKING",
                atom(b"_NET_CLIENT_LIST_STACKING")
            )?,
            client_list: atom(b"_NET_CLIENT_LIST")?,
            active: desk_step!(
                "Connection::open",
                "InternAtom _NET_ACTIVE_WINDOW",
                atom(b"_NET_ACTIVE_WINDOW")
            )?,
            restack: desk_step!(
                "Connection::open",
                "InternAtom _NET_RESTACK_WINDOW",
                atom(b"_NET_RESTACK_WINDOW")
            )?,
            compositor: desk_step!(
                "Connection::open",
                "InternAtom _NET_WM_CM_Sn",
                atom(format!("_NET_WM_CM_S{screen}").as_bytes())
            )?,
        };
        let has =
            |name| -> Result<bool, Error> { Ok(wire.query_extension(name)?.reply()?.present) };
        let facilities = Facilities {
            composite: desk_step!(
                "Connection::open",
                "QueryExtension COMPOSITE",
                has(composite::X11_EXTENSION_NAME.as_bytes())
            )? && {
                let request = desk_step!(
                    "Connection::open",
                    "send Composite QueryVersion",
                    wire.composite_query_version(0, 4)
                )?;
                desk_step!(
                    "Connection::open",
                    "reply Composite QueryVersion",
                    request.reply()
                )
                .is_ok_and(|v| (v.major_version, v.minor_version) >= (0, 2))
            },
            damage: desk_step!(
                "Connection::open",
                "QueryExtension DAMAGE",
                has(damage::X11_EXTENSION_NAME.as_bytes())
            )? && {
                let request = desk_step!(
                    "Connection::open",
                    "send Damage QueryVersion",
                    wire.damage_query_version(1, 1)
                )?;
                desk_step!(
                    "Connection::open",
                    "reply Damage QueryVersion",
                    request.reply()
                )
                .is_ok_and(|v| v.major_version == 1)
            },
            resource: desk_step!(
                "Connection::open",
                "QueryExtension X-Resource",
                has(res::X11_EXTENSION_NAME.as_bytes())
            )? && {
                let request = desk_step!(
                    "Connection::open",
                    "send XRes QueryVersion",
                    wire.res_query_version(1, 2)
                )?;
                desk_step!(
                    "Connection::open",
                    "reply XRes QueryVersion",
                    request.reply()
                )
                .is_ok_and(|v| (v.server_major, v.server_minor) >= (1, 2))
            },
        };
        let shape = desk_step!(
            "Connection::open",
            "QueryExtension SHAPE",
            has(shape::X11_EXTENSION_NAME.as_bytes())
        )?;
        Ok(Self {
            wire,
            source: WireSource::Proven(server.clone()),
            screen,
            atoms,
            facilities,
            shape,
            probe_focus: Default::default(),
            pointer_route: AtomicBool::new(false),
            #[cfg(feature = "x11-test-support")]
            read_count: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "x11-test-support")]
            before_image_read: std::sync::Mutex::new(None),
            #[cfg(feature = "x11-test-support")]
            before_key_post: std::sync::Mutex::new(None),
            #[cfg(feature = "x11-test-support")]
            after_key_post: std::sync::Mutex::new(None),
            #[cfg(feature = "x11-test-support")]
            after_button_press: std::sync::Mutex::new(None),
            #[cfg(feature = "x11-test-support")]
            button_probe: std::sync::Mutex::default(),
        })
    }

    /// Whether this connection has been retired after fatal I/O, or after an
    /// `UngrabServer` whose confirmation never arrived.
    pub fn is_disconnected(&self) -> bool {
        self.wire.stream().2.load(Ordering::Acquire)
    }

    /// Open another connection to the same proven X server, verifying its peer again.
    pub fn reopen_proven(&self) -> Result<Self, Error> {
        match &self.source {
            WireSource::Proven(server) => Self::open_proven(server),
            #[cfg(test)]
            WireSource::InMemoryFixture => Err(Error::SessionUnproven),
        }
    }

    fn grab_scope(&self) -> GrabScope<'_> {
        let grabs = &self.wire.stream().1;
        grabs.fetch_add(1, Ordering::AcqRel);
        GrabScope(grabs, 1)
    }

    fn disconnect(&self) {
        self.wire.stream().shut_down();
    }

    fn probe_grab(
        &self,
        grab: impl FnOnce() -> Result<(), Error>,
        ungrab: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        check_request_deadline()?;
        // Xorg routes this client's core XTEST pointer input through the
        // master of any core grab the client holds, keyboard grabs included
        // (PickPointer). Keep every grab probe apart from a pointer down or
        // up that relies on the client's ClientPointer instead.
        let _route = button::PointerRoute::try_enter(self).ok_or(Error::Unreadable)?;
        let _grab = self.grab_scope();
        checked_grab_probe(grab, ungrab, || self.disconnect())
    }

    pub fn check(&self) -> Result<(), Error> {
        self.sync_sequence().map(|_| ())
    }

    pub fn sync_sequence(&self) -> Result<u64, Error> {
        self.sync_sequence_raw().map_err(Error::from)
    }

    fn send_read<T>(
        &self,
        send: impl FnOnce() -> Result<T, ConnectionError>,
    ) -> Result<T, ConnectionError> {
        let cleanup_end = IO_LIMITS.with_borrow(|active| {
            active_io_limits(active)
                .iter()
                .filter_map(|scope| match scope {
                    IoLimit::ReadCleanup(end) => Some(*end),
                    _ => None,
                })
                .min()
        });
        let (Some(proof_end), Some(cleanup_end)) = (current_deadline(), cleanup_end) else {
            return send();
        };
        if Instant::now() >= proof_end {
            return Err(read_reply_timeout().into());
        }
        let _finish = IoScope::enter(IoLimit::FinishWrite(
            (proof_end + READ_REQUEST_WRITE_GRACE).min(cleanup_end),
        ));
        // A failed send or flush can leave an incomplete frame or a missing
        // sequence number. That wire is unsafe even before acquiring the grab.
        let request = send().inspect_err(|_| self.disconnect())?;
        // A cookie can be returned with bytes still buffered. Flush before
        // restoring the original deadline for waiting on its reply.
        self.wire.flush().inspect_err(|_| self.disconnect())?;
        if Instant::now() >= proof_end {
            return Err(read_reply_timeout().into());
        }
        Ok(request)
    }

    fn sync_sequence_raw(&self) -> Result<u64, ReplyError> {
        let request = desk_step!(
            "Connection::sync_sequence",
            "send GetInputFocus",
            self.send_read(|| self.wire.get_input_focus())
        )?;
        let sequence = request.sequence_number();
        desk_step!(
            "Connection::sync_sequence",
            "reply GetInputFocus",
            request.reply()
        )?;
        Ok(sequence)
    }

    /// Waits until the server has run its block handlers once, where extensions
    /// finish the drawing that they put off. Every event of that drawing has a
    /// lower sequence number than the one returned.
    ///
    /// Round trips don't prove this: while any client has a request waiting,
    /// the server goes on to the next request without its block handlers. An
    /// Await on the server's clock does, because the server looks at that clock
    /// only after them. The value is relative, so that the server takes the
    /// present time itself; a time that we had read before could be over when
    /// the Await arrives, and the server would answer it at once.
    ///
    /// `None` for a server without that clock: there nothing proves it.
    pub fn after_deferred_drawing(&self) -> Result<Option<u64>, Error> {
        let Some(clock) = self.server_clock()? else {
            return Ok(None);
        };
        let condition = sync::Waitcondition {
            trigger: sync::Trigger {
                counter: clock,
                wait_type: sync::VALUETYPE::RELATIVE,
                wait_value: sync::Int64 { hi: 0, lo: 1 },
                test_type: sync::TESTTYPE::POSITIVE_COMPARISON,
            },
            // A distance that the clock never has, so that no event comes with it.
            event_threshold: sync::Int64 {
                hi: i32::MAX,
                lo: u32::MAX,
            },
        };
        let waited = self.wire.sync_await_(&[condition])?;
        let after = waited.sequence_number() + 1;
        waited.check()?;
        Ok(Some(after))
    }

    /// The SYNC extension's counter of the server's time in milliseconds.
    fn server_clock(&self) -> Result<Option<sync::Counter>, Error> {
        if self
            .wire
            .extension_information(sync::X11_EXTENSION_NAME)?
            .is_none()
        {
            return Ok(None);
        }
        self.wire.sync_initialize(3, 1)?.reply()?;
        let counters = self.wire.sync_list_system_counters()?.reply()?.counters;
        Ok(counters
            .into_iter()
            .find(|counter| counter.name == b"SERVERTIME")
            .map(|counter| counter.counter))
    }

    pub fn root(&self) -> u32 {
        self.wire.setup().roots[self.screen].root
    }

    /// X protocol root screens, not the monitors attached to one root.
    pub fn root_screen_count(&self) -> usize {
        self.wire.setup().roots.len()
    }

    pub fn root_bounds(&self) -> Result<Rect, Error> {
        let g = self.wire.get_geometry(self.root())?.reply()?;
        Ok(Rect {
            x: 0,
            y: 0,
            width: g.width,
            height: g.height,
        })
    }

    pub fn facilities(&self) -> Facilities {
        self.facilities
    }

    pub fn xtest_available(&self) -> bool {
        desk_step!(
            "Connection::xtest_available",
            "send XTEST GetVersion",
            self.wire.xtest_get_version(2, 2)
        )
        .ok()
        .and_then(|request| {
            desk_step!(
                "Connection::xtest_available",
                "reply XTEST GetVersion",
                request.reply()
            )
            .ok()
        })
        .is_some_and(|v| (v.major_version, v.minor_version) >= (2, 2))
    }

    fn select_raw_input(&self) -> Result<(), Error> {
        let version = wire_step!(
            "Connection::select_raw_input",
            "XIQueryVersion",
            self.wire.xinput_xi_query_version(2, 1)?.reply()?
        );
        if (version.major_version, version.minor_version) < (2, 1) {
            return desk_step!(
                "Connection::select_raw_input",
                "validate XIQueryVersion",
                Err(Error::Unreadable)
            );
        }
        wire_step!(
            "Connection::select_raw_input",
            "XISelectEvents",
            self.wire
                .xinput_xi_select_events(
                    self.root(),
                    &[
                        xinput::EventMask {
                            deviceid: u16::from(xinput::Device::ALL_MASTER),
                            mask: vec![
                                xinput::XIEventMask::RAW_KEY_PRESS
                                    | xinput::XIEventMask::RAW_KEY_RELEASE
                                    | xinput::XIEventMask::RAW_BUTTON_PRESS
                                    | xinput::XIEventMask::RAW_BUTTON_RELEASE
                                    | xinput::XIEventMask::RAW_MOTION,
                            ],
                        },
                        xinput::EventMask {
                            deviceid: u16::from(xinput::Device::ALL),
                            mask: vec![xinput::XIEventMask::HIERARCHY],
                        },
                    ],
                )?
                .check()?
        );
        Ok(())
    }

    pub fn post_relative_marker(&self) -> Result<(), Error> {
        if pointer_release_active() {
            return Err(Error::Connection);
        }
        // XTEST FakeInput uses detail=1 for relative core pointer motion.
        self.wire
            .xtest_fake_input(xproto::MOTION_NOTIFY_EVENT, 1, 0, x11rb::NONE, 0, 0, 0)?
            .check()?;
        Ok(())
    }

    pub fn pointer_position(&self) -> Result<(i16, i16), Error> {
        Ok(self.root_pointer()?.0)
    }

    pub fn root_pointer(&self) -> Result<((i16, i16), u32), Error> {
        let reply = self
            .release_write(|| Ok(self.wire.query_pointer(self.root())?))?
            .reply()?;
        if !reply.same_screen || reply.root != self.root() {
            return Err(Error::Unreadable);
        }
        Ok(((reply.root_x, reply.root_y), reply.child))
    }

    /// Follow server hit testing through the window-manager frame and input-only children.
    pub fn window_at(&self, point: (i16, i16)) -> Result<u32, Error> {
        self.walk_hit_test(point, |_| {})
    }

    pub fn window_path_at(&self, point: (i16, i16)) -> Result<Vec<u32>, Error> {
        let mut path = Vec::new();
        self.walk_hit_test(point, |window| path.push(window))?;
        Ok(path)
    }

    fn walk_hit_test(&self, point: (i16, i16), mut visit: impl FnMut(u32)) -> Result<u32, Error> {
        let root = self.root();
        let mut window = root;
        for _ in 0..64 {
            visit(window);
            let reply = self
                .wire
                .translate_coordinates(root, window, point.0, point.1)?
                .reply()?;
            if !reply.same_screen || reply.child == window {
                return Err(Error::Unreadable);
            }
            if reply.child == x11rb::NONE {
                return Ok(window);
            }
            window = reply.child;
        }
        Err(Error::Unreadable)
    }

    pub fn probe_active_pointer(&self) -> Result<(), Error> {
        self.probe_grab(
            || {
                let reply = self
                    .wire
                    .grab_pointer(
                        false,
                        self.root(),
                        xproto::EventMask::NO_EVENT,
                        xproto::GrabMode::ASYNC,
                        xproto::GrabMode::ASYNC,
                        x11rb::NONE,
                        x11rb::NONE,
                        x11rb::CURRENT_TIME,
                    )?
                    .reply()?;
                (reply.status == xproto::GrabStatus::SUCCESS)
                    .then_some(())
                    .ok_or(Error::Unreadable)
            },
            || Ok(self.wire.ungrab_pointer(x11rb::CURRENT_TIME)?.check()?),
        )
    }

    pub fn post_pointer_motion(&self, point: (i16, i16)) -> Result<(), Error> {
        if pointer_release_active() {
            return Err(Error::Connection);
        }
        self.fake_pointer_motion(point)
    }

    fn fake_pointer_motion(&self, point: (i16, i16)) -> Result<(), Error> {
        self.wire
            .xtest_fake_input(
                xproto::MOTION_NOTIFY_EVENT,
                0,
                0,
                self.root(),
                point.0,
                point.1,
                0,
            )?
            .check()?;
        Ok(())
    }

    pub fn post_pointer_button(&self, button: u8, down: bool) -> Result<(), Error> {
        if pointer_release_active() {
            return Err(Error::Connection);
        }
        check_request_deadline()?;
        self.fake_pointer_button(button, down)
    }

    fn fake_pointer_button(&self, button: u8, down: bool) -> Result<(), Error> {
        #[cfg(feature = "x11-test-support")]
        if !down {
            let hook = self.button_probe.lock().unwrap().before_release.take();
            if let Some(hook) = hook {
                hook(self);
            }
        }
        #[cfg(feature = "x11-test-support")]
        let fault = (!down)
            .then(|| self.button_probe.lock().unwrap().release_fault.take())
            .flatten();
        #[cfg(feature = "x11-test-support")]
        if fault == Some(fixture::button::ReleaseFault::Withhold) {
            return Err(Error::Connection);
        }
        let kind = if down {
            xproto::BUTTON_PRESS_EVENT
        } else {
            xproto::BUTTON_RELEASE_EVENT
        };
        let request = self
            .wire
            .xtest_fake_input(kind, button, 0, x11rb::NONE, 0, 0, 0)?;
        {
            #[cfg(feature = "x11-test-support")]
            let _lost_reply = if fault == Some(fixture::button::ReleaseFault::LoseReply) {
                // Ensure the up is sent and the check has no new write to do.
                let fence = self.wire.get_input_focus()?;
                self.wire.flush()?;
                fence.discard_reply_and_errors();
                Some(bracket_scope(Instant::now()))
            } else {
                None
            };
            #[cfg(test)]
            let _expiry = button::tests::expire_down_check(self, down);
            request.check()?;
        }
        #[cfg(feature = "x11-test-support")]
        if down {
            let hook = self.after_button_press.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        Ok(())
    }

    pub fn begin_input_observation(&self) -> Result<InputDevices, Error> {
        self.select_raw_input()?;
        if !wire_step!(
            "Connection::begin_input_observation",
            "XkbUseExtension",
            self.wire.xkb_use_extension(1, 0)?.reply()?
        )
        .supported
        {
            return desk_step!(
                "Connection::begin_input_observation",
                "validate XkbUseExtension",
                Err(Error::Unreadable)
            );
        }
        let devices = wire_step!(
            "Connection::begin_input_observation",
            "XIQueryDevice",
            self.wire
                .xinput_xi_query_device(xinput::Device::ALL)?
                .reply()?
        )
        .infos;
        let mut keyboard = None;
        let mut pointer = None;
        let mut has_physical_slave = false;
        for device in devices.into_iter().filter(|d| d.enabled) {
            let slot = match (device.type_, device.name.as_slice()) {
                (xinput::DeviceType::SLAVE_KEYBOARD, b"Virtual core XTEST keyboard") => {
                    &mut keyboard
                }
                (xinput::DeviceType::SLAVE_POINTER, b"Virtual core XTEST pointer") => &mut pointer,
                (xinput::DeviceType::SLAVE_KEYBOARD | xinput::DeviceType::SLAVE_POINTER, name) => {
                    has_physical_slave |=
                        !name.ends_with(b" XTEST keyboard") && !name.ends_with(b" XTEST pointer");
                    continue;
                }
                _ => continue,
            };
            if slot.replace((device.deviceid, device.attachment)).is_some() {
                return Err(Error::Unreadable);
            }
        }
        let (keyboard, keyboard_master) = keyboard.ok_or(Error::Unreadable)?;
        let (pointer, pointer_master) = pointer.ok_or(Error::Unreadable)?;
        for device in [keyboard_master, keyboard] {
            let state = if device == keyboard_master {
                xkb::EventType::STATE_NOTIFY
            } else {
                xkb::EventType::default()
            };
            wire_step!(
                "Connection::begin_input_observation",
                "XkbSelectEvents",
                self.wire
                    .xkb_select_events(
                        device,
                        xkb::EventType::default(),
                        xkb::EventType::NEW_KEYBOARD_NOTIFY | state,
                        keyboard_map_parts(),
                        keyboard_map_parts(),
                        &xkb::SelectEventsAux::default(),
                    )?
                    .check()?
            );
        }
        Ok(InputDevices {
            keyboard,
            keyboard_master,
            pointer,
            pointer_master,
            has_physical_slave,
        })
    }

    pub fn drain_input(&self) -> Result<Vec<InputReading>, Error> {
        self.drain_input_with_deadline()
            .map_err(|error| match error {
                InputDrainError::SyncDeadline => Error::Connection,
                InputDrainError::Wire(error) => error,
            })
    }

    pub fn drain_input_with_deadline(&self) -> Result<Vec<InputReading>, InputDrainError> {
        check_deadline().map_err(|_| InputDrainError::SyncDeadline)?;
        #[cfg(feature = "x11-test-support")]
        {
            let hook = self
                .button_probe
                .lock()
                .unwrap()
                .before_observer_sync
                .take();
            if let Some(hook) = hook {
                hook();
            }
        }
        self.sync_sequence_raw().map_err(|error| {
            if read_reply_timed_out(&error) {
                InputDrainError::SyncDeadline
            } else {
                InputDrainError::Wire(error.into())
            }
        })?;
        self.drain_pending_input().map_err(InputDrainError::Wire)
    }

    fn drain_pending_input(&self) -> Result<Vec<InputReading>, Error> {
        let mut readings = Vec::new();
        let mut probes = self.probe_focus.lock().map_err(|_| Error::Unreadable)?;
        for _ in 0..4096 {
            let Some((event, sequence)) = self.wire.poll_for_event_with_sequence()? else {
                probes.clear();
                return Ok(readings);
            };
            #[cfg(feature = "x11-test-support")]
            self.button_probe.lock().unwrap().observe(&event);
            let reading = match event {
                Event::XinputRawKeyPress(e) => {
                    InputReading::Raw(e.sourceid, RawInput::Key(e.detail, true), e.time)
                }
                Event::XinputRawKeyRelease(e) => {
                    InputReading::Raw(e.sourceid, RawInput::Key(e.detail, false), e.time)
                }
                Event::XinputRawButtonPress(e) => {
                    InputReading::Raw(e.sourceid, RawInput::Button(e.detail, true), e.time)
                }
                Event::XinputRawButtonRelease(e) => {
                    InputReading::Raw(e.sourceid, RawInput::Button(e.detail, false), e.time)
                }
                Event::ButtonRelease(e) if e.response_type & 0x80 == 0 => {
                    InputReading::ButtonReleased {
                        window: e.event,
                        detail: e.detail.into(),
                        time: e.time,
                    }
                }
                Event::XinputButtonRelease(e) if e.response_type & 0x80 == 0 => {
                    InputReading::ButtonReleased {
                        window: e.event,
                        detail: e.detail,
                        time: e.time,
                    }
                }
                Event::XinputRawMotion(e) => {
                    let axes = e.valuator_mask.first().copied().unwrap_or(0);
                    let xy_only = axes & !3 == 0 && e.valuator_mask.iter().skip(1).all(|&w| w == 0);
                    let mut values = e.axisvalues_raw.iter();
                    let mut axis = |bit| {
                        if axes & bit == 0 {
                            Some(0)
                        } else {
                            values.next().filter(|v| v.frac == 0).map(|v| v.integral)
                        }
                    };
                    let raw = match (xy_only, axis(1), axis(2)) {
                        (true, Some(x), Some(y)) => RawInput::Motion(x, y),
                        _ => RawInput::OtherMotion,
                    };
                    InputReading::Raw(e.sourceid, raw, e.time)
                }
                Event::DestroyNotify(e) if e.response_type & 0x80 == 0 => {
                    InputReading::Destroyed(e.window)
                }
                Event::FocusIn(e)
                    if e.response_type & 0x80 == 0 && !probes.contains(&(sequence, e.mode)) =>
                {
                    #[cfg(feature = "desk-probe")]
                    crate::desk_trace::note(
                        "X11 focus watch",
                        "FocusIn",
                        format_args!(
                            "event={:#x} mode={:?} detail={:?} sequence={sequence}",
                            e.event, e.mode, e.detail
                        ),
                    );
                    InputReading::Focus {
                        window: e.event,
                        entered: true,
                        direct: is_direct_focus(e.mode, e.detail),
                        sequence,
                    }
                }
                Event::FocusOut(e)
                    if e.response_type & 0x80 == 0 && !probes.contains(&(sequence, e.mode)) =>
                {
                    #[cfg(feature = "desk-probe")]
                    crate::desk_trace::note(
                        "X11 focus watch",
                        "FocusOut",
                        format_args!(
                            "event={:#x} mode={:?} detail={:?} sequence={sequence}",
                            e.event, e.mode, e.detail
                        ),
                    );
                    InputReading::Focus {
                        window: e.event,
                        entered: false,
                        direct: is_direct_focus(e.mode, e.detail),
                        sequence,
                    }
                }
                Event::PropertyNotify(e)
                    if e.response_type & 0x80 == 0
                        && e.window == self.root()
                        && e.atom == self.atoms.active =>
                {
                    #[cfg(feature = "desk-probe")]
                    crate::desk_trace::note(
                        "X11 focus watch",
                        "PropertyNotify _NET_ACTIVE_WINDOW",
                        format_args!(
                            "root={:#x} state={:?} server_time={} sequence={sequence}",
                            e.window, e.state, e.time
                        ),
                    );
                    InputReading::ActiveWindowChanged(sequence)
                }
                Event::ClientMessage(e)
                    if e.response_type & 0x80 != 0 && e.type_ == self.atoms.active =>
                {
                    InputReading::ActiveWindowRequested(e.window)
                }
                Event::XkbNewKeyboardNotify(event) if event.response_type & 0x80 == 0 => {
                    InputReading::NewKeyboard {
                        sequence,
                        destination: u16::from(event.device_id),
                    }
                }
                Event::XkbMapNotify(_) | Event::XkbNewKeyboardNotify(_) => {
                    InputReading::KeymapChanged
                }
                Event::XkbStateNotify(event) => InputReading::Group(u8::from(event.group)),
                Event::XinputHierarchy(_) | Event::Error(_) => return Err(Error::Unreadable),
                _ => continue,
            };
            readings.push(reading);
        }
        Err(Error::Unreadable)
    }

    pub fn post_key(&self, code: u8, down: bool) -> Result<u64, Error> {
        match self.post_key_after(code, down, || Ok::<(), std::convert::Infallible>(()))? {
            Ok(sequence) => Ok(sequence),
            Err(NotSent::Deadline) => Err(Error::Connection),
            Err(NotSent::Refused(never)) => match never {},
        }
    }

    /// Post a key once `last_check` passes, running it right before the
    /// request is written. When nothing was written, the reason is returned
    /// inside `Ok`; an outer error means the write may have been attempted.
    pub fn post_key_after<E>(
        &self,
        code: u8,
        down: bool,
        last_check: impl FnOnce() -> Result<(), E>,
    ) -> Result<Result<u64, NotSent<E>>, Error> {
        if pointer_release_active() || check_request_deadline().is_err() {
            return Ok(Err(NotSent::Deadline));
        }
        #[cfg(feature = "x11-test-support")]
        {
            let before = self.before_key_post.lock().unwrap().take();
            if let Some(before) = before {
                before(self);
            }
        }
        if let Err(error) = last_check() {
            return Ok(Err(NotSent::Refused(error)));
        }
        #[cfg(feature = "x11-test-support")]
        {
            let before = self.button_probe.lock().unwrap().before_key_write.take();
            if let Some(before) = before {
                before();
            }
        }
        // When `last_check` fenced the bus, an accessibility change announced
        // after that reply and before the XTEST write below is not seen, so the
        // key still goes in. This is an accepted limit; the gap measured well
        // under a millisecond on test desks.
        if check_request_deadline().is_err() {
            return Ok(Err(NotSent::Deadline));
        }
        let kind = if down {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        #[cfg(feature = "desk-probe")]
        let _write_probe = (down && crate::desk_trace::is_recording())
            .then(|| write_trace::Down::on(self.wire.stream()));
        let request = self
            .wire
            .xtest_fake_input(kind, code, 0, x11rb::NONE, 0, 0, 0)?;
        let sequence = request.sequence_number();
        request.check()?;
        #[cfg(feature = "x11-test-support")]
        {
            let after = self.after_key_post.lock().unwrap().take();
            if let Some(after) = after {
                after(self);
            }
        }
        Ok(Ok(sequence))
    }

    pub fn keymap_pressed(&self) -> Result<[u8; 32], Error> {
        Ok(self.wire.query_keymap()?.reply()?.keys)
    }

    /// A clear core bitmap is not sufficient: an XTEST up can clear the
    /// master bit while a physical slave still holds the same key.
    pub fn keys_confirmed_up(&self, master: u16, keys: &[u8]) -> Result<bool, Error> {
        let all_up = |bitmap: &[u8; 32]| {
            keys.iter()
                .all(|&key| bitmap[usize::from(key / 8)] & (1 << (key % 8)) == 0)
        };
        if !all_up(&self.keymap_pressed()?) {
            return Ok(false);
        }
        let devices = self
            .wire
            .xinput_xi_query_device(xinput::Device::ALL)?
            .reply()?
            .infos;
        let mut read_slave = false;
        for device in devices.into_iter().filter(|device| {
            device.enabled
                && device.type_ == xinput::DeviceType::SLAVE_KEYBOARD
                && device.attachment == master
        }) {
            let device = u8::try_from(device.deviceid).map_err(|_| Error::Unreadable)?;
            let state = self.wire.xinput_query_device_state(device)?.reply()?;
            let mut keyboards = state.classes.iter().filter_map(|class| match &class.data {
                xinput::InputStateData::Key(keyboard) => Some(keyboard),
                _ => None,
            });
            let keyboard = keyboards.next().ok_or(Error::Unreadable)?;
            if keyboards.next().is_some() {
                return Err(Error::Unreadable);
            }
            if !all_up(&keyboard.keys) {
                return Ok(false);
            }
            read_slave = true;
        }
        read_slave.then_some(true).ok_or(Error::Unreadable)
    }

    pub fn keyboard_state(&self) -> Result<KeyboardState, Error> {
        let s = wire_step!(
            "Connection::keyboard_state",
            "XkbGetState",
            self.send_read(|| {
                #[cfg(feature = "x11-test-support")]
                {
                    let before = self
                        .button_probe
                        .lock()
                        .unwrap()
                        .before_keyboard_state_request
                        .take();
                    if let Some(before) = before {
                        before();
                    }
                }
                self.wire.xkb_get_state(u16::from(xkb::ID::USE_CORE_KBD))
            })?
            .reply()?
        );
        Ok(KeyboardState {
            group: s.group.into(),
            locked_group: s.locked_group.into(),
            base_group: s.base_group,
            latched_group: s.latched_group,
            effective: u16::from(s.mods) as u8,
            base: u16::from(s.base_mods) as u8,
            latched: u16::from(s.latched_mods) as u8,
            locked: u16::from(s.locked_mods) as u8,
        })
    }

    fn read_keyboard_map(&self, device: u16) -> Result<xkb::GetMapReply, Error> {
        Ok(wire_step!(
            "Connection::read_keyboard_map",
            "XkbGetMap",
            self.send_read(|| self.wire.xkb_get_map(
                device,
                keyboard_map_parts(),
                xkb::MapPart::default(),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                xkb::VMod::default(),
                0,
                0,
                0,
                0,
                0,
                0,
            ))?
            .reply()?
        ))
    }

    pub fn keyboard_map(&self) -> Result<KeyboardMap, Error> {
        self.keyboard_map_for(u16::from(xkb::ID::USE_CORE_KBD))
    }

    pub fn keyboard_map_for(&self, device: u16) -> Result<KeyboardMap, Error> {
        let reply = self.read_keyboard_map(device)?;
        let bytes = keyboard_map_bytes(&reply);
        let types = reply.map.types_rtrn.ok_or(Error::Unreadable)?;
        let symbols = reply.map.syms_rtrn.ok_or(Error::Unreadable)?;
        let actions = reply.map.key_actions.ok_or(Error::Unreadable)?;
        let mods = reply.map.modmap_rtrn.ok_or(Error::Unreadable)?;
        let behaviors = reply.map.behaviors_rtrn.ok_or(Error::Unreadable)?;
        if reply.first_type != 0
            || reply.first_key_sym != reply.min_key_code
            || reply.first_key_action != reply.min_key_code
            || symbols.len() != actions.acts_rtrn_count.len()
        {
            return Err(Error::Unreadable);
        }
        let mut offset = 0;
        let mut keys = Vec::with_capacity(symbols.len());
        for (i, (sym, count)) in symbols.into_iter().zip(actions.acts_rtrn_count).enumerate() {
            let code = reply
                .first_key_sym
                .checked_add(u8::try_from(i).map_err(|_| Error::Unreadable)?)
                .ok_or(Error::Unreadable)?;
            let end = offset + usize::from(count);
            let actions = actions
                .acts_rtrn_acts
                .get(offset..end)
                .ok_or(Error::Unreadable)?
                .to_vec();
            offset = end;
            keys.push(MappedKey {
                code,
                sym,
                actions,
                mods: mods
                    .iter()
                    .find(|m| m.keycode == code)
                    .map_or(0, |m| u16::from(m.mods) as u8),
                ordinary: !behaviors.iter().any(|b| b.keycode == code),
            });
        }
        Ok(KeyboardMap { keys, types, bytes })
    }

    pub fn keyboard_device_map_matches(
        &self,
        device: u16,
        expected: &KeyboardMap,
    ) -> Result<bool, Error> {
        Ok(keyboard_map_bytes(&self.read_keyboard_map(device)?) == expected.bytes)
    }

    pub fn pointer_buttons(&self, master: u16) -> Result<Vec<u32>, Error> {
        check_request_deadline()?;
        let pointer = self
            .wire
            .xinput_xi_query_pointer(self.root(), master)?
            .reply()?;
        if !pointer.same_screen {
            return Err(Error::Unreadable);
        }
        Ok(pointer.buttons)
    }

    pub fn all_master_pointer_buttons(&self) -> Result<Vec<(u16, Vec<u32>)>, Error> {
        check_request_deadline()?;
        let devices = self
            .wire
            .xinput_xi_query_device(xinput::Device::ALL_MASTER)?
            .reply()?;
        let mut buttons = Vec::new();
        for device in devices.infos {
            if device.type_ == xinput::DeviceType::MASTER_POINTER {
                buttons.push((device.deviceid, self.pointer_buttons(device.deviceid)?));
            }
        }
        if buttons.is_empty() {
            return Err(Error::Unreadable);
        }
        Ok(buttons)
    }

    pub fn open_shortcut_config(path: &Path) -> io::Result<std::fs::File> {
        // An unreadable store is a refusal, not a wait on a user-owned FIFO.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shortcut store is not a regular file",
            ));
        }
        Ok(file)
    }

    pub fn input_focus(&self) -> Result<Option<u32>, Error> {
        check_request_deadline()?;
        let focus = self
            .send_read(|| self.wire.get_input_focus())?
            .reply()?
            .focus;
        #[cfg(feature = "desk-probe")]
        crate::desk_trace::note(
            "Connection::input_focus",
            "GetInputFocus reply",
            format_args!(
                "xid={focus:#x} client_base={:#x?}",
                (focus > 1).then(|| focus & !self.resource_id_mask())
            ),
        );
        Ok((focus > 1).then_some(focus))
    }

    fn root_message(&self, window: u32, kind: u32, data: [u32; 5]) -> Result<(), Error> {
        let event = xproto::ClientMessageEvent::new(32, window, kind, data);
        self.wire
            .send_event(
                false,
                self.root(),
                xproto::EventMask::SUBSTRUCTURE_NOTIFY | xproto::EventMask::SUBSTRUCTURE_REDIRECT,
                event,
            )?
            .check()?;
        Ok(())
    }

    pub fn request_active(&self, window: u32, current: Option<u32>) -> Result<(), Error> {
        desk_step!(
            "Connection::request_active",
            "SendEvent _NET_ACTIVE_WINDOW",
            self.root_message(
                window,
                self.atoms.active,
                [2, 0, current.unwrap_or(0), 0, 0],
            )
        )
    }

    pub fn request_restack(&self, window: u32, above: Option<u32>) -> Result<(), Error> {
        self.root_message(
            window,
            self.atoms.restack,
            [2, above.unwrap_or(0), u32::from(above.is_some()), 0, 0],
        )
    }

    /// A dedicated observer connection has no other subscriptions on a watched window.
    pub fn watch_destroy(&self, window: u32, enable: bool) -> Result<(), Error> {
        let select = |mask| {
            self.wire.change_window_attributes(
                window,
                &xproto::ChangeWindowAttributesAux::new().event_mask(mask),
            )
        };
        if enable {
            select(xproto::EventMask::STRUCTURE_NOTIFY)?.check()?;
        } else {
            // A record can drop after its read deadline. Flush the deselection
            // with a short write bound, without extending the reply deadline.
            // BadWindow needs no reply: a destroyed window has no selection.
            let _finish = IoScope::enter(IoLimit::FinishWrite(Instant::now() + IO_LIMIT));
            select(xproto::EventMask::NO_EVENT)
                .inspect_err(|_| self.disconnect())?
                .ignore_error();
            self.wire.flush().inspect_err(|_| self.disconnect())?;
        }
        Ok(())
    }

    pub fn probe_active_keyboard(&self) -> Result<(), Error> {
        self.probe_core_active_keyboard(self.root(), false)
    }

    fn probe_core_active_keyboard(&self, window: u32, track_focus: bool) -> Result<(), Error> {
        self.probe_grab(
            || {
                let grab = self.wire.grab_keyboard(
                    false,
                    window,
                    x11rb::CURRENT_TIME,
                    xproto::GrabMode::ASYNC,
                    xproto::GrabMode::ASYNC,
                )?;
                if track_focus {
                    self.note_probe_focus(grab.sequence_number(), xproto::NotifyMode::GRAB)?;
                }
                let reply = grab.reply()?;
                (reply.status == xproto::GrabStatus::SUCCESS)
                    .then_some(())
                    .ok_or(Error::Unreadable)
            },
            || {
                let ungrab = self.wire.ungrab_keyboard(x11rb::CURRENT_TIME)?;
                if track_focus {
                    self.note_probe_focus(ungrab.sequence_number(), xproto::NotifyMode::UNGRAB)?;
                }
                Ok(ungrab.check()?)
            },
        )
    }

    pub fn probe_passive_key(&self, window: u32, key: u8, mods: u8) -> Result<(), Error> {
        self.probe_core_passive_key(window, key, mods, || Ok(()))?;
        self.probe_xi_passive_key(window, key, mods, || Ok(()))
    }

    fn probe_core_passive_key(
        &self,
        window: u32,
        key: u8,
        mods: u8,
        installed: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mode = xproto::GrabMode::ASYNC;
        let mask = xproto::ModMask::from(u16::from(mods));
        self.probe_grab(
            || {
                self.wire
                    .grab_key(false, window, mask, key, mode, mode)?
                    .check()?;
                installed()
            },
            || {
                self.wire.ungrab_key(key, window, mask)?.check()?;
                // Removing the passive entry does not end an active keyboard grab.
                // UngrabKeyboard only affects this client's own core grab.
                Ok(self.wire.ungrab_keyboard(x11rb::CURRENT_TIME)?.check()?)
            },
        )
    }

    fn probe_xi_passive_key(
        &self,
        window: u32,
        key: u8,
        mods: u8,
        installed: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mode = xproto::GrabMode::ASYNC;
        let master = xinput::Device::ALL_MASTER;
        let kind = xinput::GrabType::KEYCODE;
        let modifiers = [u32::from(mods)];
        self.probe_grab(
            || {
                let reply = self
                    .wire
                    .xinput_xi_passive_grab_device(
                        x11rb::CURRENT_TIME,
                        window,
                        x11rb::NONE,
                        u32::from(key),
                        master,
                        kind,
                        xinput::GrabMode22::ASYNC,
                        mode,
                        xinput::GrabOwner::NO_OWNER,
                        &[u32::from(xinput::XIEventMask::KEY_PRESS)],
                        &modifiers,
                    )?
                    .reply()?;
                reply
                    .modifiers
                    .is_empty()
                    .then_some(())
                    .ok_or(Error::Unreadable)?;
                installed()
            },
            || {
                self.wire
                    .xinput_xi_passive_ungrab_device(
                        window,
                        u32::from(key),
                        master,
                        kind,
                        &modifiers,
                    )?
                    .check()?;
                // XIUngrabDevice takes a concrete device ID and only affects
                // this client's own XI2 grabs. The passive grab covered every
                // master keyboard, not just the client pointer's keyboard.
                let devices = self.wire.xinput_xi_query_device(master)?.reply()?;
                for device in devices.infos {
                    if device.type_ == xinput::DeviceType::MASTER_KEYBOARD {
                        self.wire
                            .xinput_xi_ungrab_device(x11rb::CURRENT_TIME, device.deviceid)?
                            .check()?;
                    }
                }
                Ok(())
            },
        )
    }

    fn window_property(&self, atom: u32, maximum: u32) -> Result<Vec<u32>, Error> {
        Ok(self.window_property_at(atom, maximum)?.0)
    }

    fn window_property_at(&self, atom: u32, maximum: u32) -> Result<(Vec<u32>, u64), Error> {
        check_request_deadline()?;
        let request = self.send_read(|| {
            self.wire.get_property(
                false,
                self.root(),
                atom,
                xproto::AtomEnum::WINDOW,
                0,
                maximum,
            )
        })?;
        let sequence = request.sequence_number();
        let p = request.reply()?;
        if p.type_ == x11rb::NONE {
            return Ok((Vec::new(), sequence));
        }
        if p.bytes_after != 0 || p.type_ != u32::from(xproto::AtomEnum::WINDOW) {
            return Err(Error::Unreadable);
        }
        let windows = p.value32().ok_or(Error::Unreadable)?.collect();
        Ok((windows, sequence))
    }

    pub fn client_stack(&self) -> Result<Vec<u32>, Error> {
        desk_step!(
            "Connection::client_stack",
            "GetProperty _NET_CLIENT_LIST_STACKING",
            self.window_property(self.atoms.clients, MAX_PROPERTY_WINDOWS)
        )
    }

    pub fn client_windows(&self) -> Result<Vec<u32>, Error> {
        desk_step!(
            "Connection::client_windows",
            "GetProperty _NET_CLIENT_LIST",
            self.window_property(self.atoms.client_list, MAX_PROPERTY_WINDOWS)
        )
    }

    pub fn active_window(&self) -> Result<Option<u32>, Error> {
        Ok(self.active_window_at()?.0)
    }

    /// Read the active XID and the sequence number of that read on this connection.
    pub fn active_window_at(&self) -> Result<(Option<u32>, u64), Error> {
        let (windows, sequence) = desk_step!(
            "Connection::active_window",
            "GetProperty _NET_ACTIVE_WINDOW",
            self.window_property_at(self.atoms.active, 1)
        )?;
        let active = windows.first().copied().filter(|window| *window != 0);
        #[cfg(feature = "desk-probe")]
        crate::desk_trace::note(
            "Connection::active_window",
            "_NET_ACTIVE_WINDOW value",
            format_args!("xid={active:#x?}"),
        );
        Ok((active, sequence))
    }

    pub fn compositor(&self) -> Result<Option<u32>, Error> {
        let owner = self
            .wire
            .get_selection_owner(self.atoms.compositor)?
            .reply()?
            .owner;
        Ok((owner != 0).then_some(owner))
    }

    pub fn owner_pid(&self, window: u32) -> Result<Option<u32>, Error> {
        if !self.facilities.resource || window == 0 || window == self.root() {
            return desk_step!(
                "Connection::owner_pid",
                "validate XRes support and window",
                Err(Error::Unreadable)
            );
        }
        check_request_deadline()?;
        let ids = wire_step!(
            "Connection::owner_pid",
            "XRes QueryClientIds",
            self.send_read(|| self.wire.res_query_client_ids(&[res::ClientIdSpec {
                client: window,
                mask: res::ClientIdMask::LOCAL_CLIENT_PID,
            }]))?
            .reply()?
        )
        .ids;
        Ok(match ids.as_slice() {
            [id] if id.spec.mask == res::ClientIdMask::LOCAL_CLIENT_PID => {
                match id.value.as_slice() {
                    [pid] if (1..=i32::MAX as u32).contains(pid) => Some(*pid),
                    _ => None,
                }
            }
            _ => None,
        })
    }

    pub fn resource_id_mask(&self) -> u32 {
        self.wire.setup().resource_id_mask
    }

    pub fn resource_client(&self, window: u32) -> Result<u32, Error> {
        if !self.facilities.resource || window == 0 || window == self.root() {
            return Err(Error::Unreadable);
        }
        check_request_deadline()?;
        let ids = self
            .send_read(|| {
                self.wire.res_query_client_ids(&[res::ClientIdSpec {
                    client: window,
                    mask: res::ClientIdMask::CLIENT_XID,
                }])
            })?
            .reply()?
            .ids;
        match ids.as_slice() {
            [id] if id.spec.mask == res::ClientIdMask::CLIENT_XID && id.spec.client != 0 => {
                Ok(id.spec.client)
            }
            _ => Err(Error::Unreadable),
        }
    }

    pub fn window_attributes(&self, window: u32) -> Result<(), Error> {
        self.wire.get_window_attributes(window)?.reply()?;
        Ok(())
    }

    pub fn window_mapped(&self, window: u32) -> Result<bool, Error> {
        check_request_deadline()?;
        let attributes = self
            .send_read(|| self.wire.get_window_attributes(window))?
            .reply()?;
        Ok(attributes.map_state != xproto::MapState::UNMAPPED)
    }

    pub fn window_viewable(&self, window: u32) -> Result<bool, Error> {
        check_request_deadline()?;
        let attributes = self
            .send_read(|| self.wire.get_window_attributes(window))?
            .reply()?;
        Ok(attributes.map_state == xproto::MapState::VIEWABLE)
    }

    pub fn window_generation(&self, window: u32) -> Result<(u32, String), Error> {
        use crate::identity::process_image_generation;

        let pid = self.owner_pid(window)?.ok_or(Error::Unreadable)?;
        let generation = process_image_generation(pid).map_err(|_| Error::WindowGone)?;
        if self.owner_pid(window)? != Some(pid) {
            return Err(Error::WindowGone);
        }
        Ok((pid, generation))
    }

    pub fn facts(&self, window: u32) -> Result<WindowFacts, Error> {
        let attributes = desk_step!(
            "Connection::facts",
            "send GetWindowAttributes",
            self.send_read(|| self.wire.get_window_attributes(window))
        )?;
        let geometry = desk_step!(
            "Connection::facts",
            "send GetGeometry",
            self.send_read(|| self.wire.get_geometry(window))
        )?;
        let a = desk_step!(
            "Connection::facts",
            "reply GetWindowAttributes",
            attributes.reply()
        )?;
        let g = desk_step!("Connection::facts", "reply GetGeometry", geometry.reply())?;
        Ok(WindowFacts {
            input_output: a.class == xproto::WindowClass::INPUT_OUTPUT,
            override_redirect: a.override_redirect,
            viewable: a.map_state == xproto::MapState::VIEWABLE,
            visual: a.visual,
            depth: g.depth,
            border: g.border_width,
            rect: Rect {
                x: g.x.into(),
                y: g.y.into(),
                width: g.width,
                height: g.height,
            },
        })
    }

    pub fn tree(&self, window: u32) -> Result<Tree, Error> {
        check_request_deadline()?;
        let t = self.send_read(|| self.wire.query_tree(window))?.reply()?;
        if t.children.len() > MAX_PROPERTY_WINDOWS as usize {
            return Err(Error::Unreadable);
        }
        Ok(Tree {
            root: t.root,
            parent: t.parent,
            children: t.children,
        })
    }

    pub fn translate(&self, source: u32, destination: u32) -> Result<(i32, i32), Error> {
        let t = self
            .send_read(|| self.wire.translate_coordinates(source, destination, 0, 0))?
            .reply()?;
        if !t.same_screen {
            return Err(Error::Unreadable);
        }
        Ok((t.dst_x.into(), t.dst_y.into()))
    }

    pub fn shape(&self, window: u32, clip: bool) -> Result<Option<Vec<Rect>>, Error> {
        if !self.shape {
            return Ok(None);
        }
        let kind = if clip {
            shape::SK::CLIP
        } else {
            shape::SK::BOUNDING
        };
        let shape = self.wire.shape_get_rectangles(window, kind)?.reply()?;
        if shape.rectangles.len() > MAX_PROPERTY_WINDOWS as usize {
            return Err(Error::Unreadable);
        }
        Ok(Some(shape.rectangles.into_iter().map(Rect::from).collect()))
    }

    pub fn watch(&self, window: u32) -> Result<Watch<'_>, Error> {
        let previous = self
            .wire
            .get_window_attributes(window)?
            .reply()?
            .your_event_mask;
        let request = self.wire.change_window_attributes(
            window,
            &xproto::ChangeWindowAttributesAux::new().event_mask(
                previous
                    | xproto::EventMask::STRUCTURE_NOTIFY
                    | xproto::EventMask::SUBSTRUCTURE_NOTIFY,
            ),
        )?;
        #[cfg(test)]
        let _expiry = tests::expire_watch_check(self, window);
        self.check_watch_change(request.check())?;
        let mut watch = Watch {
            connection: self,
            window,
            previous,
            previous_shape: None,
        };
        if self.shape {
            let previous = self.wire.shape_input_selected(window)?.reply()?.enabled;
            let request = self.wire.shape_select_input(window, true)?;
            self.check_watch_change(request.check())?;
            watch.previous_shape = Some(previous);
        }
        Ok(watch)
    }

    fn check_watch_change(&self, result: Result<(), ReplyError>) -> Result<(), Error> {
        result
            .inspect_err(|error| {
                if matches!(error, ReplyError::ConnectionError(_)) {
                    // A failed check can follow an installed event mask. The
                    // capture deadline can also block rollback on this wire.
                    // Retire it rather than let another capture inherit the mask.
                    self.disconnect();
                }
            })
            .map_err(Error::from)
    }

    pub fn damage(&self, client: u32) -> Result<Damage<'_>, Error> {
        let id = self.wire.generate_id()?;
        self.wire
            .damage_create(id, client, damage::ReportLevel::RAW_RECTANGLES)?
            .check()?;
        Ok(Damage {
            connection: self,
            id,
        })
    }

    pub fn redirect_automatic(&self, top: u32) -> Result<Redirect<'_>, Error> {
        let request = self
            .wire
            .composite_redirect_window(top, composite::Redirect::AUTOMATIC)?;
        request.check()?;
        Ok(Redirect {
            connection: self,
            top,
        })
    }

    pub fn name_pixmap(&self, top: u32) -> Result<Pixmap<'_>, Error> {
        let id = self.wire.generate_id()?;
        self.wire.composite_name_window_pixmap(top, id)?.check()?;
        Ok(Pixmap {
            connection: self,
            id,
        })
    }

    pub fn poll_event(&self) -> Result<Option<Reading>, Error> {
        Ok(self
            .wire
            .poll_for_event_with_sequence()?
            .map(|(event, sequence)| match event {
                Event::DestroyNotify(e) if e.response_type & 0x80 == 0 => {
                    Reading::Destroyed(e.window)
                }
                Event::CreateNotify(_)
                | Event::MapNotify(_)
                | Event::UnmapNotify(_)
                | Event::ReparentNotify(_)
                | Event::ConfigureNotify(_)
                | Event::CirculateNotify(_)
                | Event::GravityNotify(_)
                | Event::ShapeNotify(_) => Reading::StructureChanged,
                Event::DamageNotify(e) if e.response_type & 0x80 == 0 => Reading::Damaged {
                    sequence,
                    damage: e.damage,
                    drawable: e.drawable,
                    rect: e.area.into(),
                },
                _ => Reading::Other,
            }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputDevices {
    pub keyboard: u16,
    pub keyboard_master: u16,
    pub pointer: u16,
    pub pointer_master: u16,
    pub has_physical_slave: bool,
}

fn keyboard_map_parts() -> xkb::MapPart {
    xkb::MapPart::KEY_TYPES
        | xkb::MapPart::KEY_SYMS
        | xkb::MapPart::MODIFIER_MAP
        | xkb::MapPart::KEY_ACTIONS
        | xkb::MapPart::KEY_BEHAVIORS
        | xkb::MapPart::EXPLICIT_COMPONENTS
        | xkb::MapPart::VIRTUAL_MODS
        | xkb::MapPart::VIRTUAL_MOD_MAP
}

fn keyboard_map_bytes(reply: &xkb::GetMapReply) -> Vec<u8> {
    // Ignore the reply's device number and sequence, not any map bytes.
    let bytes = reply.serialize();
    bytes[4..].to_vec()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyboardState {
    pub group: u8,
    pub locked_group: u8,
    pub base_group: i16,
    pub latched_group: i16,
    pub effective: u8,
    pub base: u8,
    pub latched: u8,
    pub locked: u8,
}

pub struct KeyboardMap {
    keys: Vec<MappedKey>,
    types: Vec<xkb::KeyType>,
    bytes: Vec<u8>,
}

struct MappedKey {
    code: u8,
    sym: xkb::KeySymMap,
    actions: Vec<xkb::Action>,
    mods: u8,
    ordinary: bool,
}

#[derive(Clone, Copy)]
pub struct KeyLevel {
    pub keysym: u32,
    /// None if this level has a server action other than an ordinary key or
    /// momentary modifier. Never synthesize a key with such an action.
    pub sets_modifiers: Option<u8>,
    pub clears_locks: bool,
}

impl KeyboardMap {
    pub fn codes(&self) -> impl Iterator<Item = u8> + '_ {
        self.keys.iter().map(|k| k.code)
    }

    pub fn modmap(&self, code: u8) -> Option<u8> {
        self.keys
            .get(usize::from(code.checked_sub(self.keys.first()?.code)?))
            .map(|key| key.mods)
    }

    pub fn level(&self, code: u8, group: u8, modifiers: u8) -> Option<KeyLevel> {
        let key = self
            .keys
            .get(usize::from(code.checked_sub(self.keys.first()?.code)?))?;
        let groups = key.sym.group_info & 0x0f;
        if !(1..=4).contains(&groups) {
            return None;
        }
        let group = if group < groups {
            group
        } else {
            match key.sym.group_info & 0xc0 {
                0 => group % groups,
                0x40 => groups - 1,
                0x80 => (key.sym.group_info >> 4) & 3,
                _ => return None,
            }
        };
        let group = usize::from(group);
        let kind = self.types.get(usize::from(*key.sym.kt_index.get(group)?))?;
        let active = modifiers & u16::from(kind.mods_mask) as u8;
        let level = kind
            .map
            .iter()
            .find(|m| m.active && u16::from(m.mods_mask) as u8 == active)
            .map_or(0, |m| m.level);
        if level >= key.sym.width || level >= kind.num_levels {
            return None;
        }
        let index = group * usize::from(key.sym.width) + usize::from(level);
        let keysym = *key.sym.syms.get(index)?;
        if keysym == 0 {
            return None;
        }
        let mut clears_locks = false;
        let sets_modifiers = if !key.ordinary {
            None
        } else if key.actions.is_empty() {
            Some(0)
        } else {
            let action = key.actions.get(index)?.as_setmods();
            match action.type_ {
                xkb::SAType::NO_ACTION => Some(0),
                xkb::SAType::SET_MODS => {
                    clears_locks = u8::from(action.flags) & 0x01 != 0;
                    // The mask in GetMap is already resolved unless the
                    // action explicitly uses the key's modifier mapping.
                    Some(if u8::from(action.flags) & 0x04 == 0 {
                        u16::from(action.mask) as u8
                    } else {
                        key.mods
                    })
                }
                _ => None,
            }
        };
        Some(KeyLevel {
            keysym,
            sets_modifiers,
            clears_locks,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawInput {
    Key(u32, bool),
    Button(u32, bool),
    /// True if every raw valuator delta is zero.
    Motion(i32, i32),
    OtherMotion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputReading {
    Raw(u16, RawInput, u32),
    ButtonReleased {
        window: u32,
        detail: u32,
        time: u32,
    },
    Destroyed(u32),
    Focus {
        window: u32,
        entered: bool,
        direct: bool,
        sequence: u64,
    },
    ActiveWindowChanged(u64),
    ActiveWindowRequested(u32),
    KeymapChanged,
    NewKeyboard {
        sequence: u64,
        destination: u16,
    },
    Group(u8),
}

fn is_direct_focus(mode: xproto::NotifyMode, detail: xproto::NotifyDetail) -> bool {
    mode == xproto::NotifyMode::NORMAL
        && matches!(
            detail,
            xproto::NotifyDetail::ANCESTOR | xproto::NotifyDetail::NONLINEAR
        )
}

pub enum Reading {
    Destroyed(u32),
    StructureChanged,
    Damaged {
        sequence: u64,
        damage: u32,
        drawable: u32,
        rect: Rect,
    },
    Other,
}

pub struct Watch<'a> {
    connection: &'a Connection,
    window: u32,
    previous: xproto::EventMask,
    previous_shape: Option<bool>,
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        if let Some(previous) = self.previous_shape {
            if let Ok(cookie) = self
                .connection
                .wire
                .shape_select_input(self.window, previous)
            {
                cookie.ignore_error();
            }
        }
        if let Ok(cookie) = self.connection.wire.change_window_attributes(
            self.window,
            &xproto::ChangeWindowAttributesAux::new().event_mask(self.previous),
        ) {
            cookie.ignore_error();
            let _ = self.connection.wire.flush();
        }
    }
}

pub struct Damage<'a> {
    connection: &'a Connection,
    id: u32,
}

impl Damage<'_> {
    pub fn id(&self) -> u32 {
        self.id
    }
}

impl Drop for Damage<'_> {
    fn drop(&mut self) {
        if let Ok(cookie) = self.connection.wire.damage_destroy(self.id) {
            cookie.ignore_error();
            let _ = self.connection.wire.flush();
        }
    }
}

pub struct Redirect<'a> {
    connection: &'a Connection,
    top: u32,
}

impl Drop for Redirect<'_> {
    fn drop(&mut self) {
        if let Ok(cookie) = self
            .connection
            .wire
            .composite_unredirect_window(self.top, composite::Redirect::AUTOMATIC)
        {
            cookie.ignore_error();
            let _ = self.connection.wire.flush();
        }
    }
}

pub struct Pixmap<'a> {
    connection: &'a Connection,
    id: u32,
}

impl Drop for Pixmap<'_> {
    fn drop(&mut self) {
        if let Ok(cookie) = self.connection.wire.free_pixmap(self.id) {
            cookie.ignore_error();
            let _ = self.connection.wire.flush();
        }
    }
}

/// A validated GetImage request. Constructing one reads geometry, not pixels.
/// The caller checks its acquisition fence immediately before `read`.
pub struct ImageRead<'a> {
    pixmap: &'a Pixmap<'a>,
    rect: Rect,
    bytes_per_pixel: usize,
    stride: usize,
    masks: [u32; 3],
    little_endian: bool,
}

impl Pixmap<'_> {
    pub fn prepare(&self, rect: Rect, frame: WindowFacts) -> Result<ImageRead<'_>, Error> {
        let setup = self.connection.wire.setup();
        let geom = self.connection.wire.get_geometry(self.id)?.reply()?;
        let valid_size = |size, border| u32::from(size) + 2 * u32::from(border);
        if geom.depth != frame.depth
            || geom.root != self.connection.root()
            || u32::from(geom.width) != valid_size(frame.rect.width, frame.border)
            || u32::from(geom.height) != valid_size(frame.rect.height, frame.border)
            || rect.x < 0
            || rect.y < 0
            || rect.x > i32::from(i16::MAX)
            || rect.y > i32::from(i16::MAX)
            || rect.x + i32::from(rect.width) > i32::from(geom.width)
            || rect.y + i32::from(rect.height) > i32::from(geom.height)
            || !(1..=MAX_CAPTURE_PIXELS).contains(&(u32::from(rect.width) * u32::from(rect.height)))
        {
            return Err(Error::Unreadable);
        }
        let format = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == geom.depth)
            .ok_or(Error::Unreadable)?;
        let visual = setup.roots[self.connection.screen]
            .allowed_depths
            .iter()
            .flat_map(|depth| &depth.visuals)
            .find(|v| v.visual_id == frame.visual && v.class == xproto::VisualClass::TRUE_COLOR)
            .ok_or(Error::Unreadable)?;
        if !matches!(format.bits_per_pixel, 16 | 24 | 32)
            || !matches!(format.scanline_pad, 8 | 16 | 32)
        {
            return Err(Error::Unreadable);
        }
        let bits = usize::from(format.bits_per_pixel);
        let pad = usize::from(format.scanline_pad);
        let masks = [visual.blue_mask, visual.green_mask, visual.red_mask];
        if masks.iter().any(|mask| {
            if *mask == 0 {
                return true;
            }
            let normalized = mask >> mask.trailing_zeros();
            !normalized.wrapping_add(1).is_power_of_two() || 32 - mask.leading_zeros() > bits as u32
        }) || (masks[0] & masks[1]) | (masks[1] & masks[2]) | (masks[2] & masks[0]) != 0
        {
            return Err(Error::Unreadable);
        }
        Ok(ImageRead {
            pixmap: self,
            rect,
            bytes_per_pixel: bits / 8,
            stride: (usize::from(rect.width) * bits).div_ceil(pad) * pad / 8,
            masks,
            little_endian: setup.image_byte_order == xproto::ImageOrder::LSB_FIRST,
        })
    }
}

impl ImageRead<'_> {
    pub fn read(self) -> Result<Vec<u8>, Error> {
        #[cfg(feature = "x11-test-support")]
        if let Some(action) = self
            .pixmap
            .connection
            .before_image_read
            .lock()
            .unwrap()
            .take()
        {
            action();
        }
        #[cfg(feature = "x11-test-support")]
        self.pixmap
            .connection
            .read_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let reply = self
            .pixmap
            .connection
            .wire
            .get_image(
                xproto::ImageFormat::Z_PIXMAP,
                self.pixmap.id,
                self.rect.x as i16,
                self.rect.y as i16,
                self.rect.width,
                self.rect.height,
                u32::MAX,
            )?
            .reply()?;
        let used = self.stride * usize::from(self.rect.height);
        if reply.data.len() != used.next_multiple_of(4) {
            return Err(Error::Unreadable);
        }
        let width = usize::from(self.rect.width);
        if self.little_endian
            && self.bytes_per_pixel == 4
            && self.stride == width * 4
            && self.masks == [0xff, 0xff00, 0xff0000]
        {
            return Ok(reply.data);
        }
        let mut bgra = Vec::with_capacity(width * usize::from(self.rect.height) * 4);
        let shifts = self.masks.map(u32::trailing_zeros);
        let maxes = std::array::from_fn::<_, 3, _>(|i| self.masks[i] >> shifts[i]);
        for row in reply.data[..used].chunks_exact(self.stride) {
            for pixel in row[..width * self.bytes_per_pixel].chunks_exact(self.bytes_per_pixel) {
                let mut bytes = [0; 4];
                let value = if self.little_endian {
                    bytes[..pixel.len()].copy_from_slice(pixel);
                    u32::from_le_bytes(bytes)
                } else {
                    bytes[4 - pixel.len()..].copy_from_slice(pixel);
                    u32::from_be_bytes(bytes)
                };
                for i in 0..3 {
                    let channel = (value & self.masks[i]) >> shifts[i];
                    bgra.push(
                        ((u64::from(channel) * 255 + u64::from(maxes[i]) / 2) / u64::from(maxes[i]))
                            as u8,
                    );
                }
                bgra.push(255);
            }
        }
        Ok(bgra)
    }
}

/// Box-resample a tightly packed BGRA frame, then encode it as JPEG. Both the
/// input allocation and the encoder's output dimensions are capped here even
/// when the caller is not an X11 pixmap reader.
pub fn encode_bgra_jpeg(
    bgra: &[u8],
    source: (u32, u32),
    dest: (u32, u32),
) -> Result<Vec<u8>, Error> {
    let (sw, sh) = source;
    let (dw, dh) = dest;
    if source
        .0
        .checked_mul(source.1)
        .is_none_or(|area| area > MAX_CAPTURE_PIXELS || (area as usize) * 4 != bgra.len())
        || sw > u32::from(u16::MAX)
        || sh > u32::from(u16::MAX)
        || dw == 0
        || dh == 0
        || dw > sw
        || dh > sh
        || dw > 2048
        || dh > 2048
    {
        return Err(Error::Unreadable);
    }
    let mut rgb = Vec::with_capacity((dw * dh * 3) as usize);
    for y in 0..dh {
        let y0 = (y * sh / dh) as usize;
        let y1 = ((y + 1) * sh / dh) as usize;
        for x in 0..dw {
            let x0 = (x * sw / dw) as usize;
            let x1 = ((x + 1) * sw / dw) as usize;
            let mut channels = [0u64; 3];
            for row in y0..y1 {
                let offset = row * sw as usize * 4;
                for pixel in bgra[offset + x0 * 4..offset + x1 * 4].as_chunks::<4>().0 {
                    channels[0] += u64::from(pixel[2]);
                    channels[1] += u64::from(pixel[1]);
                    channels[2] += u64::from(pixel[0]);
                }
            }
            let samples = ((x1 - x0) * (y1 - y0)) as u64;
            rgb.extend(channels.map(|sum| ((sum + samples / 2) / samples) as u8));
        }
    }
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 85)
        .encode(&rgb, dw as u16, dh as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|_| Error::Unreadable)?;
    Ok(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_owed_release_writes_can_outlast_the_grab_poll_cap() {
        let start = Instant::now();
        let stream = std::ptr::null();
        let hard = start + IO_LIMIT + READ_REQUEST_WRITE_GRACE + IO_LIMIT;
        let ordinary_cap = start + IO_LIMIT;
        let _outer_bound = bracket_scope(hard);
        let _other_finish = IoScope::enter(IoLimit::FinishWrite(hard));
        assert_eq!(
            poll_deadline(PollMode::Writable, start, true, stream),
            ordinary_cap
        );

        let _release = IoScope::enter(IoLimit::PointerRelease(stream));
        let _hard_bound = bracket_scope(hard);
        assert_eq!(
            poll_deadline(PollMode::Writable, start, true, stream),
            ordinary_cap
        );

        let _finish = IoScope::enter(IoLimit::FinishWrite(hard));
        assert_eq!(
            poll_deadline(PollMode::Readable, start, true, stream),
            ordinary_cap
        );
        let setup_cutoff = start + Duration::from_millis(5);
        let _setup = bracket_scope(setup_cutoff);
        assert_eq!(
            poll_deadline(PollMode::Readable, start, true, stream),
            setup_cutoff
        );
        assert_eq!(poll_deadline(PollMode::Writable, start, true, stream), hard);
        assert_eq!(
            poll_deadline(PollMode::Writable, start, true, std::ptr::dangling()),
            ordinary_cap
        );
    }

    thread_local! {
        static WATCH_CHECK: RefCell<Option<Connection>> = const { RefCell::new(None) };
    }

    pub(super) fn expire_watch_check(x: &Connection, window: u32) -> Option<IoScope> {
        let peer = WATCH_CHECK.with_borrow_mut(Option::take)?;
        // Send a later reply-producing request so checking the change has
        // nothing left to write. Do not read its reply on the watched wire.
        let fence = x.wire.get_input_focus().unwrap();
        x.wire.flush().unwrap();
        let needed = xproto::EventMask::STRUCTURE_NOTIFY | xproto::EventMask::SUBSTRUCTURE_NOTIFY;
        let end = Instant::now() + IO_LIMIT;
        loop {
            let mask = peer
                .wire
                .get_window_attributes(window)
                .unwrap()
                .reply()
                .unwrap()
                .all_event_masks;
            if mask.contains(needed) {
                break;
            }
            assert!(
                Instant::now() < end,
                "server never installed the subscription"
            );
        }
        let expiry = bracket_scope(Instant::now());
        fence.discard_reply_and_errors();
        Some(expiry)
    }

    #[test]
    #[ignore = "ci: x11"]
    fn xvfb_expired_watch_check_does_not_leave_a_subscription_on_a_live_wire() {
        let display = std::env::var("DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY");
        let server =
            ProvenX11Server::for_fixture(&display, authority.as_deref().map(Path::new)).unwrap();
        let x = Connection::open_proven(&server).unwrap();
        let peer = Connection::open_proven(&server).unwrap();
        let root = x.root();
        let original = xproto::EventMask::PROPERTY_CHANGE;
        x.wire
            .change_window_attributes(
                root,
                &xproto::ChangeWindowAttributesAux::new().event_mask(original),
            )
            .unwrap()
            .check()
            .unwrap();
        WATCH_CHECK.with_borrow_mut(|hook| *hook = Some(peer));
        assert!(matches!(x.watch(root), Err(Error::Connection)));

        if x.is_disconnected() {
            assert!(x.check().is_err());
        } else {
            let mask = x
                .wire
                .get_window_attributes(root)
                .unwrap()
                .reply()
                .unwrap()
                .your_event_mask;
            assert_eq!(
                mask, original,
                "an expired check leaked the subscription onto the persistent wire"
            );
        }
    }

    #[test]
    fn stalled_grab_reply_checks_ungrab_and_disconnects_if_unconfirmed() {
        use std::cell::Cell;

        for cleanup in [Ok(()), Err(Error::Unreadable)] {
            let held = Cell::new(false);
            let disconnected = Cell::new(false);
            let attempted = Cell::new(false);
            let result = checked_grab_probe(
                || {
                    held.set(true);
                    let timeout =
                        x11rb::errors::ConnectionError::IoError(io::ErrorKind::TimedOut.into());
                    Err(ReplyError::ConnectionError(timeout).into())
                },
                || {
                    assert!(held.get());
                    attempted.set(true);
                    if cleanup.is_ok() {
                        held.set(false);
                    }
                    cleanup
                },
                || {
                    disconnected.set(true);
                    held.set(false);
                },
            );
            assert!(
                attempted.get(),
                "ungrab must be checked after a stalled reply"
            );
            assert_eq!(disconnected.get(), cleanup.is_err());
            assert!(!held.get());
            assert_eq!(result, cleanup.and(Err(Error::Connection)));
        }
    }

    #[test]
    fn keyboard_map_bytes_distinguish_symbols_and_modifiers_but_not_reply_identity() {
        let mut reply = xkb::GetMapReply {
            device_id: 3,
            sequence: 4,
            length: 0,
            min_key_code: 38,
            max_key_code: 38,
            first_type: 0,
            n_types: 0,
            total_types: 0,
            first_key_sym: 38,
            n_key_syms: 1,
            total_syms: 2,
            first_key_action: 0,
            n_key_actions: 0,
            total_actions: 0,
            first_key_behavior: 0,
            n_key_behaviors: 0,
            total_key_behaviors: 0,
            first_key_explicit: 0,
            n_key_explicit: 0,
            total_key_explicit: 0,
            first_mod_map_key: 38,
            n_mod_map_keys: 1,
            total_mod_map_keys: 1,
            first_v_mod_map_key: 0,
            n_v_mod_map_keys: 0,
            total_v_mod_map_keys: 0,
            virtual_mods: xkb::VMod::default(),
            map: xkb::GetMapMap {
                syms_rtrn: Some(vec![xkb::KeySymMap {
                    kt_index: [0; 4],
                    group_info: 1,
                    width: 2,
                    syms: vec![u32::from(b'a'), u32::from(b'A')],
                }]),
                modmap_rtrn: Some(vec![xkb::KeyModMap {
                    keycode: 38,
                    mods: xproto::ModMask::SHIFT,
                }]),
                ..Default::default()
            },
        };
        let planned = keyboard_map_bytes(&reply);
        reply.device_id = 5;
        reply.sequence = 120;
        assert_eq!(keyboard_map_bytes(&reply), planned);
        reply.map.syms_rtrn.as_mut().unwrap()[0].syms[1] = u32::from(b'Z');
        assert_ne!(keyboard_map_bytes(&reply), planned);
        reply.map.syms_rtrn.as_mut().unwrap()[0].syms[1] = u32::from(b'A');
        reply.map.modmap_rtrn.as_mut().unwrap()[0].mods = xproto::ModMask::CONTROL;
        assert_ne!(keyboard_map_bytes(&reply), planned);
    }

    #[test]
    #[ignore = "ci: x11 no-record"]
    fn xvfb_without_record_extension_cannot_open_recorder() {
        let display = std::env::var("DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY");
        let server =
            ProvenX11Server::for_fixture(&display, authority.as_deref().map(Path::new)).unwrap();
        let x = Connection::open_proven(&server).unwrap();
        assert!(
            !x.wire
                .query_extension(b"RECORD")
                .unwrap()
                .reply()
                .unwrap()
                .present
        );
        assert!(x.button_recorder().is_err());
        // Xvfb's -extension RECORD switch also disables XTEST.
        assert!(!x.xtest_available());
    }

    #[test]
    #[ignore = "ci: x11"]
    fn xvfb_passive_key_probe_clears_activated_core_and_xi_grabs() {
        let display = std::env::var("DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY");
        let server =
            ProvenX11Server::for_fixture(&display, authority.as_deref().map(Path::new)).unwrap();
        let open = || Connection::open_proven(&server).unwrap();
        let probe = open();
        let peer = open();
        let key = 38;
        let keyboard = peer.begin_input_observation().unwrap().keyboard_master;
        let mode = xproto::GrabMode::ASYNC;
        for xi in [false, true] {
            let grab_status = || {
                if xi {
                    peer.wire
                        .xinput_xi_grab_device(
                            peer.root(),
                            x11rb::CURRENT_TIME,
                            x11rb::NONE,
                            keyboard,
                            mode,
                            mode,
                            xinput::GrabOwner::NO_OWNER,
                            &[u32::from(xinput::XIEventMask::KEY_PRESS)],
                        )
                        .unwrap()
                        .reply()
                        .unwrap()
                        .status
                } else {
                    peer.wire
                        .grab_keyboard(false, peer.root(), x11rb::CURRENT_TIME, mode, mode)
                        .unwrap()
                        .reply()
                        .unwrap()
                        .status
                }
            };
            let activate = || {
                peer.post_key(key, true)?;
                assert_eq!(grab_status(), xproto::GrabStatus::ALREADY_GRABBED);
                Ok(())
            };
            if xi {
                probe
                    .probe_xi_passive_key(probe.root(), key, 0, activate)
                    .unwrap();
            } else {
                probe
                    .probe_core_passive_key(probe.root(), key, 0, activate)
                    .unwrap();
            }
            let status = grab_status();
            peer.post_key(key, false).unwrap();
            assert_eq!(status, xproto::GrabStatus::SUCCESS, "xi={xi}");
            if xi {
                peer.wire
                    .xinput_xi_ungrab_device(x11rb::CURRENT_TIME, keyboard)
                    .unwrap()
                    .check()
                    .unwrap();
            } else {
                peer.wire
                    .ungrab_keyboard(x11rb::CURRENT_TIME)
                    .unwrap()
                    .check()
                    .unwrap();
            }
        }
    }

    #[test]
    #[ignore = "ci: x11"]
    fn xvfb_relative_marker_is_observed_without_moving_pointer() {
        let display = std::env::var("DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY");
        let server =
            ProvenX11Server::for_fixture(&display, authority.as_deref().map(Path::new)).unwrap();
        let x = Connection::open_proven(&server).unwrap();
        assert!(x.xtest_available());
        x.select_raw_input().unwrap();
        let pointer = || {
            let p = x.wire.query_pointer(x.root()).unwrap().reply().unwrap();
            (p.root_x, p.root_y)
        };
        let before = pointer();
        x.post_relative_marker().unwrap();
        let after = pointer();
        assert_eq!(before, after);
        assert!(matches!(
            x.wire.poll_for_event().unwrap(),
            Some(Event::XinputRawMotion(_)),
        ));

        // Also prove the wire event carries the exact source and zero raw
        // delta required by the production filter on a fresh connection.
        let server =
            ProvenX11Server::for_fixture(&display, authority.as_deref().map(Path::new)).unwrap();
        let observer = Connection::open_proven(&server).unwrap();
        assert!(observer.xtest_available());
        let devices = observer.begin_input_observation().unwrap();
        assert!(devices.has_physical_slave);
        observer.post_relative_marker().unwrap();
        assert!(observer
            .drain_input()
            .unwrap()
            .iter().any(|reading| matches!(reading, InputReading::Raw(source, RawInput::Motion(0, 0), _) if *source == devices.pointer)));
    }

    #[test]
    #[ignore = "ci: x11"]
    fn xvfb_keyboard_notify_reports_xkb_set_map_after_only_xtest_fake_input() {
        let display = std::env::var("DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY");
        let server =
            ProvenX11Server::for_fixture(&display, authority.as_deref().map(Path::new)).unwrap();
        let observer = Connection::open_proven(&server).unwrap();
        assert!(observer.xtest_available());
        let devices = observer.begin_input_observation().unwrap();
        let state = observer.keyboard_state().unwrap();
        let map = observer.keyboard_map().unwrap();
        let shift = map
            .codes()
            .find(|&code| {
                map.level(code, state.group, 0)
                    .is_some_and(|l| l.keysym == 0xffe1)
            })
            .unwrap();
        let level = map.level(shift, state.group, 0).unwrap();
        assert_eq!(level.sets_modifiers, Some(1));
        let opcode = |name| {
            observer
                .wire
                .query_extension(name)
                .unwrap()
                .reply()
                .unwrap()
                .major_opcode
        };
        let xtest = opcode(b"XTEST");
        let xkb = opcode(b"XKEYBOARD");
        let before = observer.sync_sequence().unwrap();
        assert!(observer.wire.poll_for_event().unwrap().is_none());
        // There is exactly one request after that barrier before the observed
        // transition. Its request number is that of the XTEST FakeInput.
        let request = observer
            .wire
            .xtest_fake_input(xproto::KEY_PRESS_EVENT, shift, 0, x11rb::NONE, 0, 0, 0)
            .unwrap();
        let posted = request.sequence_number();
        assert_eq!(posted, before + 1);
        request.check().unwrap();
        let after = observer.keyboard_state().unwrap();
        observer.check().unwrap();
        let mut events = Vec::new();
        while let Some(event) = observer.wire.poll_for_event().unwrap() {
            events.push(event);
        }
        observer.post_key(shift, false).unwrap();
        assert_eq!(
            after,
            KeyboardState {
                base: 1,
                effective: 1,
                ..state
            },
            "{events:?}"
        );
        let notices: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::XkbNewKeyboardNotify(n) => {
                    Some((n.sequence, n.request_major, n.request_minor))
                }
                _ => None,
            })
            .collect();
        assert_ne!(xtest, xkb);
        assert_eq!(
            notices,
            [(posted as u16, xkb, 9)],
            "XTEST={xtest}, XKEYBOARD={xkb}"
        );
        assert!(events.iter().any(|event| matches!(event, Event::XinputRawKeyPress(e) if e.sourceid == devices.keyboard && e.detail == u32::from(shift))));
    }

    #[cfg(feature = "x11-test-support")]
    #[test]
    #[ignore = "ci: x11"]
    fn drawing_that_the_server_put_off_comes_before_the_returned_number() {
        let display = std::env::var("DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY");
        let server =
            ProvenX11Server::for_fixture(&display, authority.as_deref().map(Path::new)).unwrap();
        let x = Connection::open_proven(&server).unwrap();
        let desktop = fixture::Desktop::open(&display);
        let (frame, client) = desktop.windows();
        // Clients that always have a request waiting keep the server from its block handlers.
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let busy: Vec<_> = (0..3)
            .map(|_| {
                let (other, _) = x11rb::connect(Some(&display)).unwrap();
                let done = std::sync::Arc::clone(&done);
                std::thread::spawn(move || {
                    while !done.load(Ordering::Relaxed) {
                        let batch: Vec<_> =
                            (0..64).map(|_| other.get_input_focus().unwrap()).collect();
                        batch.into_iter().for_each(|one| {
                            one.reply().unwrap();
                        });
                    }
                })
            })
            .collect();
        let mut late = Vec::new();
        for round in 0..200 {
            let damage = x.damage(client).unwrap();
            let redirect = x.redirect_automatic(frame).unwrap();
            let from = x.after_deferred_drawing().unwrap().unwrap();
            std::thread::sleep(Duration::from_millis(5));
            x.check().unwrap();
            while let Some(event) = x.poll_event().unwrap() {
                if let Reading::Damaged { sequence, rect, .. } = event {
                    if sequence >= from {
                        late.push((round, sequence, from, rect));
                    }
                }
            }
            drop((redirect, damage));
        }
        done.store(true, Ordering::Relaxed);
        busy.into_iter().for_each(|one| one.join().unwrap());
        assert!(
            late.is_empty(),
            "{} of 200: {:?}",
            late.len(),
            &late[..late.len().min(5)]
        );
    }

    fn entry(family: u16, address: &[u8], display: &[u8], secret: u8) -> Vec<u8> {
        let mut bytes = family.to_be_bytes().to_vec();
        for field in [address, display, MIT_COOKIE, &[secret; 16]] {
            bytes.extend((field.len() as u16).to_be_bytes());
            bytes.extend(field);
        }
        bytes
    }

    #[test]
    fn local_display_and_authority_do_not_accept_a_different_endpoint() {
        use super::server::local_display;

        assert_eq!(local_display(":6.2"), Some((6, 2)));
        assert_eq!(local_display("unix/:6"), Some((6, 0)));
        for remote in ["host:6", "localhost:6.0", "tcp/:6", "::6", ":-1"] {
            assert_eq!(local_display(remote), None);
        }
        let mut auth = entry(256, b"other-host", b"6", 1);
        auth.extend(entry(256, b"host", b"7", 2));
        assert!(find_cookie(&auth, Family::from(256), b"host", 6).is_none());
        auth.extend(entry(65535, b"", b"6", 3));
        auth.extend(entry(256, b"host", b"6", 4));
        assert_eq!(
            find_cookie(&auth, Family::from(256), b"host", 6),
            Some(vec![4; 16])
        );
        let malformed = &auth[auth.len() - 3..];
        assert!(find_cookie(malformed, Family::from(256), b"host", 6).is_none());
    }

    #[test]
    fn resampler_rejects_malformed_or_unbounded_images() {
        for (pixels, src, dst) in [
            (&[0; 15][..], (2, 2), (1, 1)),
            (&[][..], (u32::MAX, 2), (1, 1)),
            (&[0; 16][..], (2, 2), (3, 3)),
            (&[0; 16][..], (2, 2), (0, 2)),
        ] {
            assert_eq!(encode_bgra_jpeg(pixels, src, dst), Err(Error::Unreadable));
        }
        let jpeg = encode_bgra_jpeg(&[0x60; 64], (4, 4), (2, 2)).unwrap();
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
        let sof = jpeg.windows(2).position(|m| m == [0xff, 0xc0]).unwrap();
        assert_eq!(&jpeg[sof + 5..sof + 9], &[0, 2, 0, 2]);
    }
}
