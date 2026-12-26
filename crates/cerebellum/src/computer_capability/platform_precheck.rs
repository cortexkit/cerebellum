use cerebellum_computer::capture::CaptureBackend;
use cerebellum_computer::platform::PlatformDriver;
use cerebellum_core::journal::{JournalStorage, Redactor, SeverityTaxonomy};
use serde_json::Value;

#[cfg(target_os = "linux")]
use super::serialize;
#[cfg(windows)]
use super::{parse_wait_request, wait_wire_reply, Served};
use super::{ComputerPlane, Servable};
#[cfg(windows)]
use cerebellum_computer::dispatch::{WaitEvidence, WaitOutcome, WaitResult};
#[cfg(windows)]
use cerebellum_computer::platform::AccessibilityReadbackAttribute;

impl<B, R, T, S, D> ComputerPlane<B, R, T, S, D>
where
    B: CaptureBackend + Send + 'static,
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
    D: PlatformDriver + 'static,
{
    /// Refuse a call that cannot run before it waits for its turn.
    ///
    /// On Linux a call that holds a position is checked here once and again in
    /// its turn. One this first check refuses gives up its position before it
    /// is checked a second time: the calls behind it must not wait for that,
    /// and a session that only failed to answer once may still pass. The call
    /// then goes on without its position.
    pub(super) async fn unqueued_platform_precheck(
        &self,
        capability: Servable,
        arguments: &Value,
        cancel: &crate::CancelHandle,
        drain: &tokio::sync::watch::Receiver<bool>,
    ) -> Option<Value> {
        #[cfg(windows)]
        let _ = (cancel, drain);
        #[cfg(target_os = "linux")]
        if let Some(deadline) = serialize::position_deadline() {
            let session = self.linux_session.as_ref()?;
            let checked = serialize::wait_for_lane(
                deadline,
                Box::pin(session.arrival_refusal(capability.capability())),
                cancel.clone(),
                drain.clone(),
            )
            .await;
            if matches!(checked, Ok(None)) {
                return None;
            }
            drop(serialize::take_position());
            if let Err(stopped) = checked {
                return Some(serialize::queued_refusal(capability, arguments, stopped));
            }
        }
        self.platform_precheck(capability, arguments).await
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn platform_precheck(
        &self,
        capability: Servable,
        _arguments: &Value,
    ) -> Option<Value> {
        let session = self.linux_session.as_ref()?;
        let refusal = session.refusal(capability.capability()).await?;
        Some(serialize::refused_in_queue(capability, refusal))
    }

    #[cfg(windows)]
    pub(super) async fn platform_precheck(
        &self,
        capability: Servable,
        arguments: &Value,
    ) -> Option<Value> {
        if !matches!(capability.0, Served::Wait) {
            return None;
        }
        #[cfg(test)]
        if self.windows_app_state_for_test.is_some() {
            return None;
        }
        let parsed = parse_wait_request(arguments).ok()?;
        if parsed.predicate.readback_attribute() != AccessibilityReadbackAttribute::Value {
            return None;
        }
        // This answer comes before the call's own lock check, so it asks first:
        // a locked screen is the reason to give, as for every other call.
        if self.session_locked() == Some(true) {
            return Some(super::screen_locked_reply());
        }
        Some(wait_wire_reply(WaitResult {
            outcome: WaitOutcome::Indeterminate,
            evidence: WaitEvidence::Indeterminate {
                predicate: parsed.predicate,
                readback: None,
                reason: "scoped_read_unsupported".to_owned(),
            },
            attempts: 0,
        }))
    }
}
