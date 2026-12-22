//! Runs a read of the mail for one address under the permission that names it.

use std::sync::Arc;

use serde_json::Value;

use crate::{
    ability_grants::InvocationGuard,
    mail_address::{
        cursor::GrantDigest,
        reads::{Limits, Reader, Request},
    },
};

use super::{refusal, Audit, Call, Failure};

pub(super) async fn read(
    call: &Call<'_>,
    request: Request,
    guard: &Arc<InvocationGuard>,
    audit: &mut Audit,
) -> Result<Value, Failure> {
    let result = guarded(call, request, guard, audit).await;
    guard.end(if result.is_ok() { "ok" } else { "refused" });
    result
}

async fn guarded(
    call: &Call<'_>,
    request: Request,
    guard: &Arc<InvocationGuard>,
    audit: &mut Audit,
) -> Result<Value, Failure> {
    let Some(worker) = call.planes.mail_address.as_ref() else {
        return Err(refusal("internal_error"));
    };
    let address = guard
        .reach()
        .mail_address()
        .map_err(|error| refusal(error.code()))?;
    // A resend can't check whether the mail is still visible, so nothing that
    // was read may be held for one. Say so before anything is read.
    if let Some(key) = crate::call_context::current_call_key() {
        call.planes.calls.never_hold_success(
            crate::journal::call_records::principal_label(call.facts.principal.as_ref()),
            key,
        );
    }
    audit.mail_address = Some(Arc::clone(guard));
    let reader = Reader {
        worker,
        address,
        grant: GrantDigest::new(guard.agent_id(), address, guard.granted_at_ms()),
        call_end: call.deadline.map(tokio::time::Instant::into_std),
        limits: Limits::default(),
    };
    // Dropping the read also gives up its place in front of Mail, so an ended
    // call or a permission taken away never starts another question.
    let result = tokio::select! {
        biased;
        _ = call.gate.watch_reply() => return Err(Failure::Stopped),
        reason = guard.wait_for_refusal() => return Err(reason.into()),
        result = request.run(&reader) => result,
    };
    guard.check()?;
    result.map_err(|error| Failure::Reply(error.reply()))
}
