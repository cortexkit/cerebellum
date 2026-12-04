use super::{Connection, Error};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

impl Connection {
    /// Read the X11 root property used by XCB accessibility clients.
    pub fn desk_probe_atspi_bus_address(&self) -> Result<Option<String>, Error> {
        let atom = wire_step!(
            "Connection::desk_probe_atspi_bus_address",
            "InternAtom AT_SPI_BUS (only if it exists)",
            self.wire.intern_atom(true, b"AT_SPI_BUS")?.reply()?
        )
        .atom;
        if atom == x11rb::NONE {
            return Ok(None);
        }
        self.desk_probe_string_property(
            self.root(),
            atom,
            "Connection::desk_probe_atspi_bus_address",
            "GetProperty AT_SPI_BUS",
        )
    }

    /// Read the title of a window the desk probe already attributes to its child.
    pub fn desk_probe_window_title(&self, window: u32) -> Result<String, Error> {
        let net = wire_step!(
            "Connection::desk_probe_window_title",
            "InternAtom _NET_WM_NAME (only if it exists)",
            self.wire.intern_atom(true, b"_NET_WM_NAME")?.reply()?
        );
        if net.atom != x11rb::NONE {
            if let Some(title) = self.desk_probe_string_property(
                window,
                net.atom,
                "Connection::desk_probe_window_title",
                "GetProperty _NET_WM_NAME",
            )? {
                return Ok(title);
            }
        }
        self.desk_probe_string_property(
            window,
            AtomEnum::WM_NAME.into(),
            "Connection::desk_probe_window_title",
            "GetProperty WM_NAME",
        )?
        .ok_or(Error::Unreadable)
    }

    fn desk_probe_string_property(
        &self,
        window: u32,
        atom: u32,
        function: &'static str,
        request: &'static str,
    ) -> Result<Option<String>, Error> {
        const MAX_PROPERTY_WORDS: u32 = 1024;
        let reply = wire_step!(
            function,
            request,
            self.wire
                .get_property(false, window, atom, AtomEnum::ANY, 0, MAX_PROPERTY_WORDS)?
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
