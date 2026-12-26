use cerebellum_computer::dispatch::post_condition::PostCondition;
use cerebellum_computer::dispatch::WaitEvidence;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test))]
use cerebellum_computer::dispatch::{WaitOutcome, WaitResult};
use serde_json::{json, Value};

/// The reason for refusing an app whose program or library was replaced on
/// disk while it ran.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test))]
pub(super) const APP_UPDATED: &str = "image_replaced_since_launch";

/// Such an app stays refused until it has been restarted, so no reply may tell
/// the agent to wait or to read once more.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test))]
pub(super) const APP_UPDATED_REMEDY: &str = "The app was updated while it was open, so it can't be used until it starts again. Ask the person to close and open it.";

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test))]
pub(super) fn wait_wire_reply(result: WaitResult) -> Value {
    let outcome = match result.outcome {
        WaitOutcome::ScreenLocked => return super::screen_lock::wait_reply(result.attempts),
        WaitOutcome::Settled => "predicate_satisfied",
        WaitOutcome::TimedOut => "timeout",
        WaitOutcome::Indeterminate => "indeterminate",
        WaitOutcome::Cancelled => "cancelled",
    };
    let mut reply = json!({
        "outcome": outcome,
        // Count the reads actually attempted for this predicate.
        "attempts": result.attempts,
        "evidence": serde_json::to_string(&result.evidence)
            .expect("the closed wait evidence type serializes"),
        "settle_path": "poll_with_deadline",
    });
    if let WaitEvidence::Indeterminate { reason, .. } = &result.evidence {
        let remedy = match reason.as_str() {
            "search_bound_exceeded" => Some(
                "The window was too large to check fully. Try a view with fewer items or close other windows in the app, then retry.",
            ),
            "read_deadline_exceeded" => Some(
                "The window could not be checked fully before the read deadline. Try a view with fewer items, then retry.",
            ),
            "partial_accessibility_tree" => Some(
                "Only part of the window could be checked. It may be too large or contain unreadable controls. Use read_state to see what is readable, or retry with a view that contains fewer items.",
            ),
            APP_UPDATED => Some(APP_UPDATED_REMEDY),
            _ => None,
        };
        if let Some(remedy) = remedy {
            reply["remedy"] = json!(remedy);
        }
    }
    reply
}

pub(super) fn wait_indeterminate_reply(predicate: Option<PostCondition>, reason: Value) -> Value {
    let evidence = match predicate {
        Some(predicate) => serde_json::to_string(&WaitEvidence::Indeterminate {
            predicate,
            readback: None,
            reason: reason.to_string(),
        })
        .expect("the closed wait evidence type serializes"),
        None => json!({
            "status": "indeterminate",
            "predicate": null,
            "readback": null,
            "reason": reason,
        })
        .to_string(),
    };
    json!({
        "outcome": "indeterminate",
        "evidence": evidence,
        "settle_path": "poll_with_deadline",
    })
}

/// A wait cancelled during consent uses the polled `cancelled` outcome with no reads.
pub(super) fn cancelled_before_polling_reply(predicate: PostCondition) -> Value {
    let evidence = WaitEvidence::Indeterminate {
        predicate,
        readback: None,
        reason: "cancelled_while_awaiting_consent".to_string(),
    };
    json!({
        "outcome": "cancelled", "attempts": 0,
        "evidence": serde_json::to_string(&evidence)
            .expect("the closed wait evidence type serializes"),
        "settle_path": "poll_with_deadline",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_computer::dispatch::post_condition::ObservedElement;
    use cerebellum_computer::platform::vocabulary::validate_capability_result;
    use cerebellum_computer::platform::AccessibilityElementName;

    #[test]
    fn incomplete_wait_replies_explain_how_to_retry_without_changing_the_evidence() {
        for (reason, explanation) in [
            ("search_bound_exceeded", "too large to check fully"),
            ("read_deadline_exceeded", "before the read deadline"),
            ("partial_accessibility_tree", "Only part of the window"),
            ("target_gone", ""),
        ] {
            let evidence = WaitEvidence::Indeterminate {
                predicate: PostCondition::ElementAbsent {
                    element: AccessibilityElementName::identifier("ready"),
                },
                readback: (reason == "partial_accessibility_tree").then(|| ObservedElement {
                    unreadable_subtrees: 1,
                    ..ObservedElement::absent()
                }),
                reason: reason.into(),
            };
            let reply = wait_wire_reply(WaitResult {
                outcome: WaitOutcome::Indeterminate,
                evidence: evidence.clone(),
                attempts: 2,
            });

            assert_eq!(reply["outcome"], "indeterminate");
            assert_eq!(reply["attempts"], 2);
            assert_eq!(
                serde_json::from_str::<WaitEvidence>(reply["evidence"].as_str().unwrap()).unwrap(),
                evidence,
            );
            if explanation.is_empty() {
                assert!(reply.get("remedy").is_none(), "{reply}");
            } else {
                let remedy = reply["remedy"].as_str().unwrap();
                assert!(remedy.contains(explanation), "{reply}");
                assert!(remedy.contains("retry"), "{reply}");
            }
            validate_capability_result("computer.wait", &reply).unwrap();
        }
    }
}
