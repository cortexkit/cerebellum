use x11rb::connection::Connection as _;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};

use super::{check_request_deadline, Connection, Error, GrabScope};

impl Connection {
    pub fn grab_server(&self) -> Result<ServerGrab<'_>, Error> {
        check_request_deadline()?;
        let grab = ServerGrab {
            x: self,
            _scope: self.grab_scope(),
            #[cfg(feature = "x11-test-support")]
            started: std::time::Instant::now(),
        };
        // Arm cleanup before waiting for the reply: a failed round trip does
        // not say whether the server already processed GrabServer.
        self.wire.grab_server()?.check()?;
        #[cfg(feature = "x11-test-support")]
        {
            let hook = self.button_probe.lock().unwrap().after_grab.take();
            if let Some(hook) = hook {
                hook();
            }
        }
        Ok(grab)
    }
}

pub struct ServerGrab<'a> {
    x: &'a Connection,
    _scope: GrabScope<'a>,
    #[cfg(feature = "x11-test-support")]
    started: std::time::Instant,
}

impl ServerGrab<'_> {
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
