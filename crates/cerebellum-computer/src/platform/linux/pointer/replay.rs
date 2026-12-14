//! Before a pointer release, wait for a window manager to replay our press.
//!
//! A window manager can hold a synchronous passive button grab on the
//! clicked window. Our press then activates that grab and freezes the
//! pointer until the window manager hands the press on (replays it). A
//! release posted before that replay queues behind the frozen device, so
//! the drain after the release has no raw echo, the release cannot be
//! verified, and the seat's observer is lost for later calls too.
//!
//! The press already runs inside a RECORD capture. That capture also
//! records grab-release requests (core `AllowEvents`, `XIAllowEvents`,
//! `XAllowDeviceEvents`) from every client, keeping only each request's
//! opcode, mode byte and client base (the resource-ID prefix that names the
//! sending X client). When the server delivered a core
//! press with our press's time to a client other than the target's, that
//! client holds a grab: wait until it sends a grab-release request that lets
//! the pointer go (replay or async; a sync mode refreezes on the next event,
//! which would be our release, so it does not end the wait). Otherwise the
//! release is posted as before, without a wait.
//!
//! A window manager that grabs through XI2 (Mutter on X11) gets no wait:
//! RECORD does not show its deliveries, and on the real posting path its
//! replays were measured to land before our release. If one is still late,
//! the late release drain in the input observer can keep the seat.
//!
//! A request is recorded before the server runs it. A round trip on the
//! posting connection after the recorded request orders our release after
//! the request ran. It does not prove the device thawed (a replay can
//! activate another passive grab); the release's own echo still decides.
//!
//! Nothing here takes a server grab, sends input or posts the release, so
//! the window manager is free to run and the release still goes out exactly
//! once: through the normal posting path, or through the held-button
//! cleanup when the wait is stopped. The wait only reads the record stream,
//! with a monotonic deadline.

use std::time::{Duration, Instant};

use cerebellum_linux::x11::{self, AllowKind, AllowRequest, ButtonCapture, Recorded};

use super::Seat;

/// The longest the wait lasts after the press. It stays below common
/// long-press thresholds (GTK uses 500 ms), so waiting never turns a click
/// into a long press.
pub(super) const PRESS_BOUND: Duration = Duration::from_millis(250);

/// How long before a fronted call's posting cutoff the wait ends. It leaves
/// room for the release step's checks and its commit before the cutoff; one
/// X11 I/O limit, the allowance the release transaction gets for its setup.
/// A release that still misses the commit goes out through the held-button
/// cleanup, as before.
pub(super) const REPLAY_WAIT_RELEASE_RESERVE: Duration = x11::IO_LIMIT;

/// The longest single read of the record stream, so that a stop or person
/// input is noticed between reads.
const SLICE: Duration = Duration::from_millis(2);

/// How long a read for records already on their way may take. A reply
/// that is ready returns at once; this only bounds an empty read.
const DRAIN: Duration = Duration::from_millis(1);

/// What the posting path knows about the press being released.
pub(super) struct Press {
    /// Server time of the press's raw echo.
    pub time: Option<u32>,
    /// The target window's client base, as XRes proved it.
    pub approved_client: Option<u32>,
    /// Taken just before the press was posted.
    pub posted_at: Instant,
}

/// When the wait ends at the latest: 250 ms after the press, or earlier so
/// that the release can still be committed before a fronted call's cutoff.
pub(super) fn wait_end(press: &Press, reserve_start: Option<Instant>) -> Instant {
    let end = press.posted_at + PRESS_BOUND;
    reserve_start.map_or(end, |cutoff| {
        end.min(
            cutoff
                .checked_sub(REPLAY_WAIT_RELEASE_RESERVE)
                .unwrap_or(cutoff),
        )
    })
}

