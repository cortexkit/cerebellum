//! Whether anyone but us used the computer since a sequence's idle reading, as
//! far as Windows' last-input time shows it.
//!
//! Windows moves that time for every key press, mouse move, touch and pen
//! contact of the session, ours included, whether or not a hook or Raw Input
//! hears of it. A sequence that posts only its marker therefore moves it once.
//! Any other change is someone else's input.
//!
//! The time is on the `GetTickCount` clock, which moves in steps. A touch that
//! begins and ends within the same step as the marker can't be told from the
//! marker. A longer one moves the time again when the finger moves or lifts.
//! The marker may take one step at most to come back, so that this blind spot
//! stays shorter than any tap of a finger. When Windows sets the time later
//! than that, the carry is lost, and the next action waits for a real pause.

use crate::dispatch::MarkerTailEvidence;
use crate::platform::IdleReading;

/// The longest step of `GetTickCount`.
const TICK_STEP_MS: u32 = 16;

/// The last-input time of one sequence. All values are `GetTickCount` times,
/// which wrap, so only their differences are compared.
#[derive(Debug)]
pub(crate) struct InputTrail {
    /// The last input at the idle reading.
    start: Option<u32>,
    /// Just before the marker was sent, if nothing had arrived since `start`.
    marker_sent: Option<u32>,
    /// Just after the hooks reported the marker.
    marker_seen: Option<u32>,
}

impl InputTrail {
    pub(crate) fn new(last_input: Option<u32>) -> Self {
        Self {
            start: last_input,
            marker_sent: None,
            marker_seen: None,
        }
    }

    /// Call right before the marker is sent. A second marker ends the trail.
    pub(crate) fn before_marker(&mut self, last_input: Option<u32>, now: u32) {
        let first = self.marker_sent.is_none() && self.marker_seen.is_none();
        self.marker_sent = (first && last_input == self.start).then_some(now);
        self.marker_seen = None;
    }

    pub(crate) fn marker_seen(&mut self, now: u32) {
        self.marker_seen = Some(now);
    }

    /// The time since the last input that isn't our marker, or `None` if there
    /// may have been some since the idle reading.
    pub(crate) fn others_idle_ms(&self, last_input: Option<u32>, now: u32) -> Option<u32> {
        let (start, sent) = (self.start?, self.marker_sent?);
        let echo = self.marker_seen?.wrapping_sub(sent);
        let marker_only = echo <= TICK_STEP_MS && last_input?.wrapping_sub(sent) <= echo;
        marker_only.then(|| now.wrapping_sub(start))
    }

    /// The evidence for [`finish_marker_sequence`]. `alone` says that the hooks
    /// missed nothing and that neither they nor the touch count saw anyone.
    ///
    /// [`finish_marker_sequence`]: crate::dispatch::finish_marker_sequence
    pub(crate) fn tail_evidence(
        &self,
        alone: bool,
        last_input: Option<u32>,
        now: u32,
    ) -> MarkerTailEvidence {
        MarkerTailEvidence {
            observer_live: alone,
            deliberate_idle: IdleReading::Milliseconds(
                self.others_idle_ms(last_input, now).unwrap_or(0).into(),
            ),
        }
    }
}
