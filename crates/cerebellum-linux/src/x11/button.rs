use x11rb::connection::Connection as _;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};

use super::{
    bracket_scope, check_request_deadline, ButtonCapture, Connection, Error, GrabScope, IoLimit,
    IoScope, IO_LIMIT, READ_REQUEST_WRITE_GRACE,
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

    /// Pair an already posted (or possibly posted) down. If the temporary
    /// window for trapping misrouted releases cannot be placed, send the up
    /// anyway and return no catcher ID.
    pub fn release_pointer_button(
        &self,
        button: u8,
        capture: &mut Option<ButtonCapture<'_>>,
    ) -> Result<Option<u32>, Error> {
        let _release = IoScope::enter(IoLimit::PointerRelease);
        // Give the up and teardown their own time even if trying to contain
        // the up uses the entire setup allowance. The armed grab stays on
        // this wire until after the up, even if its check did not come back.
        let setup_end = std::time::Instant::now() + IO_LIMIT;
        let finish_end = setup_end + READ_REQUEST_WRITE_GRACE;
        let _cleanup = bracket_scope(finish_end + IO_LIMIT);
        let grab = ServerGrab::arm(self);
        let catcher = {
            let _setup = bracket_scope(setup_end);
            let _finish = IoScope::enter(IoLimit::FinishWrite(finish_end));
            grab.confirm()
                .and_then(|()| grab.release_window())
                .ok()
                .filter(|window| {
                    self.root_pointer()
                        .is_ok_and(|(_, child)| child == window.id())
                })
        };
        self.post_pointer_button(button, false)?;
        if capture
            .as_mut()
            .is_some_and(|capture| capture.stop().is_err())
        {
            *capture = None;
        }
        Ok(catcher.map(|window| window.id()))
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
        let id = x.wire.generate_id()?;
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
        let select = x.wire.xinput_xi_select_events(
            id,
            &[xinput::EventMask {
                deviceid: u16::from(xinput::Device::ALL_MASTER),
                mask: vec![xinput::XIEventMask::BUTTON_RELEASE],
            }],
        )?;
        let map = x.wire.map_window(id)?;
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
