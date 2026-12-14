use std::time::Instant;

use x11rb::connection::{Connection as _, ReplyOrError, RequestConnection as _};
use x11rb::cookie::RecordEnableContextCookie;
use x11rb::errors::ReplyError;
use x11rb::protocol::record::{self, ConnectionExt as _};
use x11rb::protocol::xinput;
use x11rb::protocol::xproto::{self, ButtonPressEvent, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;
use x11rb::x11_utils::TryParse as _;

use super::{
    bracket_scope, check_request_deadline, operation_scope, read_reply_timed_out, BoundedStream,
    Connection, Error,
};

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;

type Wire = RustConnection<BoundedStream>;

// RECORD reply categories, not event types (X Record Protocol §5.2).
const FROM_SERVER: u8 = 0;
const FROM_CLIENT: u8 = 1;
const START_OF_DATA: u8 = 4;
const END_OF_DATA: u8 = 5;

/// The most RECORD replies one capture reads. Grab-release requests share
/// the stream with button deliveries, so a click behind a window manager's
/// grab can take a few more replies than the two deliveries alone; a capture
/// that sees more than this is unreadable rather than unbounded.
const MAX_REPLIES: usize = 16;

pub struct ButtonRecorder {
    wire: Wire,
    /// XInputExtension's major opcode on this server, read when the recorder
    /// opens so that starting a capture needs no lookup of its own. Without
    /// it, only core grab-release requests are selected.
    xinput: Option<u8>,
}

pub struct ButtonCapture<'a> {
    context: Context<'a>,
    replies: RecordEnableContextCookie<'a, Wire>,
    wire: &'a Wire,
    xinput: Option<u8>,
    records: Vec<Recorded>,
    replies_read: usize,
    ended: bool,
    broken: bool,
}

struct Context<'a> {
    control: &'a Connection,
    id: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonDelivery {
    pub recipient: u32,
    pub event: u32,
    pub root: u32,
    pub time: u32,
    pub detail: u8,
    pub down: bool,
}

/// Which request a client sent to end or pass on a frozen grab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllowKind {
    /// Core `AllowEvents`.
    Core,
    /// XInput 2 `XIAllowEvents`.
    XInput2,
    /// XInput 1 `XAllowDeviceEvents`.
    XInput1,
}

/// A recorded grab-release request. Only the request's opcode, its mode
/// byte and the sender's client base are read; the rest of the request,
/// including its device and time, is discarded unread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllowRequest {
    pub client: u32,
    pub kind: AllowKind,
    pub mode: u8,
}

