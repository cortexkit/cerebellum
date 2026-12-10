use x11rb::protocol::xproto::{self, ConnectionExt as _};

use super::{
    bracket_scope, check_request_deadline, read_reply_timed_out, Connection, Error, GrabScope,
    IO_LIMIT, KEYBOARD_GRAB,
};
use std::sync::atomic::Ordering;

mod routing;
pub use routing::KeyboardGrabMods;

impl Connection {
    /// Observe EWMH activation requests and changes to the active-window property.
    pub fn watch_active_window(&self) -> Result<(), Error> {
        check_request_deadline()?;
        let root = self.root();
        let current = self
            .wire
            .get_window_attributes(root)?
            .reply()?
            .your_event_mask;
        self.wire
            .change_window_attributes(
                root,
                &xproto::ChangeWindowAttributesAux::new().event_mask(
                    current
                        | xproto::EventMask::PROPERTY_CHANGE
                        | xproto::EventMask::SUBSTRUCTURE_NOTIFY,
                ),
            )?
            .check()?;
        Ok(())
    }

    /// Read a bounded prefix of an EWMH window title or ICCCM window class.
    pub fn window_label(&self, window: u32) -> Result<String, Error> {
        check_request_deadline()?;
        let name = self.wire.intern_atom(true, b"_NET_WM_NAME")?;
        let utf8 = self.wire.intern_atom(true, b"UTF8_STRING")?;
        let (name, utf8) = (name.reply()?.atom, utf8.reply()?.atom);
        if name != x11rb::NONE && utf8 != x11rb::NONE {
            let reply = self
                .wire
                .get_property(false, window, name, utf8, 0, 64)?
                .reply()?;
            if reply.type_ == utf8 && reply.format == 8 && !reply.value.is_empty() {
                return Ok(String::from_utf8_lossy(&reply.value).into_owned());
            }
        }
        let reply = self
            .wire
            .get_property(
                false,
                window,
                xproto::AtomEnum::WM_CLASS,
                xproto::AtomEnum::STRING,
                0,
                64,
            )?
            .reply()?;
        if reply.type_ != u32::from(xproto::AtomEnum::STRING) || reply.format != 8 {
            return Err(Error::Unreadable);
        }
        let class = reply
            .value
            .split(|&byte| byte == 0)
            .rfind(|part| !part.is_empty())
            .ok_or(Error::Unreadable)?;
        Ok(class.iter().copied().map(char::from).collect())
    }

    /// Subscribe on the same connection that drains input and takes the grab.
    pub fn watch_keyboard_focus(&self, window: u32) -> Result<(), Error> {
        check_request_deadline()?;
        for (window, mask) in [
            (window, xproto::EventMask::FOCUS_CHANGE),
            (self.root(), xproto::EventMask::PROPERTY_CHANGE),
        ] {
            let current = self
                .wire
                .get_window_attributes(window)?
                .reply()?
                .your_event_mask;
            self.wire
                .change_window_attributes(
                    window,
                    &xproto::ChangeWindowAttributesAux::new().event_mask(current | mask),
                )?
                .check()?;
        }
        self.check()
    }

    /// Read only the EWMH UTF-8 name; do not substitute a legacy title.
    #[cfg(feature = "desk-probe")]
    pub fn net_wm_name(&self, window: u32) -> Result<String, Error> {
        const MAX_TITLE_WORDS: u32 = 1024;
        check_request_deadline()?;
        let name = self.wire.intern_atom(true, b"_NET_WM_NAME")?;
        let utf8 = self.wire.intern_atom(true, b"UTF8_STRING")?;
        let (name, utf8) = (name.reply()?.atom, utf8.reply()?.atom);
        if name == x11rb::NONE || utf8 == x11rb::NONE {
            return Err(Error::Unreadable);
        }
        let reply = self
            .wire
            .get_property(false, window, name, utf8, 0, MAX_TITLE_WORDS)?
            .reply()?;
        if reply.type_ != utf8 || reply.format != 8 || reply.bytes_after != 0 {
            return Err(Error::Unreadable);
        }
        String::from_utf8(reply.value).map_err(|_| Error::Unreadable)
    }

    pub fn grab_keyboard_server(&self) -> Result<KeyboardGrab<'_>, Error> {
        check_request_deadline()?;
        #[cfg(feature = "x11-test-support")]
        {
            let before = self
                .button_probe
                .lock()
                .unwrap()
                .before_keyboard_grab
                .take();
            if let Some(before) = before {
                before();
            }
        }
        let scopes = &self.wire.stream().1;
        scopes
            .compare_exchange(0, KEYBOARD_GRAB, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::Unreadable)?;
        let grab = KeyboardGrab {
            x: self,
            _scope: GrabScope(scopes, KEYBOARD_GRAB),
            armed: true,
        };
        // A failed reply does not establish that GrabServer was not processed.
        if let Err(error) = self.wire.grab_server()?.check() {
            if read_reply_timed_out(&error) {
                grab.finish()?;
            }
            return Err(error.into());
        }
        #[cfg(feature = "x11-test-support")]
        {
            let after = self.button_probe.lock().unwrap().after_keyboard_grab.take();
            if let Some(after) = after {
                after();
            }
        }
        Ok(grab)
    }
}

/// A checked server grab on the keyboard observer wire. If it cannot be
/// confirmed released, shut down the socket without using X11 library state.
#[must_use]
pub struct KeyboardGrab<'a> {
    x: &'a Connection,
    _scope: GrabScope<'a>,
    armed: bool,
}

impl KeyboardGrab<'_> {
    pub fn finish(mut self) -> Result<(), Error> {
        let deadline = std::time::Instant::now() + IO_LIMIT;
        #[cfg(feature = "x11-test-support")]
        let deadline = if std::mem::take(
            &mut self
                .x
                .button_probe
                .lock()
                .unwrap()
                .fail_keyboard_ungrab_sync,
        ) {
            // Exhaust the round-trip budget on an actually grabbed server.
            // The test cannot count on the server seeing UngrabServer.
            std::time::Instant::now()
        } else {
            deadline
        };
        let _short = bracket_scope(deadline);
        self.x.wire.ungrab_server()?.check()?;
        self.armed = false;
        #[cfg(feature = "x11-test-support")]
        {
            let after = self
                .x
                .button_probe
                .lock()
                .unwrap()
                .after_keyboard_ungrab
                .take();
            if let Some(after) = after {
                after();
            }
        }
        Ok(())
    }
}

impl Drop for KeyboardGrab<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.x.disconnect();
        }
    }
}
