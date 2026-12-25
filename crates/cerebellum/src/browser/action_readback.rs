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
        if !page_follows(reply) {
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

    /// Take everything that comes from the page out of a reply, for a tab that shows a
    /// filled login whose values aren't known any more and so can't be masked. `error` is
    /// the refusal that a read of the page gets.
    ///
    /// An action that was sent stays an action that was sent: from the refusal alone the
    /// Fonso would take it that nothing happened, and do it again.
    pub(super) async fn withhold_page(
        &self,
        identity: &RouteIdentity,
        capability: BrowserCapability,
        reply: &mut Value,
        error: BrowserError,
    ) {
        if !may_have_been_sent(capability, reply) {
            *reply = self.result(identity, Err(error)).await;
            return;
        }
        // The page chooses its own address, which can repeat what was filled in.
        let mut kept = click::navigation_journal_detail(reply);
        let fields = kept.as_object_mut().expect("action metadata is an object");
        fields.remove("url_final");
        for field in [
            "remedy",
            "detail",
            "context",
            "characters_dispatched",
            "scroll_dispatched",
        ] {
            if let Some(value) = reply.get(field) {
                fields.insert(field.into(), value.clone());
            }
        }
        if page_follows(reply) {
            match capability {
                BrowserCapability::Navigate => kept["read_page"] = partial_error_result(&error),
                BrowserCapability::Scroll => {}
                _ => {
                    let settled = reply["settled"] == true;
                    action_report::add_to_reply(&mut kept, None, settled, true);
                }
            }
        }
        *reply = kept;
    }
}

/// Whether an action's reply goes on with what the page shows after it.
fn page_follows(reply: &Value) -> bool {
    matches!(
        reply["outcome"].as_str(),
        Some("ok" | "not_settled" | "javascript_dialog_dismissed")
    )
}

/// Whether the reply is about an action that reached Chrome, or may have. The remedies of
/// the errors among them say that it may have worked; one from a step in Chrome names that
/// step.
fn may_have_been_sent(capability: BrowserCapability, reply: &Value) -> bool {
    let acts = match capability {
        BrowserCapability::Navigate
        | BrowserCapability::Click
        | BrowserCapability::ClickPoint
        | BrowserCapability::Type
        | BrowserCapability::Scroll => true,
        BrowserCapability::Snapshot
        | BrowserCapability::Screenshot
        | BrowserCapability::WaitFor => false,
    };
    let detail = &reply["detail"];
    acts && (page_follows(reply)
        || matches!(
            reply["outcome"].as_str(),
            Some(
                "dispatch_outcome_unknown"
                    | "unsupported_download"
                    | "navigation_failed"
                    | "type_not_ready"
            )
        )
        || detail["step"].is_string()
        || detail["navigation_sent"] == true)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_that_did_not_settle_is_no_action_that_was_sent() {
        let reply = json!({"outcome": "not_settled"});
        assert!(may_have_been_sent(BrowserCapability::Click, &reply));
        assert!(!may_have_been_sent(BrowserCapability::Screenshot, &reply));
    }
}
