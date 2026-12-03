use super::{Connection, Error};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

impl Connection {
    /// Read the title of a window the desk probe already attributes to its child.
    pub fn desk_probe_window_title(&self, window: u32) -> Result<String, Error> {
        let net = wire_step!(
            "Connection::desk_probe_window_title",
            "InternAtom _NET_WM_NAME (only if it exists)",
            self.wire.intern_atom(true, b"_NET_WM_NAME")?.reply()?
        );
        if net.atom != x11rb::NONE {
            if let Some(title) =
                self.desk_probe_title_property(window, net.atom, "GetProperty _NET_WM_NAME")?
            {
                return Ok(title);
            }
        }
        self.desk_probe_title_property(window, AtomEnum::WM_NAME.into(), "GetProperty WM_NAME")?
            .ok_or(Error::Unreadable)
    }

    fn desk_probe_title_property(
        &self,
        window: u32,
        atom: u32,
        request: &'static str,
    ) -> Result<Option<String>, Error> {
        const MAX_TITLE_WORDS: u32 = 1024;
        let reply = wire_step!(
            "Connection::desk_probe_window_title",
            request,
            self.wire
                .get_property(false, window, atom, AtomEnum::ANY, 0, MAX_TITLE_WORDS)?
                .reply()?
        );
        if reply.type_ == x11rb::NONE {
            return Ok(None);
        }
        if reply.format != 8 || reply.bytes_after != 0 {
            return Err(Error::Unreadable);
        }
        String::from_utf8(reply.value)
            .map(Some)
            .map_err(|_| Error::Unreadable)
    }
}
