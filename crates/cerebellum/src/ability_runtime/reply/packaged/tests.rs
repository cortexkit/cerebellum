use super::*;
use crate::ability_runtime::for_tests::{guard, guard_with_store};

fn reply(value: Value) -> SeamOutcome {
    SeamOutcome::Reply { value, plane: None }
}

#[test]
fn frozen_vocabulary_outcomes_partition_into_success_consent_and_refusal() {
    use cerebellum_computer::platform::vocabulary::COMPUTER_ACTION_VOCABULARY_ARTIFACT;
    let artifact: Value = serde_json::from_slice(COMPUTER_ACTION_VOCABULARY_ARTIFACT).unwrap();
    let rows = artifact["rows"].as_array().unwrap();
    let browser = crate::browser::browser_result_outcome_schema();
    let bounded = crate::browser::bounded_call_reply_schema();
    let vocabularies = rows
        .iter()
        .map(|row| {
            (
                Vocabulary::Computer(row["capability_id"].as_str().unwrap()),
                &row["result_schema"]["properties"]["outcome"]["enum"],
            )
        })
        .chain([
            (Vocabulary::Browser, &browser["enum"]),
            (
                Vocabulary::Browser,
                &bounded["properties"]["outcome"]["enum"],
            ),
        ]);
    let mut ordinary = std::collections::BTreeSet::new();
    for (vocabulary, outcomes) in vocabularies {
        for outcome in outcomes.as_array().unwrap() {
            let word = outcome.as_str().unwrap();
            let answer = seam(reply(json!({"outcome":word})), vocabulary, "app");
            match word {
                "ok" | "completed" | "launched" | "already_running" | "predicate_satisfied" => {
                    assert!(matches!(answer, Answer::Ok(_)), "{word}: {answer:?}");
                    ordinary.insert(word);
                }
                "consent_pending" => assert!(matches!(
                    answer,
                    Answer::Abort(Ending {
                        code: "ability_consent_pending",
                        ..
                    })
                )),
                "authorization_denied" | "consent_unavailable" | "action_deadline_exceeded"
                    if matches!(vocabulary, Vocabulary::Browser) =>
                {
                    assert!(matches!(
                        answer, Answer::Abort(Ending { code, failure: Failure::Reply(value) })
                            if code == word && value["outcome"] == word && value["remedy"].is_string()
                    ))
                }
                _ => assert!(
                    matches!(answer, Answer::Error(error) if error == json!({"code":word,"message":word})),
                    "{word}"
                ),
            }
            assert_eq!(
                vocabulary
                    .outcomes()
                    .iter()
                    .filter(|item| item.as_str() == word)
                    .count(),
                1
            );
        }
    }
    assert_eq!(
        ordinary.into_iter().collect::<Vec<_>>(),
        [
            "already_running",
            "completed",
            "launched",
            "ok",
            "predicate_satisfied"
        ]
    );
    assert!(matches!(
        seam(
            reply(json!({"outcome":"launched"})),
            Vocabulary::Computer("computer.read_state"),
            "app"
        ),
        Answer::Abort(Ending {
            code: "ability_request_invalid",
            ..
        })
    ));
    assert!(
        matches!(seam(reply(json!({"outcome":"invented"})), Vocabulary::Browser, "site"),
        Answer::Abort(Ending { failure: Failure::Reply(value), .. }) if value["detail"] == json!({"field":"outcome","reason":"unclassified_outcome"}))
    );
}

#[test]
fn inner_errors_keep_only_the_code_and_a_bounded_message() {
    let long = "🙂".repeat(257);
    for (outcome, expected) in [
        (
            reply(
                json!({"outcome":"not_started","remedy":long,"reason":"not chosen","detail":{"unused":"never forwarded"}}),
            ),
            json!({"error":{"code":"not_started","message":"🙂".repeat(256)}}),
        ),
        (
            reply(json!({"outcome":"no_session","detail":{"reason":"session went away"}})),
            json!({"error":{"code":"no_session","message":"session went away"}}),
        ),
        (
            SeamOutcome::error("route_failure", &long),
            json!({"error":{"code":"route_failure","message":"🙂".repeat(256)}}),
        ),
    ] {
        let bytes = seam(outcome, Vocabulary::Browser, "site").bytes().unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
    }
    let too_large = Answer::Ok(json!("a".repeat(MAX_REPLY_BYTES)));
    assert_eq!(
        too_large.bytes().unwrap_err().code,
        "ability_output_too_large"
    );
}

