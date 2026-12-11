use super::{Connection, Seat};
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Checkpoint {
    FrontPoll,
    FrontReadNone,
    RestoreStart,
    SettleStart,
    SettleReadNone,
    SettleReadTarget,
    WatchStart,
    RestoreSent,
    /// A typing unit refused to start or continue because the input cutoff
    /// was reached or its next tap no longer fits before it.
    InputCutoff,
    /// A down passed every check under the grab and is about to be entered
    /// in the held-key ledger and posted.
    DownAdmitted,
    /// The synchronous return request was refused because its deadline
    /// had passed.
    RestoreMissedDeadline,
    /// The synchronous return request was sent.
    ReturnRequested,
    /// A decision snapshot read X keyboard focus; its other reads follow.
    SnapshotFocusRead,
    /// A decision snapshot finished reading, before any decision on it.
    SnapshotTaken,
    /// The synchronous confirmation rechecked the session before a restack.
    RestackRevalidated,
    /// A typing unit's last pre-grab checks passed; the server grab and its
    /// deadline come next.
    BeforeKeyboardGrab,
    /// The late watch rechecked the session before reporting a restore
    /// that needs no restack.
    LateRestoreRevalidated,
}

type Hook = Box<dyn FnOnce(&Connection) + Send>;

#[derive(Default)]
pub(super) struct Probe(Mutex<Vec<(Checkpoint, Hook)>>, Mutex<Option<u32>>);

pub fn at(seat: &Seat, point: Checkpoint, hook: impl FnOnce(&Connection) + Send + 'static) {
    let mut hooks = seat.restore_probe.0.lock().unwrap();
    assert!(!hooks.iter().any(|(registered, _)| *registered == point));
    hooks.push((point, Box::new(hook)));
}

/// Make the next restore snapshot read of `window`'s record fail, as a
/// transient error such as failing to open its process's `/proc` entry
/// would, while the X wire stays live.
pub fn fail_next_window_read(seat: &Seat, window: u32) {
    *seat.restore_probe.1.lock().unwrap() = Some(window);
}

impl Seat {
    pub(super) fn window_read_fails(&self, window: u32) -> bool {
        let mut armed = self.restore_probe.1.lock().unwrap();
        if *armed == Some(window) {
            *armed = None;
            return true;
        }
        false
    }

    pub(super) fn restore_checkpoint(&self, point: Checkpoint) {
        let hook = {
            let mut hooks = self.restore_probe.0.lock().unwrap();
            hooks
                .iter()
                .position(|(registered, _)| *registered == point)
                .map(|index| hooks.swap_remove(index).1)
        };
        if let Some(hook) = hook {
            hook(&self.connection);
        }
    }
}
