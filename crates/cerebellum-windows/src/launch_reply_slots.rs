//! Per-registration reply state. Only the registration owner can consume it.

use std::collections::BTreeMap;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};

const MAX_PAIRS: usize = 8;
pub(super) const FIRST: u64 = 1 << 52;
pub(super) const END: u64 = 1 << 56;

pub(super) fn contains(corr: u64) -> bool {
    (FIRST..END).contains(&corr)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Support {
    #[default]
    InJob,
    Incomplete,
    Ready,
    LostReader,
}

impl Support {
    pub(super) fn advertised(token: bool, create: bool, settle: bool) -> Self {
        match (token, create, settle) {
            (false, _, _) => Self::InJob,
            (true, true, true) => Self::Ready,
            (true, _, _) => Self::Incomplete,
        }
    }
}

#[derive(Debug)]
pub(super) enum CreateAnswer<T> {
    Created(T),
    Rejected,
}

enum Create<T> {
    Reserved(mpsc::Sender<CreateAnswer<T>>),
    Active(Option<mpsc::Sender<CreateAnswer<T>>>),
    Done,
}

#[derive(PartialEq, Eq)]
enum Settle {
    Reserved,
    Active,
    Done,
}

struct Pair<T> {
    create: Create<T>,
    settle: Settle,
}

impl<T> Pair<T> {
    fn finished(&self) -> bool {
        matches!(self.create, Create::Done) && self.settle == Settle::Done
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Expected {
    Create,
    Settle,
}

pub(super) struct Slots<T> {
    support: Support,
    open: bool,
    // The pinned SDK only allows this process one inherited registration.
    next: u64,
    pairs: BTreeMap<u64, Pair<T>>,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Self {
            support: Support::InJob,
            open: true,
            next: FIRST,
            pairs: BTreeMap::new(),
        }
    }
}

impl<T> Slots<T> {
    pub(super) fn lock(slots: &Mutex<Self>) -> MutexGuard<'_, Self> {
        slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn set_support(&mut self, support: Support) {
        self.support = support;
    }

    pub(super) fn support(&self) -> Support {
        if self.support == Support::Ready && !self.open {
            Support::LostReader
        } else {
            self.support
        }
    }

    pub(super) fn close(&mut self) {
        self.open = false;
        self.pairs.clear();
    }

    pub(super) fn reserve(slots: &Arc<Mutex<Self>>) -> Option<Reservation<T>> {
        let mut state = Self::lock(slots);
        if state.support() != Support::Ready || state.pairs.len() == MAX_PAIRS || state.next == END
        {
            return None;
        }
        let corr = state.next;
        state.next += 2;
        let (send, receive) = mpsc::channel();
        state.pairs.insert(
            corr,
            Pair {
                create: Create::Reserved(send),
                settle: Settle::Reserved,
            },
        );
        Some(Reservation {
            slots: Arc::clone(slots),
            corr,
            receive,
        })
    }

    pub(super) fn expected(&self, corr: u64) -> Option<Expected> {
        let pair = self.pairs.get(&(corr & !1))?;
        match corr & 1 {
            0 if matches!(pair.create, Create::Active(_)) => Some(Expected::Create),
            1 if pair.settle == Settle::Active => Some(Expected::Settle),
            _ => None,
        }
    }

    /// Outer None is not a sent create. Inner None is a sent create whose waiter left.
    pub(super) fn take_create(
        &mut self,
        corr: u64,
        rejected: bool,
    ) -> Option<Option<mpsc::Sender<CreateAnswer<T>>>> {
        if self.expected(corr) != Some(Expected::Create) {
            return None;
        }
        let pair = self.pairs.get_mut(&corr)?;
        let Create::Active(waiter) = std::mem::replace(&mut pair.create, Create::Done) else {
            unreachable!("checked active create");
        };
        if rejected && pair.settle == Settle::Reserved {
            pair.settle = Settle::Done;
        }
        self.remove_finished(corr);
        Some(waiter)
    }

    pub(super) fn take_settle(&mut self, corr: u64) {
        let key = corr & !1;
        if let Some(pair) = self.pairs.get_mut(&key) {
            if corr != key && pair.settle == Settle::Active {
                pair.settle = Settle::Done;
                self.remove_finished(key);
            }
        }
    }

    fn remove_finished(&mut self, corr: u64) {
        if self.pairs.get(&corr).is_some_and(Pair::finished) {
            self.pairs.remove(&corr);
        }
    }
}

pub(super) struct Reservation<T> {
    slots: Arc<Mutex<Slots<T>>>,
    corr: u64,
    receive: mpsc::Receiver<CreateAnswer<T>>,
}

impl<T> Reservation<T> {
    #[cfg(windows)]
    pub(super) fn create_corr(&self) -> u64 {
        self.corr
    }

    #[cfg(windows)]
    pub(super) fn receive(
        &self,
        remaining: std::time::Duration,
    ) -> Result<CreateAnswer<T>, mpsc::RecvTimeoutError> {
        self.receive.recv_timeout(remaining)
    }

    /// Validate the slot before committing, then hold the slot lock through the
    /// nonblocking writer handoff. The reader can only see the slot as active
    /// after the frame is queued. `None` means the slot could not be acquired.
    #[cfg(any(windows, test))]
    pub(super) fn handoff_create<E>(
        &self,
        commit: impl FnOnce() -> Result<(), E>,
        enqueue: impl FnOnce(),
    ) -> Option<Result<(), E>> {
        // The worker has just checked the call's grants. Do not let it wait
        // behind the reader before making the final admission decision.
        let mut slots = self.slots.try_lock().ok()?;
        let pair = slots.pairs.get_mut(&self.corr)?;
        let Create::Reserved(_) = pair.create else {
            return None;
        };
        if let Err(error) = commit() {
            return Some(Err(error));
        }
        enqueue();
        Self::activate_create(pair);
        Some(Ok(()))
    }

    #[cfg(any(windows, test))]
    pub(super) fn handoff_settle(&self, enqueue: impl FnOnce()) -> bool {
        let mut slots = Slots::lock(&self.slots);
        let Some(pair) = slots.pairs.get_mut(&self.corr) else {
            return false;
        };
        if pair.settle != Settle::Reserved || !matches!(pair.create, Create::Done) {
            return false;
        }
        enqueue();
        pair.settle = Settle::Active;
        true
    }

    fn activate_create(pair: &mut Pair<T>) {
        let Create::Reserved(waiter) = std::mem::replace(&mut pair.create, Create::Done) else {
            unreachable!("checked reserved create");
        };
        pair.create = Create::Active(Some(waiter));
    }
}

impl<T> Drop for Reservation<T> {
    fn drop(&mut self) {
        let mut slots = Slots::lock(&self.slots);
        if let Some(pair) = slots.pairs.get_mut(&self.corr) {
            match &mut pair.create {
                Create::Reserved(_) => pair.create = Create::Done,
                Create::Active(waiter) => *waiter = None,
                Create::Done => (),
            }
            if pair.settle == Settle::Reserved {
                pair.settle = Settle::Done;
            }
        }
        slots.remove_finished(self.corr);
    }
}

#[cfg(test)]
mod tests;
