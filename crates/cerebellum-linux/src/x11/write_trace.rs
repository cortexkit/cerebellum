//! Desk-only observation of the first socket write for a checked key down.

use std::cell::Cell;
use std::io;
use std::time::Instant;

use super::BoundedStream;

thread_local! {
    static DOWN: Cell<Option<*const BoundedStream>> = const { Cell::new(None) };
}

pub(super) struct Down(Option<*const BoundedStream>);

impl Down {
    pub(super) fn on(stream: &BoundedStream) -> Self {
        Self(DOWN.replace(Some(stream)))
    }
}

impl Drop for Down {
    fn drop(&mut self) {
        DOWN.set(self.0);
    }
}

pub(super) fn start(stream: &BoundedStream) -> Option<Instant> {
    DOWN.get()
        .is_some_and(|target| std::ptr::eq(target, stream))
        .then(Instant::now)
}

pub(super) fn finish(started: Option<Instant>, result: &io::Result<usize>) {
    // The guarded path has flushed its preceding X reads. x11rb may buffer the
    // down until the checked request flushes, so sample the first socket write
    // accepting bytes, not request construction or the subsequent X reply.
    if let Some(at) = started.filter(|_| matches!(result, Ok(n) if *n > 0)) {
        DOWN.set(None);
        crate::desk_trace::point_at("keyboard", "XTEST down socket write", at);
    }
}
