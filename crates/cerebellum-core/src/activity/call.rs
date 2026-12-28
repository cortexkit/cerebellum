//! What the log says about one call.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

use super::{ActivityLog, Begun, Code, Detail, Place, Who};

/// The log's view of one call, from its admission to its reply. Each effect of the call
/// has a line where it begins and one where it ends. A call that had no effect, because
/// it only read something or was refused, has one line in all. That line says
/// `not_finished` if the call was dropped without a reply.
pub struct CallLog {
    log: ActivityLog,
    who: Who,
    what: Code,
    place: Mutex<Place>,
    /// Whether the call already has its lines and needs none for itself.
    said: AtomicBool,
}

impl CallLog {
    pub fn new(log: &ActivityLog, who: Who, what: Code) -> Self {
        Self {
            log: log.clone(),
            who,
            what,
            place: Mutex::new(Place::unknown()),
            said: AtomicBool::new(false),
        }
    }

    /// Where the following lines happen. Most calls learn it only after they looked up
    /// their app or page, and a navigation changes it.
    pub fn at(&self, place: Place) {
        *self.place.lock().unwrap_or_else(PoisonError::into_inner) = place;
    }

    /// An effect begins now. Call it directly before.
    pub fn begin(&self) -> Begun {
        self.said.store(true, Relaxed);
        self.log
            .begin(self.who.clone(), self.what.clone(), self.place())
    }

    /// The call has its reply. `details` count only for a call that had no effect.
    pub fn end(self, how: Code, details: &[Detail]) {
        self.say(how, details);
    }

    /// Finish a call shared with a worker that may outlive its requester.
    pub fn finish(&self, how: Code, details: &[Detail]) {
        self.say(how, details);
    }

    fn say(&self, how: Code, details: &[Detail]) {
        if !self.said.swap(true, Relaxed) {
            let (who, what) = (self.who.clone(), self.what.clone());
            self.log.note_with(who, what, self.place(), how, details);
        }
    }

    fn place(&self) -> Place {
        self.place
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for CallLog {
    fn drop(&mut self) {
        self.say(Code::new("not_finished"), &[]);
    }
}
