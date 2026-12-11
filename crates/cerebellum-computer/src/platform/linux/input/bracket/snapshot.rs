//! One consistent reading of the evidence a restore decision rests on.
//!
//! Each decision that reports `restored`, confirms a target landing during
//! settle, or finds nothing to restore reads everything it needs from one
//! [`Snapshot`], taken under one server grab on the seat connection. It never
//! combines observations from different moments, so a window manager change
//! between two reads cannot make them look consistent.

use super::{ancestors, Restore, WindowRecord, GRAB_LIMIT, UNAVAILABLE};
use cerebellum_linux::x11;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) struct WindowState {
    /// Mapped and viewable, with the same owner process generation.
    pub(super) viewable: bool,
    /// The same window incarnation this restore recorded.
    pub(super) current: bool,
}

impl WindowState {
    pub(super) fn usable(self) -> bool {
        self.viewable && self.current
    }

    fn read(window: &WindowRecord) -> Result<Self, &'static str> {
        #[cfg(feature = "test-support")]
        if window.seat.window_read_fails(window.id) {
            return Err(UNAVAILABLE);
        }
        Ok(Self {
            viewable: window.viewable_incarnation().map_err(|_| UNAVAILABLE)?,
            current: window.current_incarnation()?,
        })
    }
}

pub(super) struct Snapshot {
    pub(super) active: Option<u32>,
    /// The sequence of the active-window read, so the late watch can tie a
    /// `None` to its notification.
    pub(super) sequence: u64,
    /// The keyboard focus window and its ancestors; empty when focus is
    /// None or PointerRoot.
    focus: Vec<u32>,
    pub(super) stack: Vec<u32>,
    /// Person input arrived since the bracket's first sample, as of this
    /// snapshot's input drain.
    pub(super) person: bool,
    pub(super) target: WindowState,
    /// A read error for the previous or upper-neighbour window is kept, not
    /// fatal: only decisions about that window fail on it.
    pub(super) previous: Option<Result<WindowState, &'static str>>,
    pub(super) above: Option<Result<WindowState, &'static str>>,
}

impl Snapshot {
    /// Whether X keyboard focus is on `window` or inside it.
    pub(super) fn focus_in(&self, window: u32) -> bool {
        self.focus.contains(&window)
    }

    /// Whether the target is back directly below its original upper
    /// neighbour. This is stacking only; it says nothing about focus.
    pub(super) fn stack_restored(&self, target: u32, above: Option<u32>) -> bool {
        self.stack
            .iter()
            .position(|&id| id == target)
            .is_some_and(|index| self.stack.get(index + 1).copied() == above)
    }
}

impl Restore {
    /// Take the server grab, read a snapshot and run `decide` on it before
    /// the grab is released, so any request `decide` sends acts on the state
    /// it saw. `None` when the grab or a read fails, including at the grab
    /// cap; callers hand off to the late watch.
    ///
    /// The reads are bounded by the grab cap only. A caller's own deadline
    /// is checked before and after, never in the middle: a deadline landing
    /// mid-request could cut a write and retire the observer wire that the
    /// late watch needs.
    ///
    /// A failure still reports the sequence of a `None` active-window read
    /// it made before failing, so a handoff keeps that evidence.
    pub(super) fn with_snapshot<R>(
        &self,
        decide: impl FnOnce(&Snapshot) -> R,
    ) -> Result<R, Option<u64>> {
        let x = &self.seat.connection;
        // A read admitted before the deadline may finish writing its request,
        // so a deadline that lands mid-request leaves the wire usable.
        let _finish = x11::read_cleanup_scope(self.restore_end);
        let reads = x11::bracket_scope(Instant::now() + GRAB_LIMIT);
        let grab = x.grab_server().map_err(|_| None)?;
        let decided = self.read_snapshot().map(|snapshot| decide(&snapshot));
        release(reads, grab);
        decided
    }

    /// Read every piece of decision evidence. Callers hold the server grab
    /// on the seat connection, and nothing here uses another connection.
    /// The input drain runs last, so it covers input up to every other
    /// read.
    /// On failure, returns the sequence of a `None` active-window read that
    /// came before the failing read.
    pub(super) fn read_snapshot(&self) -> Result<Snapshot, Option<u64>> {
        let (active, sequence) = self.read_active().map_err(|_| None)?;
        let none = active.is_none().then_some(sequence);
        self.read_rest(active, sequence).map_err(|_| none)
    }

    fn read_rest(&self, active: Option<u32>, sequence: u64) -> Result<Snapshot, &'static str> {
        let x = &self.seat.connection;
        let focus = match x.input_focus().map_err(|_| UNAVAILABLE)? {
            Some(focus) => ancestors(x, focus)?,
            None => Vec::new(),
        };
        #[cfg(feature = "test-support")]
        self.seat
            .restore_checkpoint(super::super::restore_fixture::Checkpoint::SnapshotFocusRead);
        let stack = x.client_stack().map_err(|_| UNAVAILABLE)?;
        let target = WindowState::read(&self.target)?;
        let previous = self.previous.as_ref().map(WindowState::read);
        let above = self.above.as_ref().map(WindowState::read);
        let person = self.seat.sample()?.inputs != self.sample.inputs;
        #[cfg(feature = "test-support")]
        self.seat
            .restore_checkpoint(super::super::restore_fixture::Checkpoint::SnapshotTaken);
        Ok(Snapshot {
            active,
            sequence,
            focus,
            stack,
            person,
            target,
            previous,
            above,
        })
    }
}

/// End the reads' deadline before releasing the grab: UngrabServer must not
/// run under a deadline the reads may have used up, or its failure would
/// disconnect the seat and cost the late watch its coverage.
pub(super) fn release(reads: x11::IoScope, grab: x11::ServerGrab<'_>) {
    drop(reads);
    drop(grab);
}
