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
//! opcode, mode byte and client base. This module reads it, in two cases:
//!
//! - **Grab seen.** The server delivered a core press with our press's time
//!   to a client other than the target's. That client holds a grab. Wait
//!   until it sends a grab-release request that lets the pointer go (replay
//!   or async; a sync mode refreezes on the next event, which would be our
//!   release, so it does not end the wait).
//! - **Only a replay request seen** (window managers that grab through XI2,
//!   whose deliveries RECORD does not show). A grab-release request from a
//!   client of the window manager's process is taken as a grab in progress.
//!   Such a window manager can send more than one, so wait until none has
//!   come for a quiet interval, and confirm the quiet with the server.
//!
//! When neither shows, the release is posted as before, without a wait.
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

use std::collections::HashMap;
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

/// After the last grab-release request from the window manager's process,
/// how long no further one must come. Mutter was measured sending two
/// replays about 0.3 ms apart for one press, and the slowest measured
/// replay came 8.2 ms after the press.
const QUIET: Duration = Duration::from_millis(5);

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

#[cfg(test)]
thread_local! {
    static QUIET_RULE: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Measurement seam: turn the quiet rule off on this thread, leaving the
/// XI2 case to the late release drain.
#[cfg(test)]
pub(super) fn set_quiet_rule(enabled: bool) {
    QUIET_RULE.set(enabled);
}

fn quiet_rule() -> bool {
    #[cfg(test)]
    let enabled = QUIET_RULE.get();
    #[cfg(not(test))]
    let enabled = true;
    enabled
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
    // XRes answers, looked up only for clients that sent a grab-release
    // request while no grab delivery was seen.
    let mut wm_pid = None;
    let mut pids = HashMap::new();
    let mut from_wm = |client: u32| -> bool {
        let Some(wm) = *wm_pid.get_or_insert_with(|| seat.window_manager_pid()) else {
            return false;
        };
        *pids
            .entry(client)
            .or_insert_with(|| x.owner_pid(client).ok().flatten())
            == Some(wm)
    };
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
        watch.take(capture.records(), Instant::now(), &mut from_wm);
        match watch.step(Instant::now(), quiet_rule()) {
            Step::Post => return Ok(()),
            Step::Confirm => {
                // The release must follow the recorded request's handler.
                if x.check().is_err() || watch.grab.is_some() {
                    return Ok(());
                }
                // Records reach us when the server flushes, not when it
                // runs the request, so silence on our side is weak alone:
                // after the round trip, the stream must show nothing new.
                let before = capture.records().len();
                if drain(capture).is_err() || capture.records().len() == before {
                    return Ok(());
                }
                watch.take(capture.records(), Instant::now(), &mut from_wm);
                watch.restart_quiet(Instant::now());
            }
            Step::Until(until) => {
                let now = Instant::now();
                if now >= end {
                    // Leaving the button held would be worse than an
                    // unverified release: post it anyway.
                    return Ok(());
                }
                let read_end = until.unwrap_or(end).min(end).min(now + SLICE);
                if capture.read_before(read_end).is_err() {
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
    /// When the last grab-release request from the window manager's process
    /// was read, and whether it lets the pointer go.
    wm_allow: Option<(Instant, bool)>,
    read: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Nothing the server shows holds the press.
    Post,
    /// The grab let the press go, or the window manager went quiet: confirm
    /// with a round trip, then post.
    Confirm,
    /// Keep reading the stream until this instant, or until the bound.
    Until(Option<Instant>),
}

impl Watch {
    fn new(approved: Option<u32>, press_time: Option<u32>) -> Self {
        Self {
            approved,
            press_time,
            grab: None,
            grab_released: false,
            wm_allow: None,
            read: 0,
        }
    }

    /// Fold in the records not seen yet, in recorded order. A request counts
    /// for the grab only when recorded after the grab's delivery.
    fn take(&mut self, records: &[Recorded], now: Instant, from_wm: &mut impl FnMut(u32) -> bool) {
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
                Recorded::Delivery(_) => {}
                Recorded::Allow(request) if Some(request.client) == self.grab => {
                    self.grab_released |= ends_freeze(request);
                }
                Recorded::Allow(request) if self.grab.is_none() && from_wm(request.client) => {
                    self.wm_allow = Some((now, ends_freeze(request)));
                }
                Recorded::Allow(_) => {}
            }
        }
        self.read = records.len();
    }

    /// Something new arrived after the quiet was confirmed: the quiet
    /// interval starts again from now.
    fn restart_quiet(&mut self, now: Instant) {
        if let Some((at, _)) = &mut self.wm_allow {
            *at = now;
        }
    }

    fn step(&self, now: Instant, quiet_rule: bool) -> Step {
        if self.grab.is_some() {
            return if self.grab_released {
                Step::Confirm
            } else {
                Step::Until(None)
            };
        }
        match self.wm_allow {
            None => Step::Post,
            Some(_) if !quiet_rule => Step::Post,
            // A sync mode refreezes on our release: wait for one that
            // lets the pointer go.
            Some((_, false)) => Step::Until(None),
            Some((at, true)) if now >= at + QUIET => Step::Confirm,
            Some((at, true)) => Step::Until(Some(at + QUIET)),
        }
    }
}

#[cfg(test)]
mod tests;
