use super::*;
use serde_json::json;

fn sandbox(handler: Handler) -> JoinHandle<Outcome> {
    tokio::task::spawn_blocking(move || {
        Module::load(crate::ability_runtime::test_guest::STORE_GUEST)
            .unwrap()
            .invoke(
                "echo",
                b"{}",
                std::time::Instant::now() + Duration::from_secs(5),
                &Cancel::new(),
                &handler,
            )
    })
}

#[tokio::test]
async fn plane_refusals_and_route_errors_resume_the_guest() {
    use crate::ability_runtime::{for_tests::guard, SeamOutcome};

    for (outcome, vocabulary, code, message) in [
        (
            SeamOutcome::Reply {
                value: json!({"outcome":"not_started","remedy":"Try again after reading state."}),
                plane: None,
            },
            Vocabulary::Browser,
            "not_started",
            "Try again after reading state.",
        ),
        (
            SeamOutcome::error("tool_disabled", "The tool is not served here."),
            Vocabulary::Browser,
            "tool_disabled",
            "The tool is not served here.",
        ),
        (
            SeamOutcome::Reply {
                value: json!({"outcome":"secure_field_refused"}),
                plane: None,
            },
            Vocabulary::Computer("computer.write_text"),
            "secure_field_refused",
            "secure_field_refused",
        ),
        (
            SeamOutcome::Reply {
                value: json!({"outcome":"chord_blocked","reason":"session_ending"}),
                plane: None,
            },
            Vocabulary::Computer("computer.keys"),
            "chord_blocked",
            "session_ending",
        ),
    ] {
        let (sender, mut requests) = mpsc::unbounded_channel();
        let sandbox = sandbox(Handler(sender));
        let request = requests.recv().await.unwrap();
        assert!(complete_slot(
            &guard(),
            request.slot,
            packaged::seam(outcome, vocabulary, "app")
        )
        .is_none());
        let outcome = sandbox.await.unwrap();
        assert_eq!(outcome.host_calls, 1);
        let bytes = outcome
            .result
            .expect("the guest must resume to return the error envelope");
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"error":{"code":code,"message":message}})
        );
    }
}

#[tokio::test]
async fn a_closed_async_receiver_aborts_instead_of_dropping_the_slot() {
    let (sender, requests) = mpsc::unbounded_channel();
    drop(requests);
    let outcome = sandbox(Handler(sender)).await.unwrap();
    assert_eq!(outcome.host_calls, 1);
    assert_eq!(
        outcome.result.unwrap_err(),
        InvokeError::Aborted {
            code: "ability_suppressed".into()
        }
    );
}

#[tokio::test]
async fn app_consent_pending_counts_only_earlier_dispatched_acting_blocks() {
    use crate::ability_runtime::{for_tests::guard, test_guest::scripted};

    for (prior_action, expected_calls) in [(false, 1), (true, 3)] {
        let keys = json!({"action":"keys","target":"Fixture","keys":["a"]});
        let mut blocks = Vec::new();
        if prior_action {
            blocks.push((
                "computer",
                json!({"action":"read_state","target":"Fixture"}),
            ));
            blocks.push(("computer", keys.clone()));
        }
        blocks.push(("computer", keys));
        let (sender, mut requests) = mpsc::unbounded_channel();
        let sandbox = tokio::task::spawn_blocking(move || {
            Module::load(&scripted(&blocks)).unwrap().invoke(
                "echo",
                b"{}",
                std::time::Instant::now() + Duration::from_secs(5),
                &Cancel::new(),
                &Handler(sender),
            )
        });
        let guard = guard();
        let mut progress = Progress::default();
        let mut ending = None;
        for index in 1..=expected_calls {
            let request = requests.recv().await.unwrap();
            let args = serde_json::from_slice(&request.bytes).unwrap();
            assert!(matches!(request.kind, CallKind::Computer));
            let waiting_for_consent = index == expected_calls;
            let acting = request::acting(Kind::Computer, &args, true).unwrap();
            let outcome = if waiting_for_consent {
                json!({"outcome":"consent_pending","ask_id":"app-card"})
            } else {
                json!({"outcome":"completed"})
            };
            let mut job = Pending {
                slot: Some(request.slot),
                task: tokio::spawn(async move {
                    let mut reply = BlockReply::answer(packaged::seam(
                        SeamOutcome::Reply {
                            value: outcome,
                            plane: None,
                        },
                        Vocabulary::Computer(if acting {
                            "computer.keys"
                        } else {
                            "computer.read_state"
                        }),
                        "app",
                    ));
                    reply.dispatched = !waiting_for_consent;
                    reply
                }),
                acting,
                commit: Arc::default(),
            };
            let reply = (&mut job.task).await.unwrap();
            job.record_result(None, &mut progress, &reply);
            ending = complete_slot(&guard, job.slot.take().unwrap(), reply.answer);
            assert_eq!(ending.is_some(), waiting_for_consent, "{ending:?}");
        }
        let outcome = sandbox.await.unwrap();
        progress.host_calls = outcome.host_calls;
        let Failure::Reply(mut reply) =
            packaged::failed(outcome.result.unwrap_err(), ending, &guard)
        else {
            panic!("expected a terminal consent reply");
        };
        progress.annotate_failure(&mut reply);
        assert_eq!(reply["outcome"], "consent_pending");
        assert_eq!(reply["ask_id"], "app-card");
        assert_eq!(
            reply["ability_progress"],
            json!({"host_calls":expected_calls,"acted":prior_action})
        );
        assert_eq!(
            reply["remedy"].as_str(),
            prior_action
                .then_some("Earlier steps may already have run; check before calling again.")
        );
    }
}
