use x11rb::connection::Connection as _;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};

use super::{
    bracket_scope, check_request_deadline, pointer_release_active, ButtonCapture, Connection,
    Error, GrabScope, IoLimit, IoScope, IO_LIMIT, READ_REQUEST_WRITE_GRACE,
};

impl Connection {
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
        button: u8,
        debt: &mut Option<PointerRelease<'a>>,
    ) -> Result<(), Error> {
        if debt.is_some() || pointer_release_active() {
            return Err(Error::Connection);
        }
        check_request_deadline()?;
        *debt = Some(PointerRelease {
            connection: self,
            button,
            owed: true,
        });
        self.fake_pointer_button(button, true)
    }

    /// Pair an already posted (or possibly posted) down. If the temporary
    /// window for trapping misrouted releases cannot be placed, send the up
    /// anyway and return no catcher ID.
    pub fn release_pointer_button(
        &self,
        debt: &mut PointerRelease<'_>,
        capture: &mut Option<ButtonCapture<'_>>,
    ) -> Result<Option<u32>, Error> {
        if !debt.owed || !std::ptr::eq(self, debt.connection) || pointer_release_active() {
            return Err(Error::Connection);
        }
        let _release = IoScope::enter(IoLimit::PointerRelease);
        // Give the up and teardown their own time even if trying to contain
        // the up uses the entire setup allowance. The armed grab stays on
        // this wire until after the up, even if its check did not come back.
        let setup_end = std::time::Instant::now() + IO_LIMIT;
        let cleanup_end = setup_end + READ_REQUEST_WRITE_GRACE + IO_LIMIT;
        let _cleanup = bracket_scope(cleanup_end);
        // Setup expiry stops new optional requests. In-flight writes and
        // teardown use the hard bound: losing the wire would prevent the up.
        let _finish = IoScope::enter(IoLimit::FinishWrite(cleanup_end));
        let grab = ServerGrab::arm(self);
        let catcher = {
            let _setup = bracket_scope(setup_end);
            grab.confirm()
                .and_then(|()| grab.release_window())
                .ok()
                .map(|window| {
                    let placed = check_request_deadline()
                        .and_then(|()| self.root_pointer())
                        .is_ok_and(|(_, child)| child == window.id());
                    (window, placed)
                })
        };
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

/// A pending button-up bound to the exact connection and button of its down.
#[must_use = "a down that may have been sent must be paired with an up"]
pub struct PointerRelease<'a> {
    connection: &'a Connection,
    button: u8,
    owed: bool,
}

impl PointerRelease<'_> {
    pub fn button(&self) -> u8 {
        self.button
    }

    pub fn is_owed(&self) -> bool {
        self.owed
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
        self.x.wire.grab_server()?.check()?;
        #[cfg(feature = "x11-test-support")]
        {
            let hook = self.x.button_probe.lock().unwrap().after_grab.take();
            if let Some(hook) = hook {
                hook();
            }
        }
        Ok(())
    }

    pub fn release_window(&self) -> Result<ReleaseWindow<'_>, Error> {
        check_request_deadline()?;
        let x = self.x;
        #[cfg(feature = "x11-test-support")]
        if std::mem::take(&mut x.button_probe.lock().unwrap().fail_catcher) {
            return Err(Error::Unreadable);
        }
        let root = x.root();
        // RandR can resize the root after the connection's setup reply.
        let geometry = x.wire.get_geometry(root)?.reply()?;
        check_request_deadline()?;
        let id = x.wire.generate_id()?;
        check_request_deadline()?;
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
        let window = ReleaseWindow { x, id };
        check_request_deadline()?;
        let select = x.wire.xinput_xi_select_events(
            id,
            &[xinput::EventMask {
                deviceid: u16::from(xinput::Device::ALL_MASTER),
                mask: vec![xinput::XIEventMask::BUTTON_RELEASE],
            }],
        )?;
        check_request_deadline()?;
        let map = x.wire.map_window(id)?;
        check_request_deadline()?;
        x.wire
            .configure_window(
                id,
                &xproto::ConfigureWindowAux::new().stack_mode(xproto::StackMode::ABOVE),
            )?
            .check()?;
        map.check()?;
        select.check()?;
        create.check()?;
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
        if let Ok(cookie) = self.x.wire.unmap_window(self.id) {
            cookie.ignore_error();
        }
        if let Ok(cookie) = self.x.wire.destroy_window(self.id) {
            cookie.ignore_error();
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::x11::{check_deadline, current_deadline, ProvenX11Server};
    use std::{
        cell::RefCell,
        path::Path,
        time::{Duration, Instant},
    };

    thread_local! {
        static DOWN_CHECK: RefCell<Option<Connection>> = const { RefCell::new(None) };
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

    #[test]
    #[ignore = "requires isolated Xvfb"]
    fn xvfb_release_debt_is_wire_bound_single_use_and_cannot_nest() {
        let (x, peer) = wires();
        let mut debt = None;
        {
            let _expired = bracket_scope(Instant::now());
            assert_eq!(x.post_pointer_press(1, &mut debt), Err(Error::Connection));
        }
        assert!(debt.is_none());
        assert!(!button_down(&peer));

        x.post_pointer_press(1, &mut debt).unwrap();
        let mut debt = debt.unwrap();
        assert!(button_down(&peer));
        assert_eq!(
            peer.release_pointer_button(&mut debt, &mut None),
            Err(Error::Connection)
        );
        {
            let _outer_release = IoScope::enter(IoLimit::PointerRelease);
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
        x.post_pointer_press(1, &mut debt).unwrap();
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
        assert_eq!(x.post_pointer_press(1, &mut debt), Err(Error::Connection));
        assert!(button_down(&peer));
        let mut debt = debt.unwrap();
        assert!(debt.is_owed());
        x.release_pointer_button(&mut debt, &mut None).unwrap();
        assert!(!button_down(&peer));
    }
}
