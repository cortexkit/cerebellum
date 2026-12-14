use std::{
    sync::{mpsc, Arc, Mutex},
    time::Instant,
};

use crate::InvokeError;

/// A kind of building block that the guest can request through `ck.call`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    Computer,
    Browser,
    Store,
}

/// Supplied by the program running the sandbox: answers the guest's building-block requests.
pub trait CallHandler {
    /// Dispatches a request and returns without waiting for its answer.
    fn call(&self, kind: CallKind, request: Vec<u8>, reply: ReplySlot);
}

/// The one-shot answer to a single dispatched call. It may be moved to another thread.
pub struct ReplySlot(Option<mpsc::Sender<Wake>>);

impl ReplySlot {
    /// Passes the bytes back to the guest, unless the invocation has already ended.
    pub fn send(mut self, bytes: Vec<u8>) {
        self.finish(Wake::Reply(bytes));
    }

    /// Ends the invocation with a caller-provided code instead of answering the guest.
    pub fn abort(mut self, code: impl Into<String>) {
        self.finish(Wake::Abort(code.into()));
    }

    fn finish(&mut self, wake: Wake) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(wake);
        }
    }
}

impl Drop for ReplySlot {
    fn drop(&mut self) {
        if self.0.is_some() {
            self.finish(Wake::Abort("ability_reply_dropped".into()));
        }
    }
}

/// A latched cancellation handle. Clones cancel the same invocations from any thread.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Mutex<CancelState>>);

#[derive(Default)]
struct CancelState {
    latched: bool,
    listeners: Vec<Arc<mpsc::Sender<Wake>>>,
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels active invocations and any later invocation using this handle.
    pub fn cancel(&self) {
        let mut state = self.0.lock().expect("cancellation state poisoned");
        state.latched = true;
        for listener in state.listeners.drain(..) {
            let _ = listener.send(Wake::Cancel);
        }
    }

    pub(crate) fn check(&self, deadline: Instant) -> Result<(), InvokeError> {
        if self.0.lock().expect("cancellation state poisoned").latched {
            return Err(InvokeError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(InvokeError::Deadline);
        }
        Ok(())
    }
}

enum Wake {
    Reply(Vec<u8>),
    Abort(String),
    Cancel,
}

pub(crate) struct Wait<'a> {
    cancel: &'a Cancel,
    deadline: Instant,
    sender: Arc<mpsc::Sender<Wake>>,
    receiver: mpsc::Receiver<Wake>,
}

impl<'a> Wait<'a> {
    pub(crate) fn new(cancel: &'a Cancel, deadline: Instant) -> Self {
        let (sender, receiver) = mpsc::channel();
        let sender = Arc::new(sender);
        let mut state = cancel.0.lock().expect("cancellation state poisoned");
        if !state.latched {
            state.listeners.push(Arc::clone(&sender));
        }
        Self {
            cancel,
            deadline,
            sender,
            receiver,
        }
    }

    pub(crate) fn check(&self) -> Result<(), InvokeError> {
        self.cancel.check(self.deadline)
    }

    pub(crate) fn slot(&self) -> ReplySlot {
        ReplySlot(Some((*self.sender).clone()))
    }

    pub(crate) fn receive(&self) -> Result<Vec<u8>, InvokeError> {
        // Cancellation wakes this channel even if it was latched before the wait began.
        let wake = self
            .receiver
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()));
        self.check()?;
        match wake {
            Ok(Wake::Reply(bytes)) => Ok(bytes),
            Ok(Wake::Abort(code)) => Err(InvokeError::Aborted { code }),
            Ok(Wake::Cancel) => Err(InvokeError::Cancelled),
            Err(_) => Err(InvokeError::Deadline),
        }
    }
}

impl Drop for Wait<'_> {
    fn drop(&mut self) {
        let mut state = self.cancel.0.lock().expect("cancellation state poisoned");
        state.listeners.retain(|tx| !Arc::ptr_eq(tx, &self.sender));
    }
}
