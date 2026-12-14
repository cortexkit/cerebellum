use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};

use super::{
    bracket_scope, check_request_deadline, pointer_release_active, pointer_release_wire,
    ButtonCapture, Connection, Error, GrabScope, IoLimit, IoScope, IO_LIMIT,
    READ_REQUEST_WRITE_GRACE,
};

impl Connection {
    /// Reserve optional catcher resources under the pre-down deadline, before
    /// the caller observes the target one last time and commits the down.
    ///
    /// Also record the master pointer the down will go through. Core XTEST
    /// input from this client uses its ClientPointer while it holds no core
    /// grab, and the route guard keeps this connection's grab probes out
    /// until the down has been sent. A busy route leaves the press unusable.
    pub fn prepare_pointer_press(&self, button: u8) -> PreparedPointerPress<'_> {
        let route = (!pointer_release_active())
            .then(|| PointerRoute::try_enter(self))
            .flatten();
        let posting_master = route
            .as_ref()
            .and_then(|_| self.resolve_client_pointer().ok());
        let catcher_id = (|| -> Result<u32, Error> {
            if pointer_release_active() {
                return Err(Error::Connection);
            }
            check_request_deadline()?;
            #[cfg(test)]
            if tests::skip_preparation() {
                return Err(Error::Unreadable);
            }
            // XISelectEvents must not discover the XInput opcode during the
            // release. Allocating here can also refill a depleted XID range.
            self.wire
                .extension_information(xinput::X11_EXTENSION_NAME)?
                .ok_or(Error::Unreadable)?;
            check_request_deadline()?;
            Ok(self.wire.generate_id()?)
        })()
        .ok();
        PreparedPointerPress {
            connection: self,
            button,
            catcher_id,
            posting_master,
            route,
        }
    }

    /// This client's ClientPointer, after asking X to assign one if the
    /// client has none yet. Without a core grab, Xorg's PickPointer gives a
    /// client without a ClientPointer the first master pointer and keeps
    /// it; QueryPointer is a core request that goes through PickPointer.
    fn resolve_client_pointer(&self) -> Result<u16, Error> {
        #[cfg(test)]
        if tests::fail_client_pointer() {
            return Err(Error::Unreadable);
        }
        if let Some(master) = self.client_pointer()? {
            return Ok(master);
        }
        check_request_deadline()?;
        self.wire.query_pointer(self.root())?.reply()?;
        self.client_pointer()?.ok_or(Error::Unreadable)
    }

    fn client_pointer(&self) -> Result<Option<u16>, Error> {
        check_request_deadline()?;
        let reply = self
            .wire
            .xinput_xi_get_client_pointer(x11rb::NONE)?
            .reply()?;
        Ok(reply.set.then_some(reply.deviceid))
    }

    /// Whether a read inside the release setup shows this client's
    /// ClientPointer unset or naming a master other than `master`.
    fn client_pointer_moved(&self, master: Option<u16>) -> bool {
        let Some(master) = master else {
            return false;
        };
        let read = check_request_deadline()
            .and_then(|()| {
                self.release_write(|| Ok(self.wire.xinput_xi_get_client_pointer(x11rb::NONE)?))
            })
            .and_then(|request| Ok(request.reply()?));
        read.is_ok_and(|reply| !reply.set || reply.deviceid != master)
    }

    pub fn grab_server(&self) -> Result<ServerGrab<'_>, Error> {
        check_request_deadline()?;
        // Arm cleanup before waiting for the reply: a failed round trip does
        // not say whether the server already processed GrabServer.
        let grab = ServerGrab::arm(self);
        grab.confirm()?;
        Ok(grab)
    }

    /// Attempt a down, recording its debt before the request can reach X11.
    /// A refusal before the attempt leaves `debt` empty.
    pub fn post_pointer_press<'a>(
        &'a self,
        prepared: PreparedPointerPress<'a>,
        debt: &mut Option<PointerRelease<'a>>,
    ) -> Result<(), Error> {
        if debt.is_some() || pointer_release_active() || !std::ptr::eq(self, prepared.connection) {
            return Err(Error::Connection);
        }
        check_request_deadline()?;
        if prepared.route.is_none() || prepared.posting_master.is_none() {
            // Without the master the down would use, neither its up nor a
            // fallback could be checked against a moved ClientPointer.
            return Err(Error::Unreadable);
        }
        *debt = Some(PointerRelease {
            connection: self,
            button: prepared.button,
            catcher_id: prepared.catcher_id,
            posting_master: prepared.posting_master,
            owed: true,
            allowance_spent: false,
        });
        // `prepared` still holds the route guard until the down returns.
        self.fake_pointer_button(prepared.button, true)
    }

    /// Send the one plain up a spent, still-owed debt may get once the
    /// caller has seen its button held on the master recorded with the down.
    ///
    /// The up is sent only while this client's ClientPointer still names
    /// that master. If the master was never recorded, cannot be read, or
    /// another client has moved this client to a different master, the up
    /// would reach the wrong pointer, so nothing is sent.
    pub fn post_owed_fallback_release(&self, debt: &PointerRelease<'_>) -> Result<(), Error> {
        if !std::ptr::eq(self, debt.connection) || !debt.owed || !debt.allowance_spent {
            return Err(Error::Connection);
        }
        let master = debt.posting_master.ok_or(Error::Unreadable)?;
        let _route = PointerRoute::try_enter(self).ok_or(Error::Unreadable)?;
        if self.client_pointer()? != Some(master) {
            return Err(Error::Unreadable);
        }
        // Another X client of the same user can still change this client's
        // ClientPointer between the read above and the up. That is part of
        // the accepted residual risk from same-user X clients: such a client
        // can already inject or redirect input on this display.
        self.post_pointer_button(debt.button, false)
    }

    pub(super) fn release_write<T>(
        &self,
        send: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        let drain =
            pointer_release_wire().is_some_and(|wire| std::ptr::eq(wire, self.wire.stream()));
        let _writing = drain.then(|| IoScope::enter(IoLimit::DrainReleaseWrite));
        let value = send()?;
        if drain {
            // x11rb can buffer a request until .reply(). Flush here so read
            // drain ends before we check the reply under the setup deadline.
            self.wire.flush()?;
        }
        Ok(value)
    }

    /// Pair an already posted (or possibly posted) down. If the temporary
    /// window for trapping misrouted releases cannot be placed, send the up
    /// anyway and return no catcher ID.
    ///
    /// If this client's ClientPointer is known to have moved away from the
    /// master the down went through, send nothing: the up would release the
    /// other master and leave the down held. The debt stays owed and the
    /// result is an error, so the caller reports the release as unknown.
    pub fn release_pointer_button(
        &self,
        debt: &mut PointerRelease<'_>,
        capture: &mut Option<ButtonCapture<'_>>,
    ) -> Result<Option<u32>, Error> {
        if debt.allowance_spent || !std::ptr::eq(self, debt.connection) || pointer_release_active()
        {
            return Err(Error::Connection);
        }
        debt.allowance_spent = true;
        // A capture controlled by another connection cannot prove this release.
        // Drop it after the transaction so it cannot write during the grab.
        let _foreign_capture = if capture
            .as_ref()
            .is_some_and(|capture| !capture.controlled_by(self))
        {
            capture.take()
        } else {
            None
        };
        let _release = IoScope::enter(IoLimit::PointerRelease(self.wire.stream()));
        // Give the up and teardown their own time even if trying to contain
        // the up uses the entire setup allowance. The armed grab stays on
        // this wire until after the up, even if its check did not come back.
        let setup_end = std::time::Instant::now() + IO_LIMIT;
        let cleanup_end = setup_end + READ_REQUEST_WRITE_GRACE + IO_LIMIT;
        let _cleanup = bracket_scope(cleanup_end);
        // Setup expiry stops new optional requests. In-flight writes and
        // teardown use the hard bound: losing the wire would prevent the up.
        let _finish = IoScope::enter(IoLimit::FinishWrite(cleanup_end));
        // Hold the route through the up so no grab probe on this connection
        // can redirect it. A busy route only skips the master check below.
        let route = PointerRoute::try_enter(self);
        // Without a reserved catcher ID, nothing can contain the up, so no
        // server grab is taken either: the owed up goes out uncontained and
        // ungrabbed, and the caller gets no catcher ID.
        let grab = debt.catcher_id.map(|_| ServerGrab::arm(self));
        let (moved, catcher) = {
            let _setup = bracket_scope(setup_end);
            let confirmed = grab.as_ref().is_some_and(|grab| grab.confirm().is_ok());
            // With a confirmed grab, no other client can move the
            // ClientPointer between this read and the up. Without one, a
            // move in that interval is part of the documented same-user X
            // client residual. A read that fails, or that can't be sent before
            // the setup cutoff, is not a known move, so the owed up still goes
            // out. A reply that decodes to another master withholds the up even
            // if it arrives after the cutoff: it is positive evidence of a move.
            let moved = route.is_some() && self.client_pointer_moved(debt.posting_master);
            let catcher = grab
                .as_ref()
                .filter(|_| confirmed && !moved)
                .zip(debt.catcher_id)
                .and_then(|(grab, id)| grab.release_window_with_id(id).ok())
                .map(|window| {
                    let placed = check_request_deadline()
                        .and_then(|()| self.root_pointer())
                        .and_then(|(_, child)| {
                            #[cfg(test)]
                            tests::expire_catcher_reply(child == window.id());
                            // The reply may be handled after the setup
                            // cutoff even though the read began before it.
                            check_request_deadline().map(|()| child == window.id())
                        })
                        .unwrap_or(false);
                    (window, placed)
                });
            (moved, catcher)
        };
        if moved {
            return Err(Error::Unreadable);
        }
        // A mapped but unverified window must be removed before the fallback
        // up, and its teardown must not run under the shorter setup deadline.
        let catcher = catcher.and_then(|(window, placed)| placed.then_some(window));
        check_request_deadline()?;
        self.fake_pointer_button(debt.button, false)?;
        debt.owed = false;
        if capture
            .as_mut()
            .is_some_and(|capture| capture.stop().is_err())
        {
            *capture = None;
        }
        Ok(catcher.map(|window| window.id()))
    }
}

