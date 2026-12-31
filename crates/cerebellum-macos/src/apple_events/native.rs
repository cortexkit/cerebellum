//! Own and dispose of descriptors in the packed C layout used by Apple Event Manager.

use std::ffi::{c_long, c_void};
use std::ptr;
use std::time::{Duration, Instant};

use super::{events_open, RunningProcess};

pub(crate) type Code = u32;
pub(crate) const fn code(bytes: &[u8; 4]) -> Code {
    u32::from_be_bytes(*bytes)
}

pub(crate) const NULL: Code = code(b"null");
pub(crate) const OBJECT: Code = code(b"obj ");
pub(crate) const TYPE: Code = code(b"type");
pub(crate) const ENUM: Code = code(b"enum");
pub(crate) const INTEGER: Code = code(b"long");
/// Mail answers Make with an id of this 64-bit type, although the ids it lists
/// are of the 32-bit one.
pub(crate) const WIDE_INTEGER: Code = code(b"comp");
pub(crate) const DIRECT: Code = code(b"----");
pub(crate) const NOT_FOUND: i32 = -1701;
pub(crate) const SEND_TIMEOUT_STATUS: i32 = -1712;

const WILDCARD: Code = code(b"****");
const UTF8: Code = code(b"utf8");
const LONG_DATE: Code = code(b"ldt ");
const BOOLEAN: Code = code(b"bool");
const LIST: Code = code(b"list");

