//! The page read that goes into the reply for input whose effect could not be
//! confirmed. The input was already sent, so the read must not cost the call
//! its answer: it is short, and stopping it leaves nothing running in Chrome.

use super::*;

/// How long the read may delay the reply, detaching from Chrome included.
pub(super) const LIMIT: Duration = Duration::from_secs(2);
/// The end of that time, kept for the extension to detach a stopped read.
/// Until it has, the next call on this tab would be refused as busy.
pub(super) const DETACH: Duration = Duration::from_millis(250);
/// Kept free at the end of the call, so a slow read cannot turn the reply
/// about the sent input into a deadline error.
const REPLY: Duration = Duration::from_millis(500);
/// What a look for a replaced page leaves of the call: time to read the page
/// and to send the reply.
pub(super) const RESERVED: Duration = LIMIT.saturating_add(REPLY);

pub(super) struct CancelOnDrop(CancelHandle);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// `context` with its own cancel signal. Dropping a bridge call does not stop
/// it, and cancelling the call's own signal would replace the reply.
pub(super) fn separate<'a>(context: &Context<'a>) -> (Context<'a>, CancelOnDrop) {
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
    (reader, cancel)
}

/// Run `work`, which reads Chrome through [`separate`], and stop it so that
/// Chrome is detached by `end`. `None` if it was stopped, or if the call has
/// no time or no connection left for it.
pub(super) async fn stop_at<T>(
    context: &Context<'_>,
    execution: &UserExecution,
    cancel: CancelOnDrop,
    end: tokio::time::Instant,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    if end <= tokio::time::Instant::now() + DETACH
        || execution.stopped()
        || context.cancel.is_cancelled()
        || context.bridge().connected_epoch() != Some(context.connection)
    {
        return None;
    }
    let done = tokio::select! {
        biased;
        _ = context.cancel.cancelled() => None,
        done = tokio::time::timeout_at(end - DETACH, work) => done.ok(),
    };
    if done.is_none() {
        drop(cancel);
        let _ = tokio::time::timeout_at(end, execution.idle()).await;
    }
    done
}

pub(super) async fn read(
    context: &Context<'_>,
    tab: &str,
    before: &Document,
    once: &InvocationGrant,
    destinations: &BTreeMap<String, InvocationGrant>,
    acted: Option<&str>,
    since: Option<tokio::time::Instant>,
) -> settle::Read {
    let Ok(execution) = EXECUTION.try_with(Arc::clone) else {
        return settle::Read::NotReady;
    };
    let since = since.unwrap_or_else(tokio::time::Instant::now);
    let end = (since + LIMIT).min(execution.deadline() - REPLY);
    let (reader, cancel) = separate(context);
    let reading = settle::read(
        &reader,
        tab,
        before,
        once,
        destinations,
        acted,
        settle::Purpose::Unconfirmed,
    );
    stop_at(context, &execution, cancel, end, reading)
        .await
        .unwrap_or(settle::Read::NotReady)
}