/// A pre-down reservation bound to one connection and button.
pub struct PreparedPointerPress<'a> {
    connection: &'a Connection,
    button: u8,
    catcher_id: Option<u32>,
    posting_master: Option<u16>,
    route: Option<PointerRoute<'a>>,
}

impl PreparedPointerPress<'_> {
    pub fn button(&self) -> u8 {
        self.button
    }

    /// The ClientPointer read before the down, if one could be read.
    pub fn posting_master(&self) -> Option<u16> {
        self.posting_master
    }
}

/// Exclusive use of one connection's pointer routing.
///
/// Xorg sends this client's core XTEST pointer input through the master of
/// a core grab the client holds, and otherwise through its ClientPointer.
/// The guard is held by every grab probe on the connection (including the
/// keyboard passive-key batch), and by a down, the first owed up or a
/// fallback up from reading the ClientPointer until the event is sent, so
/// the master read is the one the event uses. A busy guard refuses a probe,
/// a down or a fallback; it never waits. The first owed up still goes out
/// without the guard, unchecked.
pub(super) struct PointerRoute<'a>(&'a std::sync::atomic::AtomicBool);

impl<'a> PointerRoute<'a> {
    pub(super) fn try_enter(x: &'a Connection) -> Option<Self> {
        use std::sync::atomic::Ordering;
        x.pointer_route
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(&x.pointer_route))
    }
}

