use super::*;
use cerebellum_permissions::{
    ability_grants::invocation::commit::CommitRefusals,
    ability_grants::{invocation::CommitRefused, InvocationGuard},
};

impl BrowserPlane {
    /// Observe the tab without reserving a journal entry or marking dispatch.
    #[doc(hidden)]
    pub async fn check_live_site(
        &self,
        identity: &RouteIdentity,
        guard: &InvocationGuard,
        allow_initial_blank: bool,
    ) -> Result<(), CommitRefused> {
        guard.check().map_err(CommitRefused::Guard)?;
        let (_, _, deadline_ms) = self
            .session_gate
            .as_ref()
            .ok_or(CommitRefused::OutOfReach)?;
        let operation = self
            .admit_operation(identity, BrowserCapability::Snapshot)
            .map_err(|_| CommitRefused::OutOfReach)?
            .ok_or(CommitRefused::OutOfReach)?;
        let read = self
            .read_live_document(identity, operation, *deadline_ms)
            .await;
        let document = read.as_ref().ok().map(|(_, document)| document);
        // A first navigation can be refused or ask for consent without ever
        // sending a command to the fresh tab. There is no landing to check.
        if allow_initial_blank && document.is_some_and(|doc| doc.url == "about:blank") {
            return guard.check().map_err(CommitRefused::Guard);
        }
        check_committed_site(guard, document)
    }
}

pub(super) fn check_committed_site(
    guard: &InvocationGuard,
    document: Option<&CommittedDocument>,
) -> Result<(), CommitRefused> {
    let origin = document.and_then(|document| {
        cerebellum_permissions::classification::canonical_grant_origin(&document.security_origin)
    });
    guard.check_origin(origin.as_deref())
}

pub(super) fn check_input_site(
    guard: &InvocationGuard,
    origin: &str,
    refusals: &CommitRefusals,
) -> Result<(), BrowserError> {
    let origin = cerebellum_permissions::classification::canonical_origin_from_url(origin);
    guard
        .check_origin(origin.as_deref())
        .map_err(|refusal| refuse_site(refusals, refusal))
}

pub(super) fn refuse_site(refusals: &CommitRefusals, refusal: CommitRefused) -> BrowserError {
    refusals.record_before_input(refusal);
    BrowserError::AuthorizationDenied {
        reason: refusal.code(),
    }
}
