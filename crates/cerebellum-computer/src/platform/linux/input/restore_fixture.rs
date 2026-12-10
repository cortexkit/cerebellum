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
}

type Hook = Box<dyn FnOnce(&Connection) + Send>;

#[derive(Default)]
pub(super) struct Probe(Mutex<Vec<(Checkpoint, Hook)>>);

pub fn at(seat: &Seat, point: Checkpoint, hook: impl FnOnce(&Connection) + Send + 'static) {
    let mut hooks = seat.restore_probe.0.lock().unwrap();
    assert!(!hooks.iter().any(|(registered, _)| *registered == point));
    hooks.push((point, Box::new(hook)));
}

impl Seat {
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