impl Drop for PointerRoute<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// A pending button-up bound to the exact connection and button of its down.
#[must_use = "a down that may have been sent must be paired with an up"]
pub struct PointerRelease<'a> {
    connection: &'a Connection,
    button: u8,
    catcher_id: Option<u32>,
    posting_master: Option<u16>,
    owed: bool,
    allowance_spent: bool,
}

impl PointerRelease<'_> {
    pub fn button(&self) -> u8 {
        self.button
    }

    /// The master pointer the down was sent through, if it was read.
    pub fn posting_master(&self) -> Option<u16> {
        self.posting_master
    }

    pub fn is_owed(&self) -> bool {
        self.owed
    }

    pub fn allowance_spent(&self) -> bool {
        self.allowance_spent
    }
}

#[cfg(feature = "x11-test-support")]
impl Drop for PointerRelease<'_> {
    fn drop(&mut self) {
        if self.owed {
            if let Ok(mut probe) = self.connection.button_probe.lock() {
                probe.abandoned_releases += 1;
            }
        }
    }
}

pub struct ServerGrab<'a> {
    x: &'a Connection,
    _scope: GrabScope<'a>,
    #[cfg(feature = "x11-test-support")]
    started: std::time::Instant,
}

impl ServerGrab<'_> {
    fn arm(x: &Connection) -> ServerGrab<'_> {
        ServerGrab {
            x,
            _scope: x.grab_scope(),
            #[cfg(feature = "x11-test-support")]
            started: std::time::Instant::now(),
        }
    }

    fn confirm(&self) -> Result<(), Error> {
        check_request_deadline()?;
        let request = self.x.release_write(|| Ok(self.x.wire.grab_server()?))?;
        #[cfg(test)]
        tests::expire_grab_check(self.x);
        self.fence_setup()?;
        request.check()?;
        #[cfg(feature = "x11-test-support")]
        {
            let hook = self.x.button_probe.lock().unwrap().after_grab.take();
            if let Some(hook) = hook {
                hook();
            }
        }
        Ok(())
    }

    fn fence_setup(&self) -> Result<(), Error> {
        if pointer_release_active() {
            // x11rb's void-cookie check can send a new sync request. Admit
            // that fence under the setup deadline, not the write allowance.
            // Once its reply is read, the earlier cookies need no new fence.
            check_request_deadline()?;
            self.x
                .release_write(|| Ok(self.x.wire.get_input_focus()?))?
                .reply()?;
            check_request_deadline()?;
        }
        Ok(())
    }

    pub fn release_window(&self) -> Result<ReleaseWindow<'_>, Error> {
        if pointer_release_active() {
            return Err(Error::Connection);
        }
        check_request_deadline()?;
        let id = self.x.wire.generate_id()?;
        self.release_window_with_id(id)
    }

    fn release_window_with_id(&self, id: u32) -> Result<ReleaseWindow<'_>, Error> {
        check_request_deadline()?;
        let x = self.x;
        #[cfg(feature = "x11-test-support")]
        if std::mem::take(&mut x.button_probe.lock().unwrap().fail_catcher) {
            return Err(Error::Unreadable);
        }
        let root = x.root();
        // RandR can resize the root after the connection's setup reply.
        let geometry = x
            .release_write(|| Ok(x.wire.get_geometry(root)?))?
            .reply()?;
        check_request_deadline()?;
        let (create, window) = x.release_write(|| {
            let create = x.wire.create_window(
                0,
                id,
                root,
                0,
                0,
                geometry.width,
                geometry.height,
                0,
                xproto::WindowClass::INPUT_ONLY,
                x11rb::COPY_FROM_PARENT,
                &xproto::CreateWindowAux::new()
                    .override_redirect(1)
                    .event_mask(xproto::EventMask::BUTTON_RELEASE)
                    .do_not_propogate_mask(xproto::EventMask::BUTTON_RELEASE),
            )?;
            Ok((create, ReleaseWindow { x, id }))
        })?;
        check_request_deadline()?;
        let select = x.release_write(|| {
            Ok(x.wire.xinput_xi_select_events(
                id,
                &[xinput::EventMask {
                    deviceid: u16::from(xinput::Device::ALL_MASTER),
                    mask: vec![xinput::XIEventMask::BUTTON_RELEASE],
                }],
            )?)
        })?;
        check_request_deadline()?;
        let map = x.release_write(|| Ok(x.wire.map_window(id)?))?;
        check_request_deadline()?;
        let configure = x.release_write(|| {
            Ok(x.wire.configure_window(
                id,
                &xproto::ConfigureWindowAux::new().stack_mode(xproto::StackMode::ABOVE),
            )?)
        })?;
        self.fence_setup()?;
        for request in [configure, map, select, create] {
            check_request_deadline()?;
            request.check()?;
        }
        #[cfg(feature = "x11-test-support")]
        {
            let hook = {
                let mut probe = x.button_probe.lock().unwrap();
                probe.watch_window(id);
                probe.after_map.take()
            };
            if let Some(hook) = hook {
                hook(x);
            }
        }
        Ok(window)
    }
}

