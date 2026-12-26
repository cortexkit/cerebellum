use super::*;

#[cfg(test)]
impl BrowserPlane {
    pub(crate) async fn write_legacy_browser_event_for_test(
        &self,
        identity: &RouteIdentity,
        action: &str,
        origin: Option<&str>,
    ) -> Result<(), JournalError> {
        self.with_ability_journal(|store| {
            store.expect("isolated policy store").commit_user_browser(
                journal_identity(identity),
                action,
                origin,
                "read_committed",
                None,
                None,
            )
        })
        .await
    }
    pub(crate) async fn fail_next_user_journal_commit_for_test(&self) {
        self.journal
            .lock()
            .await
            .store
            .as_mut()
            .expect("isolated journal opened by a call")
            .faults
            .arm("commit_policy_event", 1);
    }

    /// Replace the isolated journal by an empty one whose saves the test
    /// counts, slows down or fails. Each save takes `delay`.
    pub(crate) async fn observe_journal_saves_for_test(
        &self,
        delay: std::time::Duration,
    ) -> journal::store::ObservedSaves {
        let PolicyJournalSource::InMemory(config) = self.journal_mode else {
            panic!("only an isolated journal can be replaced");
        };
        let saves = journal::store::ObservedSaves {
            delay,
            ..Default::default()
        };
        let store = JournalStore::observed_in_memory_for_test(config, saves.clone()).unwrap();
        self.journal.lock().await.store = Some(store);
        saves
    }
}

/// Replies from the extension describe a tab in the person's Chrome, not a
/// browser the agent launched. Validate their fields and outcomes separately
/// so adding a user-browser reply does not change `browser:own` replies.
pub(crate) fn validate_user_browser_result(
    action: &str,
    result: &Value,
) -> Result<(), CapabilityResultValidationError> {
    let schema = user_browser_result_schema(action);
    let mut violations = Vec::new();
    collect_result_violations(&schema, result, "$", &mut violations);
    violations.sort();
    if violations.is_empty() {
        Ok(())
    } else {
        Err(CapabilityResultValidationError::ReplyViolations {
            capability_id: format!("browser:user:{action}"),
            violations,
        })
    }
}

pub(super) fn add_page_and_handoff(schema: &mut Value, action: &str) {
    if !matches!(action, "revoke_access" | crate::management::REVOKE_ACCESS) {
        schema["properties"]["needs_person"] = closed_object(
            json!({"kind":enum_schema(&["sign_in","confirm"]),"site":string_schema()}),
            &["kind", "site"],
        );
        schema["properties"]["expires_in_ms"] = integer_schema();
    }
    schema["properties"]["read_page"] = schema.clone();
    if !matches!(action, "revoke_access" | crate::management::REVOKE_ACCESS) {
        // Embedded pages the navigation guard left out, by site.
        schema["properties"]["embedded_blocked"] = json!({"type":"array","items":string_schema()});
        schema["properties"]["embedded_blocked_more"] = integer_schema();
    }
    if matches!(action, "present" | "resume") {
        schema["properties"]["outcome"]["enum"]
            .as_array_mut()
            .expect("outcome enum")
            .extend(
                [
                    "presented",
                    "resumed",
                    "handoff_open",
                    "no_handoff",
                    "present_failed",
                ]
                .map(|outcome| json!(outcome)),
            );
        schema["properties"]["handoff"] = enum_schema(&["closed_by_caller"]);
    }
}
