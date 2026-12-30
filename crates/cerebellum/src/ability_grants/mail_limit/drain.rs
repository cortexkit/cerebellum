use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, OnceLock,
};

/// A decision generation. New holds are taken under the store lock, so once
/// a generation is retired a clear drain cannot acquire new work.
#[derive(Default)]
pub(super) struct Drain {
    in_flight: AtomicUsize,
    unsettled: AtomicBool,
    completed: OnceLock<Arc<tokio::sync::Notify>>,
}

impl Drain {
    pub(super) fn hold(self: &Arc<Self>) -> Flight {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        Flight(Arc::clone(self))
    }

    pub(super) fn clear(&self) -> bool {
        self.in_flight.load(Ordering::Acquire) == 0 && !self.unsettled.load(Ordering::Acquire)
    }

    pub(super) fn notify_on_completion(&self, notify: &Arc<tokio::sync::Notify>) {
        self.completed.get_or_init(|| Arc::clone(notify));
    }

    #[cfg(test)]
    pub(super) fn in_flight_for_test(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }
}

pub(crate) struct Flight(Arc<Drain>);

impl Drop for Flight {
    fn drop(&mut self) {
        if self.0.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
            if let Some(notify) = self.0.completed.get() {
                notify.notify_one();
            }
        }
    }
}

/// The real command owns this until its native work and terminal write have
/// finished. Losing the reservation is not evidence that the effect settled.
#[allow(
    dead_code,
    reason = "native commands will own the reservation through settlement"
)]
pub(crate) struct CommandReservation(Option<Flight>);

impl CommandReservation {
    #[allow(
        dead_code,
        reason = "native commands will reserve under the Mail check"
    )]
    pub(super) fn new(flight: Flight) -> Self {
        Self(Some(flight))
    }

    /// Call only after native return and, for a keyed call, the terminal write.
    /// `settled` is false if that write failed or never took place.
    #[allow(
        dead_code,
        reason = "native commands will report the terminal write result"
    )]
    pub(crate) fn finish(mut self, settled: bool) {
        if settled {
            self.0.take();
        }
    }
}

impl Drop for CommandReservation {
    fn drop(&mut self) {
        if let Some(flight) = &self.0 {
            flight.0.unsettled.store(true, Ordering::Release);
        }
    }
}
