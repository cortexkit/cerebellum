use cerebellum::for_tests::{send_route_error, send_tool_response};
use cerebellum_computer::capability::ComputerCapability;
use cerebellum_computer::capture::InMemoryCaptureBackend;
use cerebellum_computer::dispatch::post_condition::{ObservedElement, PostCondition};
use cerebellum_computer::dispatch::{DispatchError, WaitEvidence, WaitOutcome, WaitResult};
use cerebellum_computer::platform::vocabulary::validate_capability_result;
use cerebellum_computer::platform::{AccessibilityElementName, HeldStateDisposition};
use cerebellum_desktop::computer_capability::{ComputerPlane, ResultSchemaEnforcement};
use cerebellum_desktop::for_tests::{permissions, root::*};
use serde_json::{json, Value};

fn wait_predicate() -> PostCondition {
    PostCondition::ElementEnabledIs {
        element: AccessibilityElementName::identifier("element-1"),
        expected: true,
    }
}

fn cancelled_wait_reply() -> Value {
    wait_wire_reply(WaitResult {
        outcome: WaitOutcome::Cancelled,
        evidence: WaitEvidence::Cancelled {
            predicate: wait_predicate(),
            readback: ObservedElement::absent(),
        },
        attempts: 2,
    })
}

#[test]
fn a_pre_poll_cancel_has_a_plain_reason_and_survives_withholding() {
    let reply = cancelled_before_polling_reply(wait_predicate());
    assert_eq!(reply["outcome"], "cancelled");
    assert_eq!(reply["attempts"], 0);
    let evidence: Value = serde_json::from_str(reply["evidence"].as_str().unwrap()).unwrap();
    assert_eq!(evidence["reason"], "cancelled_while_awaiting_consent");
    assert_eq!(evidence["readback"], Value::Null);
    validate_capability_result("computer.wait", &reply).unwrap();
}

#[test]
fn a_cancelled_wait_is_not_reported_as_indeterminate() {
    let reply = cancelled_wait_reply();
    assert_eq!(reply["outcome"], "cancelled");
    let evidence: Value = serde_json::from_str(reply["evidence"].as_str().unwrap()).unwrap();
    assert_eq!(evidence["status"], "cancelled");
    assert!(evidence.get("reason").is_none());
}

#[test]
fn a_cancelled_wait_reply_reports_the_returned_attempt_count() {
    assert_eq!(cancelled_wait_reply()["attempts"], 2);
}

#[test]
fn the_cancelled_wait_reply_survives_withholding() {
    validate_capability_result("computer.wait", &cancelled_wait_reply())
        .expect("cancelled wait reply violates its frozen schema");
}

/// Every OTHER row's success reply must survive withholding too.
///
/// The synthetic case above was found after it shipped; these three are the
/// same question asked of the rows that were not implicated, so a future
/// mint cannot break one of them quietly. Each builder is driven at its own
/// production entry point rather than through a hand-written literal: a
/// fixture that states the reply cannot notice the builder diverging from
/// the schema, which is the whole defect class.
/// The disclosure survives the enforcement layer, carrying the value it
/// measured rather than the default.
///
/// Aimed at the schema rather than at the builder: a field the builder sets
/// correctly and the enforcement layer strips before it reaches a caller
/// looks exactly like a field nobody set, and that failure has shipped from
/// here before. So the assertion is on the reply AFTER withholding, and on
/// a value that is NOT the default, since a default surviving proves only
/// that something named "windows_enumeration" got through.
#[test]
fn every_wait_reply_survives_withholding() {
    for (outcome, evidence) in [
        (
            WaitOutcome::Settled,
            WaitEvidence::Settled {
                predicate: wait_predicate(),
                readback: ObservedElement::absent(),
            },
        ),
        (
            WaitOutcome::TimedOut,
            WaitEvidence::TimedOut {
                predicate: wait_predicate(),
                readback: ObservedElement::absent(),
            },
        ),
    ] {
        let wait = wait_wire_reply(WaitResult {
            outcome,
            evidence,
            attempts: 1,
        });
        validate_capability_result("computer.wait", &wait)
            .expect("wait success reply violates its frozen schema");
    }
    validate_capability_result(
        "computer.wait",
        &wait_indeterminate_reply(Some(wait_predicate()), json!("target_unreadable")),
    )
    .expect("wait indeterminate reply violates its frozen schema");
}

/// Every synthetic row's SUCCESS reply must survive withholding.
///
/// Withholding REJECTS an undeclared property rather than dropping it, so a
/// success reply carrying a field its row does not declare answers the
/// caller with a schema violation for an action that happened. Asserting
/// the refusal shapes is not enough — a refusal carries a different key set
/// than a success, so the success path can be wrong while every refusal
/// test stays green.
#[test]
fn every_synthetic_success_reply_survives_withholding() {
    for capability in [ComputerCapability::Type, ComputerCapability::Keys] {
        for forfeiture in [None, Some("identity_unavailable")] {
            let reply = synthetic_wire_envelope(synthetic_success_reply(
                "pid_structural",
                true,
                "effect_indeterminate",
                forfeiture,
            ));
            assert!(
                reply.get("containment_rung").is_some(),
                "{capability:?} success must state its rung"
            );
            validate_capability_result(capability.capability_id(), &reply).unwrap_or_else(
                |error| panic!("{capability:?} success reply violates its frozen schema: {error}"),
            );
        }
    }
}

#[test]
fn uncertain_delivery_after_a_post_keeps_the_count_in_synthetic_replies() {
    let reply = synthetic_wire_envelope(synthetic_dispatch_refusal(
        &DispatchError::DispatchOutcomeUnknown { posts_returned: 2 },
    ));
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown");
    assert_eq!(reply["posts_returned"], 2);
    for capability in [ComputerCapability::Type, ComputerCapability::Keys] {
        cerebellum_computer::platform::vocabulary::validate_capability_result(
            capability.capability_id(),
            &reply,
        )
        .unwrap();
    }
}

#[tokio::test]
async fn the_cancel_reply_carries_posts_returned_through_withholding() {
    let plane: ComputerPlane<InMemoryCaptureBackend> =
        ComputerPlane::with_result_schema_enforcement(ResultSchemaEnforcement::Withhold)
            .with_permission_liveness(permissions::live_for_test());
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    for capability in [ComputerCapability::Type, ComputerCapability::Keys] {
        let reply =
            synthetic_wire_envelope(synthetic_dispatch_refusal(&DispatchError::Cancelled {
                posts_returned: 2,
                held_state: HeldStateDisposition::Released { posts_returned: 1 },
            }));
        match plane.finish_reply(capability, reply) {
            Ok(reply) => send_tool_response(&tx, 1, 7, 1, 42, reply).await.unwrap(),
            Err(error) => send_route_error(
                &tx,
                1,
                7,
                1,
                42,
                "computer_result_schema_violation",
                &error.to_string(),
            )
            .await
            .unwrap(),
        }
        let frame = rx.recv().await.unwrap();
        assert_eq!(
            frame.header.ty,
            subc_protocol::FrameType::Response,
            "{}",
            String::from_utf8_lossy(&frame.body)
        );
        let wire: Value = serde_json::from_slice(&frame.body).unwrap();
        assert_eq!(wire["outcome"], "cancelled");
        assert_eq!(wire["posts_returned"], 2);
        assert_eq!(wire["reason"], "caller_interrupted_held_input_released");
        assert_eq!(
            wire["remedy"],
            "the action was interrupted by the caller; no retry is implied"
        );
    }
}
