use super::*;

impl BrowserPlane {
    /// Admit one operation on the route's browser session. A handoff keeps the
    /// browser with the person until the handoff ends.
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