#[repr(C, packed(2))]
struct RawDesc {
    kind: Code,
    handle: *mut c_void,
}

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn AECreateDesc(kind: Code, bytes: *const c_void, len: c_long, out: *mut RawDesc) -> i16;
    fn AEDisposeDesc(desc: *mut RawDesc) -> i16;
    fn AECreateList(data: *const c_void, len: c_long, record: u8, out: *mut RawDesc) -> i16;
    fn AECountItems(list: *const RawDesc, count: *mut c_long) -> i16;
    fn AEGetNthDesc(
        list: *const RawDesc,
        index: c_long,
        kind: Code,
        keyword: *mut Code,
        out: *mut RawDesc,
    ) -> i16;
    fn AEGetDescDataSize(desc: *const RawDesc) -> c_long;
    fn AEGetDescData(desc: *const RawDesc, bytes: *mut c_void, len: c_long) -> i32;
    fn AECoerceDesc(desc: *const RawDesc, kind: Code, out: *mut RawDesc) -> i16;
    fn AEPutParamDesc(record: *mut RawDesc, key: Code, value: *const RawDesc) -> i16;
    fn AEGetParamDesc(record: *const RawDesc, key: Code, kind: Code, out: *mut RawDesc) -> i16;
    #[cfg(test)]
    fn AEGetAttributeDesc(event: *const RawDesc, key: Code, kind: Code, out: *mut RawDesc) -> i16;
    fn AECreateAppleEvent(
        class: Code,
        event: Code,
        target: *const RawDesc,
        return_id: i16,
        transaction_id: i32,
        out: *mut RawDesc,
    ) -> i16;
    fn CreateObjSpecifier(
        class: Code,
        container: *mut RawDesc,
        form: Code,
        key: *mut RawDesc,
        dispose_inputs: u8,
        out: *mut RawDesc,
    ) -> i16;
    fn AEDeterminePermissionToAutomateTarget(
        target: *const RawDesc,
        class: Code,
        event: Code,
        ask: u8,
    ) -> i32;
    fn UCConvertLongDateTimeToCFAbsoluteTime(long: i64, absolute: *mut f64) -> i32;
    #[cfg(test)]
    fn UCConvertCFAbsoluteTimeToLongDateTime(absolute: f64, long: *mut i64) -> i32;
    fn AESendMessage(event: *const RawDesc, reply: *mut RawDesc, mode: i32, ticks: c_long) -> i32;
    #[cfg(feature = "desk-probe")]
    fn CreateRangeDescriptor(
        start: *mut RawDesc,
        stop: *mut RawDesc,
        dispose_inputs: u8,
        out: *mut RawDesc,
    ) -> i16;
    fn CreateCompDescriptor(
        operator: Code,
        left: *mut RawDesc,
        right: *mut RawDesc,
        dispose_inputs: u8,
        out: *mut RawDesc,
    ) -> i16;
    #[cfg(feature = "desk-probe")]
    fn CreateLogicalDescriptor(
        terms: *mut RawDesc,
        operator: Code,
        dispose_inputs: u8,
        out: *mut RawDesc,
    ) -> i16;
    fn AEPutDesc(list: *mut RawDesc, index: c_long, value: *const RawDesc) -> i16;
    #[cfg(feature = "desk-probe")]
    fn AESizeOfFlattenedDesc(desc: *const RawDesc) -> c_long;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendError {
    Closed,
    TimedOut,
    Status(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplyError {
    Malformed,
    Status(i32),
}

/// macOS's status for sending the process any event: 0 for allowed, -1743 for
/// refused, -1744 for never asked and -600 for a process that is gone. This
/// sends no event. If it may ask, it waits for the person's answer.
pub(crate) fn permission(process: &RunningProcess, may_ask: bool) -> Result<i32, PermissionError> {
    if !events_open() {
        return Err(PermissionError::Closed);
    }
    let target = Desc::process(process.pid()).map_err(|_| PermissionError::Address)?;
    if may_ask && process.same_process().is_err() {
        return Err(PermissionError::IdentityChanged);
    }
    Ok(permission_for(&target, may_ask))
}

pub(crate) enum PermissionError {
    Closed,
    Address,
    IdentityChanged,
}

fn permission_for(target: &Desc, may_ask: bool) -> i32 {
    // SAFETY: the live target is only read; wildcards ask about the app, not an event.
    unsafe {
        AEDeterminePermissionToAutomateTarget(&target.0, WILDCARD, WILDCARD, u8::from(may_ask))
    }
}

/// How an event is sent. `may_ask` says whether macOS may ask the person if this
/// program may control the application.
pub(crate) const fn send_mode(may_ask: bool) -> i32 {
    // Wait for a reply without requesting interaction, switching layers,
    // reconnecting to the target app, or recording the event in a script recorder.
    const MODE: i32 = 0x0000_0003 | 0x0000_0010 | 0x0000_0080 | 0x0000_1000;
    // kAEDoNotPromptForUserConsent: the send fails with -1744 instead.
    const DO_NOT_ASK: i32 = 0x0002_0000;
    if may_ask {
        MODE
    } else {
        MODE | DO_NOT_ASK
    }
}

/// See [`send_mode`]. A `bool` says whether macOS may ask the person.
pub(crate) struct SendMode(i32);

impl SendMode {
    /// For the event that asks Mail to quit while nobody is there. macOS asks
    /// nothing, but Mail may: with unsaved text it has to, instead of deciding
    /// about the text by itself. It isn't allowed to come to the front for that.
    pub(crate) const QUIT: Self = {
        const NEVER_INTERACT: i32 = 0x0000_0010;
        const CAN_INTERACT: i32 = 0x0000_0020;
        Self(send_mode(false) & !NEVER_INTERACT | CAN_INTERACT)
    };

    #[cfg(test)]
    pub(crate) fn flags(self) -> i32 {
        self.0
    }
}

impl From<bool> for SendMode {
    fn from(may_ask: bool) -> Self {
        Self(send_mode(may_ask))
    }
}

pub(crate) struct Desc(RawDesc);

impl Drop for Desc {
    fn drop(&mut self) {
        // SAFETY: every descriptor is initialized and owned by exactly one Desc.
        unsafe { AEDisposeDesc(&mut self.0) };
    }
}

fn status(status: i32) -> Result<(), i32> {
    if status == 0 {
        Ok(())
    } else {
        Err(status)
    }
}

impl Desc {
    fn empty() -> Self {
        Self(RawDesc {
            kind: NULL,
            handle: ptr::null_mut(),
        })
    }

    fn output(f: impl FnOnce(*mut RawDesc) -> i16) -> Result<Self, i32> {
        let mut out = Self::empty();
        status(i32::from(f(&mut out.0)))?;
        Ok(out)
    }

    pub(crate) fn data(kind: Code, bytes: &[u8]) -> Result<Self, i32> {
        // SAFETY: the manager copies exactly `len` initialized bytes.
        Self::output(|out| unsafe {
            AECreateDesc(kind, bytes.as_ptr().cast(), bytes.len() as c_long, out)
        })
    }

    pub(crate) fn kind(&self) -> Code {
        self.0.kind
    }

    pub(crate) fn text(value: &str) -> Result<Self, i32> {
        Self::data(UTF8, value.as_bytes())
    }

    pub(crate) fn tagged(kind: Code, value: Code) -> Result<Self, i32> {
        Self::data(kind, &value.to_ne_bytes())
    }

    pub(crate) fn boolean(value: bool) -> Result<Self, i32> {
        Self::data(BOOLEAN, &[u8::from(value)])
    }

    pub(crate) fn record() -> Result<Self, i32> {
        // SAFETY: no shared list data is supplied (null pointer, zero length),
        // and out points to an initialized empty descriptor.
        Self::output(|out| unsafe { AECreateList(ptr::null(), 0, 1, out) })
    }

    pub(crate) fn coerce(&self, kind: Code) -> Result<Self, i32> {
        // SAFETY: the input is live and the output slot is initialized.
        Self::output(|out| unsafe { AECoerceDesc(&self.0, kind, out) })
    }

    pub(crate) fn put(&mut self, key: Code, value: &Self) -> Result<(), i32> {
        // SAFETY: both descriptors are live; Apple Event Manager copies value into the record.
        status(i32::from(unsafe {
            AEPutParamDesc(&mut self.0, key, &value.0)
        }))
    }

    pub(crate) fn get(&self, key: Code) -> Result<Self, i32> {
        // SAFETY: the getter creates a copy and writes it into the initialized out descriptor.
        Self::output(|out| unsafe { AEGetParamDesc(&self.0, key, WILDCARD, out) })
    }

    #[cfg(test)]
    pub(crate) fn attribute(&self, key: Code) -> Result<Self, i32> {
        // SAFETY: the getter creates an owned copy in the initialized out descriptor.
        Self::output(|out| unsafe { AEGetAttributeDesc(&self.0, key, WILDCARD, out) })
    }

    /// How many entries a record or an event has.
    #[cfg(test)]
    pub(crate) fn entries(&self) -> Result<c_long, i32> {
        let mut count = 0;
        // SAFETY: the descriptor is live and count is writable.
        status(i32::from(unsafe { AECountItems(&self.0, &mut count) }))?;
        Ok(count)
    }

    fn process(pid: i32) -> Result<Self, i32> {
        Self::data(code(b"kpid"), &pid.to_ne_bytes())
    }

    pub(crate) fn event(pid: i32, class: Code, kind: Code) -> Result<Self, i32> {
        let target = Self::process(pid)?;
        // SAFETY: target is live; -1 selects an automatic return id; out receives ownership.
        Self::output(|out| unsafe { AECreateAppleEvent(class, kind, &target.0, -1, 0, out) })
    }

    pub(crate) fn object(
        class: Code,
        mut container: Self,
        form: Code,
        mut key: Self,
    ) -> Result<Self, i32> {
        // SAFETY: both input descriptors are live; disposeInputs=0 leaves them owned here.
        Self::output(|out| unsafe {
            CreateObjSpecifier(class, &mut container.0, form, &mut key.0, 0, out)
        })
    }

    /// The elements from `start` to `stop`, both included.
    #[cfg(feature = "desk-probe")]
    pub(crate) fn range(mut start: Self, mut stop: Self) -> Result<Self, i32> {
        // SAFETY: both input descriptors are live; disposeInputs=0 leaves them owned here.
        Self::output(|out| unsafe { CreateRangeDescriptor(&mut start.0, &mut stop.0, 0, out) })
    }

    /// The test `left operator right` that selects elements by a property.
    pub(crate) fn comparison(operator: Code, mut left: Self, mut right: Self) -> Result<Self, i32> {
        // SAFETY: both input descriptors are live; disposeInputs=0 leaves them owned here.
        Self::output(|out| unsafe {
            CreateCompDescriptor(operator, &mut left.0, &mut right.0, 0, out)
        })
    }

    pub(crate) fn list(values: &[Self]) -> Result<Self, i32> {
        // SAFETY: no shared list data is supplied (null pointer, zero length),
        // and out points to an initialized empty descriptor.
        let mut list = Self::output(|out| unsafe { AECreateList(ptr::null(), 0, 0, out) })?;
        for value in values {
            // SAFETY: both descriptors are live; index 0 appends a copy of value.
            status(i32::from(unsafe { AEPutDesc(&mut list.0, 0, &value.0) }))?;
        }
        Ok(list)
    }

    /// Joins tests with `AND ` or `OR  `, or turns the only one round with
    /// `NOT `.
    #[cfg(feature = "desk-probe")]
    pub(crate) fn logical(operator: Code, tests: &[Self]) -> Result<Self, i32> {
        let mut tests = Self::list(tests)?;
        // SAFETY: the input list is live; disposeInputs=0 leaves it owned here.
        Self::output(|out| unsafe { CreateLogicalDescriptor(&mut tests.0, operator, 0, out) })
    }

    /// How many bytes this descriptor takes when it is sent.
    #[cfg(feature = "desk-probe")]
    pub(crate) fn flattened_size(&self) -> usize {
        // SAFETY: a live descriptor is readable by Apple Event Manager.
        usize::try_from(unsafe { AESizeOfFlattenedDesc(&self.0) }).unwrap_or(0)
    }

    pub(crate) fn send<T, E: From<SendError>>(
        &self,
        timeout: Ticks,
        mode: impl Into<SendMode>,
        on_issue: impl FnOnce() -> Result<T, E>,
    ) -> Result<Self, E> {
        if !events_open() {
            return Err(SendError::Closed.into());
        }
        let mut reply = Self::empty();
        let SendMode(mode) = mode.into();
        let handoff = on_issue()?;
        // SAFETY: the event is already constructed and the reply is initialized. The mode
        // asks for a synchronous reply and timeout cannot be zero or an unbounded sentinel.
        let result = unsafe { AESendMessage(&self.0, &mut reply.0, mode, timeout.0) };
        drop(handoff);
        send_status(result)?;
        Ok(reply)
    }

    pub(crate) fn bytes(&self, limit: usize) -> Option<Vec<u8>> {
        // SAFETY: a live descriptor is readable by Apple Event Manager.
        let len = unsafe { AEGetDescDataSize(&self.0) };
        let size = usize::try_from(len).ok().filter(|len| *len <= limit)?;
        let mut output = vec![0; size];
        // SAFETY: the output buffer holds `len` bytes; the manager only writes into it.
        (unsafe { AEGetDescData(&self.0, output.as_mut_ptr().cast(), len) } == 0).then_some(output)
    }

    pub(crate) fn as_text(&self) -> Option<String> {
        self.text_within(512 * 1024)
    }

    /// The text if it has at most this many bytes in UTF-8.
    pub(crate) fn text_within(&self, limit: usize) -> Option<String> {
        match self.kind() {
            UTF8 => String::from_utf8(self.bytes(limit)?).ok(),
            kind if [code(b"utxt"), code(b"ut16"), code(b"TEXT")].contains(&kind) => {
                // Coerce only text encodings, never a specifier or an unrelated scalar.
                let utf8 = self.coerce(UTF8).ok()?;
                String::from_utf8(utf8.bytes(limit)?).ok()
            }
            _ => None,
        }
    }

    /// The `missing value` of AppleScript: there is no such text or date.
    pub(crate) fn is_missing(&self) -> bool {
        self.kind() == NULL || self.as_code(TYPE) == Some(code(b"msng"))
    }

    /// A date as whole seconds since 1970.
    ///
    /// Mail sends the time that a clock in this computer's time zone showed.
    /// This is macOS's own way back. In the hour that such a clock shows twice
    /// when summer time ends, the result can be one hour off, but it is the
    /// same for the same mail.
    pub(crate) fn as_unix_second(&self) -> Option<i64> {
        const UNIX_SECOND_2001: i64 = 978_307_200;
        let long = i64::from_ne_bytes(self.fixed_data(LONG_DATE)?);
        let mut absolute = 0.0;
        // SAFETY: the output is a live f64.
        let status = unsafe { UCConvertLongDateTimeToCFAbsoluteTime(long, &mut absolute) };
        let second = (status == 0 && absolute.is_finite()).then(|| absolute.floor() as i64)?;
        second.checked_add(UNIX_SECOND_2001)
    }

    #[cfg(test)]
    pub(crate) fn date_of_unix_second(second: i64) -> Result<Self, i32> {
        let mut long = 0;
        // SAFETY: the output is a live i64.
        status(unsafe {
            UCConvertCFAbsoluteTimeToLongDateTime((second - 978_307_200) as f64, &mut long)
        })?;
        Self::data(LONG_DATE, &long.to_ne_bytes())
    }

    pub(crate) fn as_code(&self, kind: Code) -> Option<Code> {
        self.fixed_data(kind).map(Code::from_ne_bytes)
    }

    pub(crate) fn fixed_data<const N: usize>(&self, kind: Code) -> Option<[u8; N]> {
        if self.kind() != kind {
            return None;
        }
        self.bytes(N)?.try_into().ok()
    }

    /// A whole number of either size that fits 32 bits.
    pub(crate) fn as_i32(&self) -> Option<i32> {
        match self.kind() {
            WIDE_INTEGER => i64::from_ne_bytes(self.fixed_data(WIDE_INTEGER)?)
                .try_into()
                .ok(),
            _ => self.fixed_data(INTEGER).map(i32::from_ne_bytes),
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self.kind() {
            BOOLEAN => match self.fixed_data(BOOLEAN)? {
                [0] => Some(false),
                [1] => Some(true),
                _ => None,
            },
            kind if kind == code(b"true") => self.fixed_data::<0>(kind).map(|_| true),
            kind if kind == code(b"fals") => self.fixed_data::<0>(kind).map(|_| false),
            _ => None,
        }
    }

    /// The entries of a record, each with its key.
    #[cfg(feature = "desk-probe")]
    pub(crate) fn keyed_entries(&self) -> Option<Vec<(Code, Self)>> {
        if self.kind() != code(b"reco") {
            return None;
        }
        let mut count = 0;
        // SAFETY: the descriptor is a live record and count is writable.
        status(i32::from(unsafe { AECountItems(&self.0, &mut count) })).ok()?;
        (1..=count)
            .map(|index| {
                let mut key = NULL;
                // SAFETY: index is within the reported length, key is writable, and
                // the getter copies the entry into the initialized out descriptor.
                let value = Self::output(|out| unsafe {
                    AEGetNthDesc(&self.0, index, WILDCARD, &mut key, out)
                });
                Some((key, value.ok()?))
            })
            .collect()
    }

    pub(crate) fn items(&self) -> Option<impl Iterator<Item = Option<Self>> + '_> {
        if self.kind() != LIST {
            return None;
        }
        let mut count = 0;
        // SAFETY: the descriptor is a live list and count is writable.
        status(i32::from(unsafe { AECountItems(&self.0, &mut count) })).ok()?;
        Some((1..=count).map(|index| {
            // SAFETY: index is within the reported length; the getter copies the item.
            Self::output(|out| unsafe {
                AEGetNthDesc(&self.0, index, WILDCARD, ptr::null_mut(), out)
            })
            .ok()
        }))
    }
}

fn send_status(status: i32) -> Result<(), SendError> {
    match status {
        0 => Ok(()),
        SEND_TIMEOUT_STATUS => Err(SendError::TimedOut),
        n => Err(SendError::Status(n)),
    }
}

pub(crate) fn reply_status(reply: &Desc) -> Result<(), ReplyError> {
    if reply.kind() != code(b"aevt") {
        return Err(ReplyError::Malformed);
    }
    match reply.get(code(b"errn")) {
        Err(NOT_FOUND) => Ok(()),
        Ok(number) => match number.as_i32() {
            Some(0) => Ok(()),
            Some(n) => Err(ReplyError::Status(n)),
            None => Err(ReplyError::Malformed),
        },
        Err(_) => Err(ReplyError::Malformed),
    }
}

pub(super) fn automation_status(pid: i32, deadline: Instant) -> Result<i32, Option<i32>> {
    if !events_open() {
        return Err(None);
    }
    let target = Desc::process(pid).map_err(Some)?;
    if Instant::now() >= deadline {
        return Err(None);
    }
    Ok(permission_for(&target, false))
}

pub(crate) struct Ticks(c_long);

impl Ticks {
    pub(crate) fn within(timeout: Duration) -> Option<Self> {
        // Apple's timeout units are 1/60 s. Round down so an event can never
        // borrow time from what the caller reserved. Zero is not bounded.
        let ticks = c_long::try_from(timeout.as_nanos() * 60 / 1_000_000_000).ok()?;
        (ticks > 0).then_some(Self(ticks))
    }

    #[cfg(test)]
    pub(crate) fn count(self) -> c_long {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_send_timeout_is_not_a_reply_timeout_or_another_transport_error() {
        let mut reply =
            Desc::event(std::process::id() as i32, code(b"aevt"), code(b"ansr")).unwrap();
        let error = Desc::data(INTEGER, &(-1712_i32).to_ne_bytes()).unwrap();
        reply.put(code(b"errn"), &error).unwrap();

        assert_eq!(send_status(-1712), Err(SendError::TimedOut));
        assert_eq!(reply_status(&reply), Err(ReplyError::Status(-1712)));
        assert_eq!(send_status(-600), Err(SendError::Status(-600)));
        assert_eq!(send_status(0), Ok(()));
    }
}