#[test]
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    all(windows, windows_agent_browser_reviewed)
))]
fn browser_launch_budget_expiry_reads_as_a_host_deadline_not_an_unverified_install() {
    let launch = cerebellum_browser::for_tests::resolution::launch_deadline_refusal();
    let Failure::Reply(reply) = Ending::browser_launch(&launch).failure else {
        panic!("expected a refusal");
    };
    let wire: Value = serde_json::from_slice(&crate::tool_result::encode(reply).unwrap()).unwrap();
    let text = wire["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("The ability's browser did not start in time.\n"),
        "{text}"
    );
    assert!(text.contains("If it still times out"), "{text}");
    assert_eq!(
        wire["structuredContent"]["detail"]["reason_code"],
        "deadline_expired"
    );
}

#[test]
fn sandbox_errors_map_to_outer_replies_or_silence() {
    let guard = guard();
    for (error, code) in [
        (InvokeError::AbiViolation, "ability_abi_violation"),
        (InvokeError::InputTooLarge, "ability_input_too_large"),
        (InvokeError::OutputTooLarge, "ability_output_too_large"),
        (InvokeError::FuelExhausted, "ability_fuel_exhausted"),
        (InvokeError::MemoryLimit, "ability_memory_limit"),
        (InvokeError::HostCallLimit, "ability_host_call_limit"),
        (InvokeError::Deadline, "ability_deadline"),
    ] {
        assert!(
            matches!(failed(error, None, &guard), Failure::Reply(value) if value["outcome"] == code)
        );
    }
    assert!(matches!(
        failed(InvokeError::Cancelled, None, &guard),
        Failure::Stopped
    ));
    assert!(
        matches!(failed(InvokeError::Trapped { kind: TrapKind::Runtime }, None, &guard),
        Failure::Reply(value) if value == json!({"outcome":"ability_trapped","detail":{"trap":"runtime"}}))
    );
    assert!(
        matches!(envelope(b"{not JSON"), Err(Failure::Reply(value)) if value["outcome"] == "ability_abi_violation")
    );
    assert_eq!(envelope(br#"{"ok":null}"#).unwrap(), Value::Null);
}

#[test]
fn recorded_aborts_keep_their_body_including_consent() {
    let guard = guard();
    let consent = json!({"outcome":"consent_pending","ask_id":"ask-site"});
    for ending in [
        Ending::invalid("action", "wrong_type"),
        Ending::from_code("ability_action_not_allowed"),
        Ending::out_of_reach("store"),
        Ending::from_code("ability_grant_required"),
        Ending::from_code("ability_grants_unavailable"),
        Ending::from_code("ability_deadline"),
        Ending::from_code("ability_output_too_large"),
        Ending {
            code: "ability_consent_pending",
            failure: Failure::Reply(consent.clone()),
        },
        Ending::from_code("ability_suppressed"),
    ] {
        let expected = match &ending.failure {
            Failure::Reply(value) => Some(value.clone()),
            Failure::Stopped => None,
            Failure::CommitInProgress => {
                panic!("a running guest cannot start an installation commit")
            }
        };
        let error = InvokeError::Aborted {
            code: ending.code.into(),
        };
        match (failed(error, Some(ending), &guard), expected) {
            (Failure::Reply(result), Some(expected)) => {
                assert_eq!(result, expected);
                assert_ne!(result["outcome"], "ability_reply_dropped");
            }
            (Failure::Stopped, None) => {}
            wrong => panic!("unexpected abort mapping: {wrong:?}"),
        }
    }
}

#[test]
fn recorded_or_current_grant_loss_wins_even_after_the_sandbox_deadline() {
    let (guard, store) = guard_with_store();
    guard.end("ability_deadline");
    store
        .revoke("fixture-ability-agent", "@fixture/read-test")
        .unwrap();
    assert!(
        matches!(failed(InvokeError::Deadline, None, &guard), Failure::Reply(value)
        if value["outcome"] == "ability_grant_required")
    );
    assert!(matches!(
        failed(InvokeError::Cancelled, None, &guard),
        Failure::Stopped
    ));

    let (guard, _) = guard_with_store();
    guard.end("ability_grants_unavailable");
    assert!(
        matches!(failed(InvokeError::Deadline, None, &guard), Failure::Reply(value)
        if value["outcome"] == "ability_grants_unavailable")
    );
}