/// Wait, bounded by `end`, until the recorded grab (if any) has let our
/// press go. `stop` runs between reads; its refusal ends the wait with that
/// refusal and nothing posted, so the caller's held-button cleanup sends the
/// release. Expiry, a capture that cannot be read, or no capture at all end
/// the wait without error: the release is then posted as before.
pub(super) fn await_press_replay(
    seat: &Seat,
    capture: &mut Option<ButtonCapture<'_>>,
    press: &Press,
    end: Instant,
    stop: &mut dyn FnMut() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let Some(capture) = capture.as_mut() else {
        return Ok(());
    };
    let x = &seat.connection;
    let mut watch = Watch::new(press.approved_client, press.time);
    // Order the first read after everything the server has run so far,
    // including the press itself and its delivery.
    if x.check().is_err() {
        return Ok(());
    }
    loop {
        stop()?;
        if drain(capture).is_err() {
            return Ok(());
        }
        watch.take(capture.records());
        match watch.step() {
            Step::Post => return Ok(()),
            Step::Confirm => {
                // The release must follow the recorded request's handler.
                let _ = x.check();
                return Ok(());
            }
            Step::Wait => {
                let now = Instant::now();
                if now >= end {
                    // Leaving the button held would be worse than an
                    // unverified release: post it anyway.
                    return Ok(());
                }
                if capture.read_before(end.min(now + SLICE)).is_err() {
                    return Ok(());
                }
            }
        }
    }
}

/// Take every record reply already on its way.
fn drain(capture: &mut ButtonCapture<'_>) -> Result<(), x11::Error> {
    while capture.read_before(Instant::now() + DRAIN)? {}
    Ok(())
}

/// Whether a grab-release request lets a frozen pointer go. Core modes name
/// the device: only the pointer's async and replay modes (and AsyncBoth)
/// count; keyboard-only modes leave the pointer frozen. The XI modes are
/// read without their device (only the mode byte is kept), so every async
/// and replay mode counts. Sync modes refreeze on the next event, which is
/// our release, and touch modes do not apply to a button.
fn ends_freeze(request: AllowRequest) -> bool {
    match request.kind {
        // AsyncPointer, ReplayPointer, AsyncBoth.
        AllowKind::Core => matches!(request.mode, 0 | 2 | 6),
        // XIAsyncDevice, XIReplayDevice, XIAsyncPairedDevice, XIAsyncPair.
        AllowKind::XInput2 => matches!(request.mode, 0 | 2 | 3 | 4),
        // AsyncThisDevice, ReplayThisDevice, AsyncOtherDevices, AsyncAll.
        AllowKind::XInput1 => matches!(request.mode, 0 | 2 | 3 | 4),
    }
}

/// What the records read so far say about a grab holding our press.
struct Watch {
    approved: Option<u32>,
    press_time: Option<u32>,
    /// The client a core press with our time went to instead of the target.
    grab: Option<u32>,
    /// That client has since sent a request that lets the pointer go.
    grab_released: bool,
    read: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Nothing the server shows holds the press.
    Post,
    /// The grab let the press go: confirm with a round trip, then post.
    Confirm,
    /// Keep reading the stream, until the bound.
    Wait,
}

impl Watch {
    fn new(approved: Option<u32>, press_time: Option<u32>) -> Self {
        Self {
            approved,
            press_time,
            grab: None,
            grab_released: false,
            read: 0,
        }
    }

    /// Fold in the records not seen yet, in recorded order. A request counts
    /// for the grab only when recorded after the grab's delivery.
    fn take(&mut self, records: &[Recorded]) {
        for record in &records[self.read.min(records.len())..] {
            match *record {
                Recorded::Delivery(delivery)
                    if self.grab.is_none()
                        && delivery.down
                        && Some(delivery.time) == self.press_time
                        && self
                            .approved
                            .is_some_and(|approved| approved != delivery.recipient) =>
                {
                    self.grab = Some(delivery.recipient);
                }
                Recorded::Allow(request) if Some(request.client) == self.grab => {
                    self.grab_released |= ends_freeze(request);
                }
                Recorded::Delivery(_) | Recorded::Allow(_) => {}
            }
        }
        self.read = records.len();
    }

    fn step(&self) -> Step {
        match (self.grab, self.grab_released) {
            (None, _) => Step::Post,
            (Some(_), true) => Step::Confirm,
            (Some(_), false) => Step::Wait,
        }
    }
}

#[cfg(test)]
mod tests;
