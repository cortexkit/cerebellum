//! Coordinates Apple's blocking permission question with passive permission reads.

use std::sync::{Arc, LazyLock, Mutex};

pub(crate) static QUESTION: LazyLock<Arc<Question>> = LazyLock::new(Arc::default);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Busy {
    Checking,
    Asking,
}

#[derive(Default)]
pub(crate) struct Question(Mutex<Option<Busy>>);

impl Question {
    pub(crate) fn check(self: &Arc<Self>) -> Result<Check, Busy> {
        let mut busy = self.0.lock().unwrap();
        if let Some(busy) = *busy {
            return Err(busy);
        }
        *busy = Some(Busy::Checking);
        Ok(Check {
            question: Arc::clone(self),
        })
    }
}

pub(crate) struct Check {
    question: Arc<Question>,
}

impl Check {
    pub(crate) fn asking(&self) {
        *self.question.0.lock().unwrap() = Some(Busy::Asking);
    }
}

impl Drop for Check {
    fn drop(&mut self) {
        *self.question.0.lock().unwrap() = None;
    }
}
