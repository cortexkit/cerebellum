use super::*;
use serde_json::json;

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    pub fn settle_read(
        &mut self,
        context: &str,
        deadline_ms: u64,
    ) -> Result<bool, NavigationDriveError> {
        let clock = &mut SystemNavigationClock;
        let deadline = clock.now() + Duration::from_millis(deadline_ms);
        self.ensure_attached(context, deadline, clock)?;
        let attached = self
            .attachment
            .as_ref()
            .ok_or(NavigationDriveError::Unavailable)?;
        let session = attached.session_id.clone();
        self.configure_frame_session_tracking(&session, deadline, clock, &mut None)?;
        let ready = self.command(
            "Runtime.evaluate",
            json!({"expression":"document.readyState","returnByValue":true})
                .as_object()
                .cloned(),
            Some(session),
            deadline,
            None,
            clock,
        )?;
        let mut tracker = self.read_settlement.clone();
        tracker.load_observed = ready
            .get("result")
            .and_then(|result| result.get("value"))
            .and_then(Value::as_str)
            == Some("complete");
        tracker.settled = false;
        tracker.quiet_since = None;
        self.settle_navigation(context, &mut tracker, deadline, |_| false, clock)?;
        Ok(tracker.settled)
    }

    pub(super) fn observe_read_settlement(&mut self, event: &CdpEvent, now: Instant) {
        let Some(attachment) = self.attachment.as_ref() else {
            return;
        };
        if event.session_id.as_deref() != Some(&attachment.session_id) {
            return;
        }
        let params = event.params.as_ref();
        let id = params
            .and_then(|p| p.get("requestId"))
            .and_then(Value::as_str);
        let kind = params
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        match (event.method.as_str(), id) {
            ("Network.requestWillBeSent", Some(id)) => {
                self.read_settlement.network_request_started(id, kind, now)
            }
            ("Network.responseReceived", Some(id)) => {
                self.read_settlement.network_request_type(id, kind, now)
            }
            ("Network.loadingFinished" | "Network.loadingFailed", Some(id)) => {
                self.read_settlement.network_request_finished(id, now)
            }
            _ => {}
        }
    }
}
