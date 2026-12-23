use super::state_text::action_report::{self, Readback, READBACK};
use super::*;

impl BrowserPlane {
    pub(crate) fn navigation_settle_limit(&self) -> u64 {
        self.session_gate
            .as_ref()
            .map_or(10_000, |(_, _, limit)| *limit)
    }

    pub(super) async fn settle_read(
        &self,
        identity: &RouteIdentity,
        capability: BrowserCapability,
    ) -> bool {
        let Ok(Some(mut operation)) = self.admit_operation(identity, capability) else {
            return false;
        };
        let route = identity.conversation_key.clone();
        let deadline = self.navigation_settle_limit();
        tokio::task::spawn_blocking(move || {
            let settled = operation.settle_read(&route, deadline).unwrap_or(false);
            operation.finish();
            settled
        })
        .await
        .unwrap_or(false)
    }

    pub(super) async fn action_readback(
        &self,
        identity: &RouteIdentity,
        args: &Value,
        reply: &mut Value,
    ) {
        if !matches!(
            reply["outcome"].as_str(),
            Some("ok" | "not_settled" | "javascript_dialog_dismissed")
        ) {
            return;
        }
        let navigated = reply["navigation"] == "main_frame";
        let before = self
            .state
            .lock()
            .await
            .contexts
            .get(&identity.conversation_key)
            .and_then(|context| context.action_outline.clone());
        let settled = if navigated {
            // Click navigation already used the navigation settle limit.
            reply["lifecycle"]["settled"] == true
        } else {
            self.settle_read(identity, BrowserCapability::Snapshot)
                .await
        };
        let start = self.state.lock().await.operation_sequence;
        let filters = state_text::Filters::default();
        let page = READBACK
            .scope(
                Readback {
                    before,
                    navigated,
                    input_sent: true,
                    acted: args["ref"].as_str().map(str::to_owned),
                },
                self.capture_snapshot(
                    identity,
                    SnapshotKind::Actionable,
                    cerebellum_computer::app_state::render::MAX_DIFF_BYTES,
                    true,
                    None,
                    &filters,
                ),
            )
            .await;
        if let Err(error) = &page {
            self.terminal_on_error(identity, BrowserCapability::Snapshot, start, error)
                .await;
        }
        action_report::add_to_reply(reply, page.as_ref().ok(), settled, true);
    }
}

pub(super) fn requested_settle(args: &Map<String, Value>) -> Result<bool, BrowserError> {
    match args.get("wait") {
        None => Ok(false),
        Some(value) if value == "none" => Ok(false),
        Some(value) if value == "settle" => Ok(true),
        Some(value) => Err(BrowserError::InvalidRequest {
            field: "wait".into(),
            reason_code: if value.is_string() {
                "unsupported_value"
            } else {
                "wrong_type"
            },
        }),
    }
}
