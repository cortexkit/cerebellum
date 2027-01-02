//! Work that must finish before the process can release its liveness lock.

use std::sync::{Condvar, Mutex};

/// Shared by the module entry point and the work it must wait for.
pub static PROCESS: MustFinishCounter = MustFinishCounter::new();

#[derive(Default)]
pub struct MustFinishCounter {
    state: Mutex<State>,
    zero: Condvar,
}

#[derive(Default)]
struct State {
    count: usize,
    closed: bool,
}

impl MustFinishCounter {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                count: 0,
                closed: false,
            }),
            zero: Condvar::new(),
        }
    }

    /// Acquire just before starting the effect; if closed, do not issue it.
    pub fn try_hold(&self) -> Option<MustFinish<'_>> {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return None;
        }
        state.count += 1;
        Some(MustFinish(self))
    }

    /// Prevent new effects and wait for all admitted effects to finish.
    pub fn close_and_wait(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        drop(
            self.zero
                .wait_while(state, |state| state.count != 0)
                .unwrap(),
        );
    }
}

#[must_use = "keep the guard until the work finishes"]
pub struct MustFinish<'a>(&'a MustFinishCounter);

impl Drop for MustFinish<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.count -= 1;
        if state.count == 0 {
            self.0.zero.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{panic, sync::mpsc, sync::Arc, thread, time::Duration};

    #[test]
    fn counts_each_hold_and_releases_it_on_unwind() {
        let counter = MustFinishCounter::new();
        let first = counter.try_hold().unwrap();
        let panic = panic::catch_unwind(|| {
            let _second = counter.try_hold().unwrap();
            let count = counter.state.lock().unwrap().count;
            assert_eq!(count, 2);
            panic!("the work panicked");
        });
        assert_eq!(
            panic.unwrap_err().downcast_ref::<&str>(),
            Some(&"the work panicked")
        );
        assert_eq!(counter.state.lock().unwrap().count, 1);
        drop(first);
        assert_eq!(counter.state.lock().unwrap().count, 0);
    }

    #[test]
    fn waiting_returns_after_the_last_hold() {
        let counter = Arc::new(MustFinishCounter::new());
        let first = counter.try_hold().unwrap();
        let last = counter.try_hold().unwrap();
        let (finished, wait) = mpsc::channel();
        let waiter_counter = Arc::clone(&counter);
        let waiter = thread::spawn(move || {
            waiter_counter.close_and_wait();
            finished.send(()).unwrap();
        });
        drop(first);
        let before_last = wait.recv_timeout(Duration::from_millis(50));
        drop(last);
        assert_eq!(before_last, Err(mpsc::RecvTimeoutError::Timeout));
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        waiter.join().unwrap();
        assert!(counter.try_hold().is_none());
    }
}