impl Drop for ServerGrab<'_> {
    fn drop(&mut self) {
        let wire = &self.x.wire;
        let ungrab = || -> Result<(), Error> {
            wire.ungrab_server()?.check()?;
            Ok(())
        };
        if ungrab().is_err() {
            // Disconnect rather than leave a server-wide grab behind when
            // the connection cannot complete UngrabServer.
            self.x.disconnect();
        }
        #[cfg(feature = "x11-test-support")]
        if let Ok(mut probe) = self.x.button_probe.lock() {
            probe.record_duration(self.started.elapsed());
        }
    }
}

pub struct ReleaseWindow<'a> {
    x: &'a Connection,
    id: u32,
}

impl ReleaseWindow<'_> {
    pub fn id(&self) -> u32 {
        self.id
    }
}

impl Drop for ReleaseWindow<'_> {
    fn drop(&mut self) {
        // Both requests precede UngrabServer, including on unwind paths.
        let _ = self.x.release_write(|| {
            if let Ok(cookie) = self.x.wire.unmap_window(self.id) {
                cookie.ignore_error();
            }
            if let Ok(cookie) = self.x.wire.destroy_window(self.id) {
                cookie.ignore_error();
            }
            Ok(())
        });
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::x11::{check_deadline, current_deadline, ProvenX11Server};
    use std::{
        cell::{Cell, RefCell},
        path::Path,
        time::{Duration, Instant},
    };

    thread_local! {
        static DOWN_CHECK: RefCell<Option<Connection>> = const { RefCell::new(None) };
        static EXPIRE_GRAB_CHECK: Cell<bool> = const { Cell::new(false) };
        static STALL_LATE_SETUP_WRITE: Cell<bool> = const { Cell::new(false) };
        static SMALL_XID_RANGE: Cell<bool> = const { Cell::new(false) };
        static WATCH_XID_LOOKUP: Cell<bool> = const { Cell::new(false) };
        static WAITING_FOR_XID_REPLY: Cell<bool> = const { Cell::new(false) };
        static SAW_XID_LOOKUP: Cell<bool> = const { Cell::new(false) };
        static SKIP_PREPARATION: Cell<bool> = const { Cell::new(false) };
        static WRITE_PRESSURE: Cell<WritePressure> = const { Cell::new(WritePressure::Off) };
        static PRESSURE_REPLY_SEQUENCE: Cell<[u8; 2]> = const { Cell::new([0; 2]) };
        static EXPIRE_CATCHER_REPLY: Cell<bool> = const { Cell::new(false) };
        static FAIL_CLIENT_POINTER: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn fail_client_pointer() -> bool {
        FAIL_CLIENT_POINTER.replace(false)
    }

    pub(super) fn expire_catcher_reply(matched: bool) {
        if EXPIRE_CATCHER_REPLY.replace(false) {
            assert!(
                matched,
                "fixture did not get a reply naming the mapped catcher"
            );
            let resume = current_deadline().unwrap() + Duration::from_millis(5);
            std::thread::sleep(resume.saturating_duration_since(Instant::now()));
            assert!(Instant::now() >= resume);
        }
    }

    pub(super) fn skip_preparation() -> bool {
        SKIP_PREPARATION.replace(false)
    }

    #[derive(PartialEq, Copy, Clone)]
    enum WritePressure {
        Off,
        Armed,
        Blocked,
        Drained,
    }

    pub(in crate::x11) fn shrink_initial_xid_range(
        wire: x11rb::rust_connection::RustConnection<super::super::BoundedStream>,
    ) -> Result<x11rb::rust_connection::RustConnection<super::super::BoundedStream>, Error> {
        if !SMALL_XID_RANGE.replace(false) {
            return Ok(wire);
        }
        use super::super::{BoundedStream, DefaultStream};
        use std::os::{fd::AsFd, unix::net::UnixStream};
        use x11rb::rust_connection::RustConnection;
        let mut setup = wire.setup().clone();
        // The real server assigned this bit. Expose just two IDs to x11rb
        // so the test can force a real refill without churning X resources.
        setup.resource_id_mask &= setup.resource_id_mask.wrapping_neg();
        assert_eq!(setup.resource_id_mask, 1);
        let fd = wire.stream().0.as_fd().try_clone_to_owned().unwrap();
        let (stream, _) = DefaultStream::from_unix_stream(UnixStream::from(fd)).unwrap();
        Ok(RustConnection::for_connected_stream(BoundedStream::from(stream), setup).unwrap())
    }

    pub(in crate::x11) fn test_release_write(
        mut bytes: impl Iterator<Item = u8>,
    ) -> std::io::Result<()> {
        let opcode = bytes.next();
        if opcode == Some(xproto::QUERY_EXTENSION_REQUEST)
            && WATCH_XID_LOOKUP.get()
            && bytes.skip(7).take(7).eq(b"XC-MISC".iter().copied())
        {
            SAW_XID_LOOKUP.set(true);
            WAITING_FOR_XID_REPLY.set(pointer_release_active());
        }
        if opcode == Some(xproto::GET_GEOMETRY_REQUEST)
            && WRITE_PRESSURE.get() == WritePressure::Armed
        {
            let resume = current_deadline().unwrap() + Duration::from_millis(5);
            std::thread::sleep(resume.saturating_duration_since(Instant::now()));
            WRITE_PRESSURE.set(WritePressure::Blocked);
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        Ok(())
    }

    pub(in crate::x11) fn watch_xid_lookup_reply(bytes: &[u8]) {
        if bytes.len() >= 32 && bytes[0] == 1 && WRITE_PRESSURE.get() == WritePressure::Armed {
            PRESSURE_REPLY_SEQUENCE.set([bytes[2], bytes[3]]);
        }
        if bytes.first() == Some(&1) && WAITING_FOR_XID_REPLY.replace(false) {
            let resume = current_deadline().unwrap() + Duration::from_millis(5);
            std::thread::sleep(resume.saturating_duration_since(Instant::now()));
            STALL_LATE_SETUP_WRITE.set(true);
        }
    }

    pub(in crate::x11) fn drain_test_packet(buf: &mut [u8]) -> bool {
        if WRITE_PRESSURE.get() != WritePressure::Blocked {
            return false;
        }
        buf[..32].fill(0);
        buf[0] = xproto::NO_EXPOSURE_EVENT;
        buf[2..4].copy_from_slice(&PRESSURE_REPLY_SEQUENCE.get());
        WRITE_PRESSURE.set(WritePressure::Drained);
        true
    }

    pub(super) fn expire_grab_check(x: &Connection) {
        if EXPIRE_GRAB_CHECK.replace(false) {
            x.wire.flush().unwrap();
            let resume = current_deadline().unwrap() + Duration::from_millis(5);
            std::thread::sleep(resume.saturating_duration_since(Instant::now()));
            STALL_LATE_SETUP_WRITE.set(true);
        }
    }

    pub(in crate::x11) fn stall_expired_setup_write() -> bool {
        check_deadline().is_err()
            && (STALL_LATE_SETUP_WRITE.replace(false)
                || WRITE_PRESSURE.get() == WritePressure::Blocked)
    }

    pub(in crate::x11) fn expire_down_check(x: &Connection, down: bool) -> Option<IoScope> {
        if !down {
            return None;
        }
        let peer = DOWN_CHECK.with_borrow_mut(Option::take)?;
        // Put both requests on the wire before expiring only the check's
        // reply. The independent client's button state proves the down ran.
        let fence = x.wire.get_input_focus().unwrap();
        x.wire.flush().unwrap();
        let end = Instant::now() + IO_LIMIT;
        while !button_down(&peer) {
            assert!(Instant::now() < end, "server never processed the down");
            std::thread::sleep(Duration::from_millis(1));
        }
        fence.discard_reply_and_errors();
        Some(bracket_scope(Instant::now()))
    }

    fn wires() -> (Connection, Connection) {
        let display = std::env::var("DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY");
        let server =
            ProvenX11Server::for_fixture(&display, authority.as_deref().map(Path::new)).unwrap();
        let x = Connection::open_proven(&server).unwrap();
        let peer = x.reopen_proven().unwrap();
        (x, peer)
    }

    fn button_down(peer: &Connection) -> bool {
        peer.all_master_pointer_buttons()
            .unwrap()
            .iter()
            .any(|(_, mask)| mask[0] & (1 << 1) != 0)
    }

    /// Masters on which button 1 reads as held, from an independent client.
    #[cfg(feature = "x11-test-support")]
    fn masters_holding_button_1(peer: &Connection) -> Vec<u16> {
        peer.all_master_pointer_buttons()
            .unwrap()
            .into_iter()
            .filter(|(_, mask)| mask[0] & (1 << 1) != 0)
            .map(|(master, _)| master)
            .collect()
    }

    #[test]
    #[cfg(feature = "x11-test-support")]
    #[ignore = "requires isolated Xvfb with XI2"]
    fn xvfb_busy_pointer_route_refuses_probe_down_and_fallback() {
        use crate::x11::fixture::button::withhold_next_release;

        let (x, peer) = wires();
        let mut debt = None;
        x.post_pointer_press(x.prepare_pointer_press(1), &mut debt)
            .unwrap();
        let mut debt = debt.unwrap();
        let master = debt.posting_master().expect("down recorded no master");
        withhold_next_release(&x);
        assert!(x.release_pointer_button(&mut debt, &mut None).is_err());
        assert!(debt.is_owed() && debt.allowance_spent());
        assert_eq!(masters_holding_button_1(&peer), [master]);
        let keyboard_master = x
            .wire
            .xinput_xi_query_device(xinput::Device::ALL_MASTER)
            .unwrap()
            .reply()
            .unwrap()
            .infos
            .into_iter()
            .find(|info| info.type_ == xinput::DeviceType::MASTER_KEYBOARD)
            .unwrap()
            .deviceid;
        // XKB requests need the extension negotiated on this wire first.
        {
            use x11rb::protocol::xkb::ConnectionExt as _;
            assert!(
                x.wire
                    .xkb_use_extension(1, 0)
                    .unwrap()
                    .reply()
                    .unwrap()
                    .supported
            );
        }

        let refuse_all = |holder: &str| {
            assert_eq!(
                x.probe_active_pointer(),
                Err(Error::Unreadable),
                "grab probe ran while {holder} held the route"
            );
            assert_eq!(
                x.post_owed_fallback_release(&debt),
                Err(Error::Unreadable),
                "fallback ran while {holder} held the route"
            );
            let mut second = None;
            assert_eq!(
                x.post_pointer_press(x.prepare_pointer_press(3), &mut second),
                Err(Error::Unreadable),
                "down ran while {holder} held the route"
            );
            assert!(second.is_none());
            let keyboard = x.grab_keyboard_server().unwrap();
            let mods = keyboard.read_grab_mods(keyboard_master).unwrap();
            assert_eq!(
                keyboard.probe_passive_key(x.root(), 38, (keyboard_master, keyboard_master), &mods),
                Err(Error::Unreadable),
                "passive key probe ran while {holder} held the route"
            );
            keyboard.finish().unwrap();
            assert!(!x.is_disconnected());
            for (id, mask) in peer.all_master_pointer_buttons().unwrap() {
                let expected = if id == master { 1 << 1 } else { 0 };
                assert_eq!(
                    mask[0], expected,
                    "master {id} while {holder} held the route"
                );
            }
        };
        // A press holds the route from reading its master until its down.
        let pending = x.prepare_pointer_press(2);
        assert_eq!(pending.posting_master(), Some(master));
        refuse_all("a prepared press");
        drop(pending);
        // The same guard a grab probe holds for its whole grab.
        {
            let _probe = PointerRoute::try_enter(&x).unwrap();
            refuse_all("a grab probe");
        }

        x.post_owed_fallback_release(&debt).unwrap();
        assert!(!button_down(&peer));
        x.probe_active_pointer().unwrap();
        x.check().unwrap();
    }

    #[test]
    #[cfg(feature = "x11-test-support")]
    #[ignore = "requires isolated Xvfb with XI2"]
    fn xvfb_unset_client_pointer_is_resolved_for_the_fallback() {
        use crate::x11::fixture::button::{
            client_pointer, client_pointer_anchor, remove_master, second_pointer,
            set_client_pointer, withhold_next_release,
        };

        let (x, peer) = wires();
        // A new Xvfb client already reads as having a ClientPointer, so
        // clear it the way X does: remove the master it points at.
        let added = second_pointer(&peer.reopen_proven().unwrap());
        let anchor = client_pointer_anchor(&x);
        set_client_pointer(&peer, anchor, added);
        assert_eq!(client_pointer(&peer, anchor), Some(added));
        remove_master(&peer, added);
        assert_eq!(
            client_pointer(&peer, anchor),
            None,
            "removing the master did not clear the posting wire's ClientPointer"
        );
        let prepared = x.prepare_pointer_press(1);
        let master = prepared
            .posting_master()
            .expect("no ClientPointer recorded for the down");
        assert_ne!(master, added);
        assert_eq!(client_pointer(&peer, anchor), Some(master));
        let mut debt = None;
        x.post_pointer_press(prepared, &mut debt).unwrap();
        let mut debt = debt.unwrap();
        assert_eq!(masters_holding_button_1(&peer), [master]);
        withhold_next_release(&x);
        assert!(x.release_pointer_button(&mut debt, &mut None).is_err());
        assert_eq!(masters_holding_button_1(&peer), [master]);
        x.post_owed_fallback_release(&debt).unwrap();
        assert!(!button_down(&peer));
        x.check().unwrap();
    }

    #[test]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_unreadable_posting_master_refuses_the_down() {
        let (x, peer) = wires();
        FAIL_CLIENT_POINTER.set(true);
        let prepared = x.prepare_pointer_press(1);
        assert!(!FAIL_CLIENT_POINTER.replace(false));
        assert_eq!(prepared.posting_master(), None);
        let mut debt = None;
        assert_eq!(
            x.post_pointer_press(prepared, &mut debt),
            Err(Error::Unreadable)
        );
        assert!(debt.is_none(), "a refused down left a debt");
        assert!(!button_down(&peer), "a refused down reached X");
        x.check().unwrap();
    }

    #[test]
    #[cfg(feature = "x11-test-support")]
    #[ignore = "requires isolated Xvfb with XI2"]
    fn xvfb_ungrabbed_first_up_never_follows_a_moved_client_pointer() {
        use crate::x11::fixture::button::{
            client_pointer, client_pointer_anchor, second_pointer, set_client_pointer,
        };

        let (x, peer) = wires();
        let other = peer.reopen_proven().unwrap();
        let added = second_pointer(&other);
        SKIP_PREPARATION.set(true);
        let prepared = x.prepare_pointer_press(1);
        assert!(prepared.catcher_id.is_none());
        let master = prepared.posting_master().unwrap();
        let mut debt = None;
        x.post_pointer_press(prepared, &mut debt).unwrap();
        let mut debt = debt.unwrap();
        other.post_pointer_button(1, true).unwrap();
        let anchor = client_pointer_anchor(&x);
        set_client_pointer(&peer, anchor, added);
        assert_eq!(client_pointer(&peer, anchor), Some(added));
        let mut held = masters_holding_button_1(&peer);
        held.sort_unstable();
        let mut expected = vec![master, added];
        expected.sort_unstable();
        assert_eq!(held, expected);

        let sent = x.release_pointer_button(&mut debt, &mut None);
        let mut after = masters_holding_button_1(&peer);
        after.sort_unstable();
        assert_eq!(
            after, expected,
            "the first up released a different master: {sent:?}"
        );
        assert_eq!(sent, Err(Error::Unreadable));
        assert!(debt.is_owed() && debt.allowance_spent());
        assert_eq!(x.post_owed_fallback_release(&debt), Err(Error::Unreadable));
        assert_eq!(masters_holding_button_1(&peer).len(), 2);

        // The test owns this private server and releases both holds itself.
        set_client_pointer(&peer, anchor, master);
        x.post_pointer_button(1, false).unwrap();
        other.post_pointer_button(1, false).unwrap();
        assert!(!button_down(&peer));
    }

    #[test]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_catcher_reply_after_setup_cutoff_cannot_prove_placement() {
        let (x, peer) = wires();
        let mut debt = None;
        x.post_pointer_press(x.prepare_pointer_press(1), &mut debt)
            .unwrap();
        assert!(button_down(&peer));
        EXPIRE_CATCHER_REPLY.set(true);
        let sent = x.release_pointer_button(&mut debt.unwrap(), &mut None);
        assert!(!EXPIRE_CATCHER_REPLY.replace(false));
        assert!(!button_down(&peer));
        assert_eq!(sent, Ok(None), "accepted a catcher reply past setup expiry");
        x.check().unwrap();
    }

    #[test]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_cold_xid_refill_stays_outside_catcher_setup() {
        SMALL_XID_RANGE.set(true);
        let (x, peer) = wires();
        for _ in 0..2 {
            x.wire.generate_id().unwrap();
        }
        WATCH_XID_LOOKUP.set(true);
        let mut debt = None;
        x.post_pointer_press(x.prepare_pointer_press(1), &mut debt)
            .unwrap();
        assert!(button_down(&peer));
        let sent = x.release_pointer_button(&mut debt.unwrap(), &mut None);
        WATCH_XID_LOOKUP.set(false);
        assert!(
            SAW_XID_LOOKUP.replace(false),
            "test did not see the cold XC-MISC query"
        );
        assert!(
            !button_down(&peer),
            "late XID refill stranded button 1: {sent:?}"
        );
        assert!(sent.unwrap().is_some());
        x.check().unwrap();
    }

    #[test]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_expired_setup_drains_input_to_finish_a_started_write() {
        let (x, peer) = wires();
        let mut debt = None;
        x.post_pointer_press(x.prepare_pointer_press(1), &mut debt)
            .unwrap();
        assert!(button_down(&peer));
        WRITE_PRESSURE.set(WritePressure::Armed);
        let sent = x.release_pointer_button(&mut debt.unwrap(), &mut None);
        let drained = WRITE_PRESSURE.replace(WritePressure::Off) == WritePressure::Drained;
        assert!(
            !button_down(&peer),
            "blocked setup write stranded button 1: {sent:?}"
        );
        assert!(drained, "fixture did not drain its test packet");
        assert_eq!(sent, Ok(None), "setup proof could not wait past its cutoff");
        x.check().unwrap();
    }

    #[test]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_failed_catcher_preparation_keeps_the_fallback_up() {
        let (x, peer) = wires();
        SKIP_PREPARATION.set(true);
        let prepared = x.prepare_pointer_press(1);
        assert!(prepared.catcher_id.is_none());
        let mut debt = None;
        x.post_pointer_press(prepared, &mut debt).unwrap();
        assert!(button_down(&peer));
        assert_eq!(
            x.release_pointer_button(&mut debt.unwrap(), &mut None),
            Ok(None)
        );
        assert!(!button_down(&peer));
        x.check().unwrap();
    }

    #[test]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_expired_grab_check_skips_stalled_optional_fence() {
        let (x, peer) = wires();
        let mut debt = None;
        x.post_pointer_press(x.prepare_pointer_press(1), &mut debt)
            .unwrap();
        assert!(button_down(&peer));
        EXPIRE_GRAB_CHECK.set(true);
        let sent = x.release_pointer_button(&mut debt.unwrap(), &mut None);
        let fence_skipped = STALL_LATE_SETUP_WRITE.replace(false);
        assert!(
            !button_down(&peer),
            "optional fence stranded button 1: {sent:?}"
        );
        assert!(fence_skipped);
        assert_eq!(sent, Ok(None));
        x.check().unwrap();
    }

    #[test]
    #[cfg(feature = "x11-test-support")]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_release_allowance_cannot_post_key_or_relative_motion() {
        use crate::x11::fixture::button::before_next_button_release;
        use std::sync::{Arc, Mutex};

        let (x, peer) = wires();
        let mut debt = None;
        x.post_pointer_press(x.prepare_pointer_press(1), &mut debt)
            .unwrap();
        assert!(button_down(&peer));
        let attempted = Arc::new(Mutex::new(None));
        let slot = attempted.clone();
        before_next_button_release(&x, move |x| {
            *slot.lock().unwrap() = Some((x.post_key(38, true), x.post_relative_marker()));
        });
        x.release_pointer_button(&mut debt.unwrap(), &mut None)
            .unwrap();
        assert!(!button_down(&peer));
        assert_eq!(
            peer.keymap_pressed().unwrap()[38 / 8] & (1 << (38 % 8)),
            0,
            "the owed-release allowance posted a key down"
        );
        assert_eq!(
            attempted.lock().unwrap().take(),
            Some((Err(Error::Connection), Err(Error::Connection)))
        );
    }

    #[test]
    #[ignore = "requires isolated Xvfb with RECORD"]
    fn xvfb_release_allowance_refuses_foreign_writes_and_discards_foreign_capture() {
        let (x, peer) = wires();
        let foreign = x.reopen_proven().unwrap();
        let recorder = foreign.button_recorder().unwrap();
        let mut capture = Some(recorder.start(&foreign).unwrap());
        let mut debt = None;
        x.post_pointer_press(x.prepare_pointer_press(1), &mut debt)
            .unwrap();
        assert!(button_down(&peer));
        x.release_pointer_button(&mut debt.unwrap(), &mut capture)
            .unwrap();
        assert!(capture.is_none());
        assert!(!button_down(&peer));
        foreign
            .check()
            .expect("foreign capture cleanup should run after the grab");

        let _release = IoScope::enter(IoLimit::PointerRelease(x.wire.stream()));
        assert_eq!(foreign.check(), Err(Error::Connection));
        assert!(foreign.is_disconnected());
        x.check().expect("the owning wire must be unaffected");
    }

    #[test]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_release_debt_is_wire_bound_single_use_and_cannot_nest() {
        let (x, peer) = wires();
        let mut debt = None;
        {
            let _expired = bracket_scope(Instant::now());
            assert_eq!(
                x.post_pointer_press(x.prepare_pointer_press(1), &mut debt),
                Err(Error::Connection)
            );
        }
        assert!(debt.is_none());
        assert!(!button_down(&peer));

        x.post_pointer_press(x.prepare_pointer_press(1), &mut debt)
            .unwrap();
        let mut debt = debt.unwrap();
        assert!(button_down(&peer));
        assert_eq!(
            peer.release_pointer_button(&mut debt, &mut None),
            Err(Error::Connection)
        );
        {
            let _outer_release = IoScope::enter(IoLimit::PointerRelease(x.wire.stream()));
            let expired = Instant::now();
            let _limit = bracket_scope(expired);
            assert_eq!(
                x.release_pointer_button(&mut debt, &mut None),
                Err(Error::Connection)
            );
            assert_eq!(current_deadline(), Some(expired));
            assert!(check_deadline().is_err());
        }
        assert!(button_down(&peer));
        {
            let _expired_posting = bracket_scope(Instant::now());
            assert!(x.release_pointer_button(&mut debt, &mut None).is_ok());
            assert_eq!(
                x.release_pointer_button(&mut debt, &mut None),
                Err(Error::Connection)
            );
        }
        assert!(!button_down(&peer));
    }

    #[test]
    #[cfg(feature = "x11-test-support")]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_dropped_pointer_debt_is_recorded_without_sending_input() {
        let (x, peer) = wires();
        let mut debt = None;
        x.post_pointer_press(x.prepare_pointer_press(1), &mut debt)
            .unwrap();
        drop(debt.unwrap());
        assert_eq!(x.button_probe.lock().unwrap().abandoned_releases, 1);
        assert!(button_down(&peer));
        x.post_pointer_button(1, false).unwrap();
        assert!(!button_down(&peer));
    }

    #[test]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_lost_down_reply_leaves_its_debt_in_the_ledger() {
        let (x, peer) = wires();
        DOWN_CHECK.with_borrow_mut(|hook| *hook = Some(peer.reopen_proven().unwrap()));
        let mut debt = None;
        assert_eq!(
            x.post_pointer_press(x.prepare_pointer_press(1), &mut debt),
            Err(Error::Connection)
        );
        assert!(button_down(&peer));
        let mut debt = debt.unwrap();
        assert!(debt.is_owed());
        x.release_pointer_button(&mut debt, &mut None).unwrap();
        assert!(!button_down(&peer));
    }
}
