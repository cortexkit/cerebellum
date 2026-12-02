use x11rb::connection::Connection as _;
use x11rb::cookie::RecordEnableContextCookie;
use x11rb::protocol::record::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ButtonPressEvent};
use x11rb::rust_connection::RustConnection;
use x11rb::x11_utils::TryParse as _;

use super::{BoundedStream, Connection, Error};

type Wire = RustConnection<BoundedStream>;

// RECORD reply categories, not event types (X Record Protocol §5.2).
const FROM_SERVER: u8 = 0;
const START_OF_DATA: u8 = 4;

pub struct ButtonRecorder(Wire);

pub struct ButtonCapture<'a> {
    control: &'a Wire,
    context: Option<u32>,
    replies: RecordEnableContextCookie<'a, Wire>,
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
        let (data, _) = Self::open_wire(&self.display, self.authority.as_deref())?;
        Ok(ButtonRecorder(data))
    }
}

impl ButtonRecorder {
    pub fn start<'a>(&'a self, connection: &'a Connection) -> Result<ButtonCapture<'a>, Error> {
        let control = &connection.wire;
        let context = control.generate_id()?;
        let range = record::Range {
            // XI2 uses GenericEvent for keys and motion as well as buttons.
            // RECORD only filters the outer type, so never select it.
            delivered_events: record::Range8 {
                first: xproto::BUTTON_PRESS_EVENT,
                last: xproto::BUTTON_RELEASE_EVENT,
            },
            ..Default::default()
        };
        control
            .record_create_context(context, 0, &[record::CS::CURRENT_CLIENTS.into()], &[range])?
            .check()?;
        let mut capture = match self.0.record_enable_context(context) {
            Ok(replies) => ButtonCapture {
                control,
                context: Some(context),
                replies,
            },
            Err(error) => {
                let _ = free(control, context);
                return Err(error.into());
            }
        };
        let start = capture.replies.next().ok_or(Error::Unreadable)??;
        if start.category != START_OF_DATA || !start.data.is_empty() {
            return Err(Error::Unreadable);
        }
        Ok(capture)
    }
}

fn free(control: &Wire, context: u32) -> Result<(), Error> {
    Ok(control.record_free_context(context)?.check()?)
}

impl ButtonCapture<'_> {
    pub fn stop(&mut self) -> Result<(), Error> {
        if let Some(context) = self.context {
            free(self.control, context)?;
            self.context = None;
        }
        Ok(())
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

impl Drop for ButtonCapture<'_> {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
