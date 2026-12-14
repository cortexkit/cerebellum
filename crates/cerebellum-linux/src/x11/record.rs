use x11rb::connection::Connection as _;
use x11rb::cookie::RecordEnableContextCookie;
use x11rb::protocol::record::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ButtonPressEvent};
use x11rb::rust_connection::RustConnection;
use x11rb::x11_utils::TryParse as _;

use super::{operation_scope, BoundedStream, Connection, Error};

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;

type Wire = RustConnection<BoundedStream>;

// RECORD reply categories, not event types (X Record Protocol §5.2).
const FROM_SERVER: u8 = 0;
const START_OF_DATA: u8 = 4;

pub struct ButtonRecorder(Wire);

pub struct ButtonCapture<'a> {
    context: Context<'a>,
    replies: RecordEnableContextCookie<'a, Wire>,
}

struct Context<'a> {
    control: &'a Connection,
    id: Option<u32>,
}

pub struct ButtonDelivery {
    pub recipient: u32,
    pub event: u32,
    pub root: u32,
    pub time: u32,
    pub detail: u8,
    pub down: bool,
}

impl Connection {
    pub fn button_recorder(&self) -> Result<ButtonRecorder, Error> {
        let _operation = operation_scope();
        #[cfg(all(feature = "x11-test-support", debug_assertions))]
        if self.button_probe.lock().unwrap().omit_record {
            return Err(Error::Connection);
        }
        // EnableContext monopolizes its connection until the context ends.
        // The posting connection owns the context and can free it under GrabServer.
        let version = self.wire.record_query_version(1, 13)?.reply()?;
        if version.major_version != 1 || version.minor_version < 13 {
            return Err(Error::Unreadable);
        }
        #[cfg(not(test))]
        let super::WireSource::Proven(server) = &self.source;
        #[cfg(test)]
        let super::WireSource::Proven(server) = &self.source
        else {
            return Err(Error::Connection);
        };
        let (data, _) = Self::open_wire(server)?;
        Ok(ButtonRecorder(data))
    }
}

impl ButtonRecorder {
    pub fn start<'a>(&'a self, control: &'a Connection) -> Result<ButtonCapture<'a>, Error> {
        let id = control.wire.generate_id()?;
        // The server can create the context even if the request check fails.
        let context = Context {
            control,
            id: Some(id),
        };
        let range = record::Range {
            // XI2 uses GenericEvent for keys and motion as well as buttons.
            // RECORD only filters the outer type, so never select it.
            delivered_events: record::Range8 {
                first: xproto::BUTTON_PRESS_EVENT,
                last: xproto::BUTTON_RELEASE_EVENT,
            },
            ..Default::default()
        };
        // During the press-to-release bracket, including a held drag, RECORD receives every current client's core button deliveries (coordinates and state mask); the packets stay in memory for the receipt check and are never logged or journalled.
        control
            .wire
            .record_create_context(id, 0, &[record::CS::CURRENT_CLIENTS.into()], &[range])?
            .check()?;
        let replies = self.enable(id)?;
        Ok(ButtonCapture { context, replies })
    }

    fn enable(&self, id: u32) -> Result<RecordEnableContextCookie<'_, Wire>, Error> {
        let mut replies = self.0.record_enable_context(id)?;
        let start = replies.next().ok_or(Error::Unreadable)??;
        if start.category != START_OF_DATA || !start.data.is_empty() {
            return Err(Error::Unreadable);
        }
        Ok(replies)
    }
}

impl Context<'_> {
    fn stop(&mut self) -> Result<(), Error> {
        if let Some(id) = self.id {
            self.control.wire.record_free_context(id)?.check()?;
            self.id = None;
        }
        Ok(())
    }
}

impl Drop for Context<'_> {
    fn drop(&mut self) {
        if self.stop().is_err() {
            self.control.disconnect();
        }
    }
}

impl ButtonCapture<'_> {
    pub(super) fn controlled_by(&self, connection: &Connection) -> bool {
        std::ptr::eq(self.context.control, connection)
    }

    pub fn stop(&mut self) -> Result<(), Error> {
        self.context.stop()
    }

    pub fn deliveries(mut self) -> Result<Vec<ButtonDelivery>, Error> {
        self.stop()?;
        let mut deliveries = Vec::new();
        for _ in 0..8 {
            let Some(reply) = self.replies.next() else {
                return Ok(deliveries);
            };
            let reply = reply?;
            if reply.category != FROM_SERVER || reply.xid_base == 0 || reply.data.len() > 256 {
                return Err(Error::Unreadable);
            }
            let (packets, remainder) = reply.data.as_chunks::<32>();
            if !remainder.is_empty() {
                return Err(Error::Unreadable);
            }
            for packet in packets {
                let (event, _) =
                    ButtonPressEvent::try_parse(packet).map_err(|_| Error::Unreadable)?;
                // SendEvent marks the high bit; those deliveries are not input.
                if !matches!(
                    event.response_type,
                    xproto::BUTTON_PRESS_EVENT | xproto::BUTTON_RELEASE_EVENT
                ) {
                    continue;
                }
                let word = |n: u32| {
                    if reply.client_swapped {
                        n.swap_bytes()
                    } else {
                        n
                    }
                };
                deliveries.push(ButtonDelivery {
                    recipient: reply.xid_base,
                    event: word(event.event),
                    root: word(event.root),
                    time: word(event.time),
                    detail: event.detail,
                    down: event.response_type == xproto::BUTTON_PRESS_EVENT,
                });
            }
        }
        Err(Error::Unreadable)
    }
}
