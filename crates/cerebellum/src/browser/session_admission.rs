use super::*;

impl BrowserPlane {
    pub(super) async fn reserve(
        &self,
        identity: &RouteIdentity,
        capability: BrowserCapability,
    ) -> Result<Option<crate::browser_session::OperationGuard>, BrowserError> {
        self.reserve_inner(identity, capability, true).await
    }

    pub(super) async fn reserve_inner(
        &self,
        identity: &RouteIdentity,
        capability: BrowserCapability,
        persist_journal: bool,
    ) -> Result<Option<crate::browser_session::OperationGuard>, BrowserError> {
        let operation = self.admit_operation(identity, capability)?;
        self.reserve_journal(identity, capability, persist_journal)
            .await?;
        Ok(operation)
    }

    /// Admit one operation on the route's browser session without opening a
    /// journal entry. Page reads use this to ask the browser where its page is
    /// before deciding whether the read is authorized, so a refused read still
    /// leaves nothing in the actuation journal.
    pub(super) fn admit_operation(
        &self,
        identity: &RouteIdentity,
        capability: BrowserCapability,
    ) -> Result<Option<crate::browser_session::OperationGuard>, BrowserError> {
        Ok(if let Some((sessions, clock, _)) = &self.session_gate {
            match sessions.accept_dispatch(&identity.conversation_key, clock.as_ref()) {
                crate::browser_session::DispatchAdmission::Accepted(guard) => Some(guard),
                crate::browser_session::DispatchAdmission::Handoff(handoff) => {
                    return Err(BrowserError::HumanInControl {
                        origin: handoff.origin,
                        expires_in_ms: handoff.expires_in_ms,
                    });
                }
                crate::browser_session::DispatchAdmission::LaunchPending => {
                    return Err(BrowserError::BrowserLaunchPending);
                }
                crate::browser_session::DispatchAdmission::NoSession => {
                    return Err(BrowserError::NoSession)
                }
                crate::browser_session::DispatchAdmission::StateUnavailable => {
                    return Err(BrowserError::SessionStateUnavailable)
                }
            }
        } else if matches!(
            capability,
            BrowserCapability::Navigate | BrowserCapability::Snapshot
        ) {
            return Err(BrowserError::NoSession);
        } else {
            None
        })
    }
}
