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

    #[cfg(any(test, permission_fixtures))]
    pub(super) fn in_flight_for_test(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }
}

pub struct Flight(Arc<Drain>);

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
pub struct CommandReservation(Option<Flight>);

impl CommandReservation {
    #[cfg(any(mail_command_worker, test, permission_fixtures))]
    pub(super) fn new(flight: Flight) -> Self {
        Self(Some(flight))
    }

    /// Call only after native return and, for a keyed call, the terminal write.
    /// `settled` is false if that write failed or never took place.
    pub fn finish(mut self, settled: bool) {
        if settled {
            self.0.take();
        }
    }
}

/// Native return and the terminal journal write can happen in either order.
/// A successful write after a failed or missing one cannot clear the drain.
#[derive(Default)]
pub(super) struct CommandSettlement {
    native: Vec<CommandReservation>,
    written: Option<bool>,
    release_admission: Option<ReleaseAdmission>,
}

pub(super) type ReleaseAdmission = Box<dyn FnOnce() + Send>;

impl CommandSettlement {
    #[cfg(all(any(test, permission_fixtures), app_commands_reviewed, mail_reviewed))]
    pub(super) fn write_seen_for_test(&self) -> Option<bool> {
        self.written
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), mail_reviewed)
    ))]
    pub(super) fn native_returned(&mut self, reservation: CommandReservation) {
        if let Some(written) = self.written {
            reservation.finish(written);
        } else {
            self.native.push(reservation);
        }
    }

    pub(super) fn record_finished(&mut self, written: bool) -> Option<ReleaseAdmission> {
        let written = *self.written.get_or_insert(written);
        for reservation in self.native.drain(..) {
            reservation.finish(written);
        }
        self.release_admission.take()
    }

    pub(super) fn worker_returned(
        &mut self,
        keyed: bool,
        release: ReleaseAdmission,
    ) -> Option<ReleaseAdmission> {
        if !keyed || self.written.is_some() {
            Some(release)
        } else {
            self.release_admission = Some(release);
            None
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
