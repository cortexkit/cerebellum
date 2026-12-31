use std::sync::Arc;

use tokio::task::LocalKey;

use crate::{
    call_context::{CALL_KEY, CALL_MODE},
    cingulate_client::{
        desk::program::{CALL_RECORDS, PERSON_STOP, PROGRAM_WAIT},
        route::BoxFuture,
    },
    codemode::REQUEST_CANCEL,
};

/// Filing owns cleanup even if the request future stops waiting. Carry the
/// original card and cancellation context into that task, not new stop flags.
pub(super) fn spawn(task: BoxFuture<'static, ()>) {
    let task = inherit(&CALL_RECORDS, Arc::clone, task);
    let task = inherit(&PROGRAM_WAIT, Arc::clone, task);
    let task = inherit(&PERSON_STOP, Arc::clone, task);
    let task = inherit(&CALL_MODE, Clone::clone, task);
    let task = inherit(&CALL_KEY, Clone::clone, task);
    let task = inherit(&REQUEST_CANCEL, Clone::clone, task);
    drop(tokio::spawn(task));
}

fn inherit<T: Send + 'static>(
    key: &'static LocalKey<T>,
    copy: impl FnOnce(&T) -> T,
    task: BoxFuture<'static, ()>,
) -> BoxFuture<'static, ()> {
    match key.try_with(copy) {
        Ok(value) => Box::pin(key.scope(value, task)),
        Err(_) => task,
    }
}
