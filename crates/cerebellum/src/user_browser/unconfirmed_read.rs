//! The page read that goes into the reply for input whose effect could not be
//! confirmed. The input was already sent, so the read must not cost the call
//! its answer: it is short, and stopping it leaves nothing running in Chrome.

use super::*;

/// How long the read may delay the reply, detaching from Chrome included.
pub(super) const LIMIT: Duration = Duration::from_secs(2);
/// The end of that time, kept for the extension to detach a stopped read.
/// Until it has, the next call on this tab would be refused as busy.
const DETACH: Duration = Duration::from_millis(250);
/// Kept free at the end of the call, so a slow read cannot turn the reply
/// about the sent input into a deadline error.
const REPLY: Duration = Duration::from_millis(500);

struct CancelOnDrop(CancelHandle);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(super) async fn read(
    context: &Context<'_>,
    tab: &str,
    before: &Document,
    once: &InvocationGrant,
    destinations: &BTreeMap<String, InvocationGrant>,
    acted: Option<&str>,
) -> settle::Read {
    let Ok(execution) = EXECUTION.try_with(Arc::clone) else {
        return settle::Read::NotReady;
    };
    let now = tokio::time::Instant::now();
    let end = (now + LIMIT).min(execution.deadline() - REPLY);
    if end <= now + DETACH
        || execution.stopped()
        || context.cancel.is_cancelled()
        || context.bridge().connected_epoch() != Some(context.connection)
    {
        return settle::Read::NotReady;
    }
    // Dropping a bridge call does not stop it, so the read gets its own cancel
    // signal. Cancelling the call's own signal would replace the reply.
    let cancel = CancelOnDrop(CancelHandle::pending());
    let reader = Context {
        planes: context.planes,
        facts: context.facts,
        route: context.route,
        inbound: context.inbound,
        cancel: cancel.0.clone(),
        connection: context.connection,
        action: context.action,
        key: context.key,
        waited_for_revoke_drain: Default::default(),
    };
    let reading = settle::read(
        &reader,
        tab,
        before,
        once,
        destinations,
        acted,
        settle::Purpose::Unconfirmed,
    );
    let read = tokio::select! {
        biased;
        _ = context.cancel.cancelled() => None,
        read = tokio::time::timeout_at(end - DETACH, reading) => read.ok(),
    };
    if let Some(read) = read {
        return read;
    }
    drop(cancel);
    let _ = tokio::time::timeout_at(end, execution.idle()).await;
    settle::Read::NotReady
}