/// One item of a capture, in the order the server recorded it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    Delivery(ButtonDelivery),
    Allow(AllowRequest),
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
        // Look the opcode up before the press, so a capture never starts
        // with a round trip of its own. x11rb keeps the answer per wire.
        let xinput = self
            .wire
            .extension_information(xinput::X11_EXTENSION_NAME)?
            .map(|extension| extension.major_opcode);
        let (data, _) = Self::open_wire(server)?;
        Ok(ButtonRecorder { wire: data, xinput })
    }

    /// The window `_NET_SUPPORTING_WM_CHECK` names on the root, if it also
    /// names itself as EWMH requires of a running window manager's check
    /// window. Two property reads; no XRes request.
    pub fn wm_check_window(&self) -> Result<Option<u32>, Error> {
        check_request_deadline()?;
        let atom = self
            .send_read(|| self.wire.intern_atom(true, b"_NET_SUPPORTING_WM_CHECK"))?
            .reply()?
            .atom;
        if atom == x11rb::NONE {
            return Ok(None);
        }
        let read = |window: u32| -> Result<Option<u32>, Error> {
            check_request_deadline()?;
            let reply = self
                .send_read(|| {
                    self.wire
                        .get_property(false, window, atom, xproto::AtomEnum::WINDOW, 0, 1)
                })?
                .reply()?;
            if reply.type_ != u32::from(xproto::AtomEnum::WINDOW) || reply.format != 32 {
                return Ok(None);
            }
            Ok(reply.value32().and_then(|mut values| values.next()))
        };
        let Some(window) = read(self.root())?.filter(|&window| window != 0) else {
            return Ok(None);
        };
        Ok((read(window)? == Some(window)).then_some(window))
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
        let grab_releases = |minor: u8| record::ExtRange {
            major: record::Range8 {
                first: self.xinput.unwrap_or(0),
                last: self.xinput.unwrap_or(0),
            },
            minor: record::Range16 {
                first: minor.into(),
                last: minor.into(),
            },
        };
        let mut ranges = vec![record::Range {
            // XI2 uses GenericEvent for keys and motion as well as buttons.
            // RECORD only filters the outer type, so never select it.
            delivered_events: record::Range8 {
                first: xproto::BUTTON_PRESS_EVENT,
                last: xproto::BUTTON_RELEASE_EVENT,
            },
            // A window manager's synchronous button grab freezes the pointer
            // until its owner sends one of these. The release waits for it
            // rather than queueing behind the frozen device.
            core_requests: record::Range8 {
                first: xproto::ALLOW_EVENTS_REQUEST,
                last: xproto::ALLOW_EVENTS_REQUEST,
            },
            ..Default::default()
        }];
        if self.xinput.is_some() {
            // One extension range per RECORD range: XIAllowEvents goes with
            // the first, XAllowDeviceEvents gets a range of its own, so no
            // other XInput request in between is ever selected.
            ranges[0].ext_requests = grab_releases(xinput::XI_ALLOW_EVENTS_REQUEST);
            ranges.push(record::Range {
                ext_requests: grab_releases(xinput::ALLOW_DEVICE_EVENTS_REQUEST),
                ..Default::default()
            });
        }
        // During the press-to-release bracket, including a held drag, RECORD receives every current client's core button deliveries (coordinates and state mask) and grab-release requests (core AllowEvents, XIAllowEvents and XAllowDeviceEvents). Of a request only its opcode, mode byte and sender's client base are read. The packets stay in memory for the release wait and the receipt check and are never logged or journalled.
        control
            .wire
            .record_create_context(id, 0, &[record::CS::CURRENT_CLIENTS.into()], &ranges)?
            .check()?;
        let replies = self.enable(id)?;
        Ok(ButtonCapture {
            context,
            replies,
            wire: &self.wire,
            xinput: self.xinput,
            records: Vec::new(),
            replies_read: 0,
            ended: false,
            broken: false,
        })
    }

    fn enable(&self, id: u32) -> Result<RecordEnableContextCookie<'_, Wire>, Error> {
        let mut replies = self.wire.record_enable_context(id)?;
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

    /// What the capture has read so far, in the order the server recorded it.
    pub fn records(&self) -> &[Recorded] {
        &self.records
    }

    /// Read at most one RECORD reply that arrives before `until`, and keep
    /// what it holds. `Ok(false)` when none arrived in time or the stream
    /// has ended. Any error leaves the capture unreadable, so its receipt
    /// can no longer complete a release.
    pub fn read_before(&mut self, until: Instant) -> Result<bool, Error> {
        let _wait = bracket_scope(until);
        self.read_reply()
    }

    fn read_reply(&mut self) -> Result<bool, Error> {
        if self.broken {
            return Err(Error::Unreadable);
        }
        if self.ended {
            return Ok(false);
        }
        let read = self.next_reply();
        if read.is_err() {
            self.broken = true;
        }
        read
    }

    fn next_reply(&mut self) -> Result<bool, Error> {
        let sequence = self.replies.sequence_number().ok_or(Error::Unreadable)?;
        // Not the cookie's iterator: that one gives up its sequence on the
        // first error, so a reply that is merely not here yet would lose
        // the rest of the stream.
        let reply = match self.wire.wait_for_reply_or_raw_error(sequence) {
            Ok(ReplyOrError::Reply(reply)) => reply,
            Ok(ReplyOrError::Error(_)) => return Err(Error::Unreadable),
            Err(error) => {
                // A reply not here by the deadline leaves the wire intact.
                return if read_reply_timed_out(&ReplyError::from(error)) {
                    Ok(false)
                } else {
                    Err(Error::Connection)
                };
            }
        };
        let (reply, _) =
            record::EnableContextReply::try_parse(&reply).map_err(|_| Error::Unreadable)?;
        if reply.category == END_OF_DATA {
            self.ended = true;
            return Ok(false);
        }
        self.replies_read += 1;
        if self.replies_read > MAX_REPLIES || reply.xid_base == 0 || reply.data.len() > 256 {
            return Err(Error::Unreadable);
        }
        match reply.category {
            FROM_SERVER => self.read_deliveries(&reply),
            FROM_CLIENT => self.read_allows(&reply),
            _ => Err(Error::Unreadable),
        }?;
        Ok(true)
    }

    fn read_deliveries(&mut self, reply: &record::EnableContextReply) -> Result<(), Error> {
        let (packets, remainder) = reply.data.as_chunks::<32>();
        if !remainder.is_empty() {
            return Err(Error::Unreadable);
        }
        for packet in packets {
            let (event, _) = ButtonPressEvent::try_parse(packet).map_err(|_| Error::Unreadable)?;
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
            self.records.push(Recorded::Delivery(ButtonDelivery {
                recipient: reply.xid_base,
                event: word(event.event),
                root: word(event.root),
                time: word(event.time),
                detail: event.detail,
                down: event.response_type == xproto::BUTTON_PRESS_EVENT,
            }));
        }
        Ok(())
    }

    /// Keep the opcode, mode byte and client base of each recorded request.
    /// The length field is read only to step to the next request.
    fn read_allows(&mut self, reply: &record::EnableContextReply) -> Result<(), Error> {
        let mut rest = reply.data.as_slice();
        while let [opcode, minor, low, high, ..] = *rest {
            let units = u16::from_ne_bytes([low, high]);
            let units = if reply.client_swapped {
                units.swap_bytes()
            } else {
                units
            };
            // Zero is the BIG-REQUESTS form, which no selected request needs.
            let length = usize::from(units) * 4;
            if length < 4 || length > rest.len() {
                return Err(Error::Unreadable);
            }
            let (request, next) = rest.split_at(length);
            let xinput = Some(opcode) == self.xinput;
            let (kind, mode_at) = match opcode {
                xproto::ALLOW_EVENTS_REQUEST => (AllowKind::Core, 1),
                _ if xinput && minor == xinput::XI_ALLOW_EVENTS_REQUEST => (AllowKind::XInput2, 10),
                _ if xinput && minor == xinput::ALLOW_DEVICE_EVENTS_REQUEST => {
                    (AllowKind::XInput1, 8)
                }
                _ => return Err(Error::Unreadable),
            };
            self.records.push(Recorded::Allow(AllowRequest {
                client: reply.xid_base,
                kind,
                mode: *request.get(mode_at).ok_or(Error::Unreadable)?,
            }));
            rest = next;
        }
        if rest.is_empty() {
            Ok(())
        } else {
            Err(Error::Unreadable)
        }
    }

    pub fn deliveries(mut self) -> Result<Vec<ButtonDelivery>, Error> {
        self.stop()?;
        while self.read_reply()? {}
        if !self.ended {
            return Err(Error::Unreadable);
        }
        Ok(self
            .records
            .iter()
            .filter_map(|record| match record {
                Recorded::Delivery(delivery) => Some(*delivery),
                Recorded::Allow(_) => None,
            })
            .collect())
    }
}
