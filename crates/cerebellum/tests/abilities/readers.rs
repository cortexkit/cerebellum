use cerebellum::for_tests::abilities::{
    abilities, abilities_mut,
    mail::assigned::activity,
    readers::{
        assert_refusal, body, browser, build_manifest, dispatch, exchange, facts, fixture, flow,
        reader_terminal, request,
    },
};
use cerebellum::for_tests::send_tool_response;
use cerebellum::{AcceptedBindFacts, Planes, TerminalArbiter};
use cerebellum_ability::{
    cursor::CursorContext,
    schema::token_schemas,
    tokens::{Platform, Token},
    validate_args, validate_scope, BoundScope, ValidatedArgs,
};
use cerebellum_ability_service::for_tests::ability::{
    available,
    reader::{self, CALL, DESCRIBE, SCOPE_CHOICES, SETUP},
    status::{Block, FakeStatus, Release},
    stores, Availability, StatusSource,
};
use cerebellum_ability_service::{
    ability::{
        platform,
        serving::{ReadReply, ReadRequest, ReadResult},
        Refusal, StoreCall,
    },
    ability_source::SourceUnit,
};
use cerebellum_permissions::ability_grants::{
    card_picks::{PickError, PickRequest},
    InvocationGuard,
};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use subc_protocol::FrameType;

mod serving_tests;
fn unit_in(planes: &Planes, token: Token) -> Option<&SourceUnit> {
    cerebellum_ability_service::for_tests::ability::unit(&abilities(planes).abilities, token)
}

async fn wait_for_status_to_release(unit: &SourceUnit) {
    let gate = Arc::new(reader_terminal(request(json!({"method": DESCRIBE}))));
    let waiting = unit.arrive_for_test(gate).unwrap().wait();
    tokio::pin!(waiting);
    loop {
        tokio::select! {
            biased;
            lease = &mut waiting => { drop(lease.unwrap()); break; }
            _ = tokio::task::yield_now() => {}
        }
    }
}

#[test]
fn declared_manifest_capabilities_pass_pinned_hello_and_placement_grammar() {
    use subc_protocol::manifest::{
        validate_hello_capability_grammar, validate_manifest_capability_grammar,
    };
    let manifest = build_manifest("cerebellum");
    let value = serde_json::to_value(&manifest).unwrap();
    validate_manifest_capability_grammar(&value).unwrap();
    validate_hello_capability_grammar(&json!({"manifest":value})).unwrap();
    serde_json::from_value::<subc_protocol::manifest::ModuleManifest>(value).unwrap();
    let provides = &manifest.capabilities.as_ref().unwrap().provides;
    let declared: Vec<_> = provides
        .iter()
        .filter(|value| value.starts_with("cap-"))
        .map(String::as_str)
        .collect();
    let expected: &[&str] = if cfg!(target_os = "macos") {
        &[
            "cap-calendar-read/v1",
            "cap-reminders-read/v1",
            "cap-contacts-read/v1",
            "cap-messages-read/v1",
            "cap-mail-read/v1",
            #[cfg(notes_reviewed)]
            "cap-notes-read/v1",
        ]
    } else if cfg!(target_os = "windows") {
        // The Outlook reader isn't connected.
        &[]
    } else {
        &[
            "cap-calendar-read/v1",
            "cap-reminders-read/v1",
            "cap-contacts-read/v1",
        ]
    };
    assert_eq!(declared, expected);
    for capability in declared {
        assert!(subc_protocol::manifest::is_valid_capability_identifier(
            capability
        ));
        let single = json!({"capabilities":{"provides":[capability]}});
        validate_manifest_capability_grammar(&single).unwrap();
        validate_hello_capability_grammar(&json!({"manifest": single})).unwrap();
    }
}

#[tokio::test]
async fn describe_is_schema_complete_ordered_and_only_availability_changes() {
    let source = Arc::new(FakeStatus::default());
    let planes = fixture(source.clone(), Platform::MacOs);
    for route in [facts("prefrontal"), flow()] {
        let reply = exchange(&planes, &route, json!({"method":DESCRIBE})).await;
        assert_eq!(reply.header.ty, FrameType::Response);
        let mut reply = body(&reply);
        assert!(reply.get("outcome").is_none());
        assert!(reply.get("image").is_none());
        for token in reply["tokens"].as_array_mut().unwrap() {
            assert_eq!(
                token.as_object_mut().unwrap().remove("available"),
                Some(json!(true))
            );
            assert!(token.get("unavailable_reason").is_none());
        }
        assert_eq!(reply, json!({"tokens":token_schemas(Platform::MacOs)}));
    }
    let failing = fixture(
        Arc::new(FakeStatus {
            fail_pim: true,
            ..Default::default()
        }),
        Platform::MacOs,
    );
    let reply = exchange(
        &failing,
        &facts("prefrontal"),
        json!({"method":DESCRIBE,"params":{}}),
    )
    .await;
    assert_eq!(reply.header.ty, FrameType::Response);
    let mut reply = body(&reply);
    for (index, token) in reply["tokens"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        assert_eq!(
            token.as_object_mut().unwrap().remove("available"),
            Some(json!(index >= 3))
        );
        assert_eq!(
            token.as_object_mut().unwrap().remove("unavailable_reason"),
            if index < 3 {
                Some(json!("source_unresponsive"))
            } else {
                None
            }
        );
    }
    assert_eq!(reply, json!({"tokens": token_schemas(Platform::MacOs)}));
    assert_eq!(source.calls.load(Ordering::SeqCst), 4);
    let seen = source.seen.lock().unwrap();
    assert_eq!(
        seen.iter()
            .filter(|tokens| **tokens == [Token::Calendar, Token::Reminders, Token::Contacts])
            .count(),
        2
    );
    assert_eq!(
        seen.iter()
            .filter(|tokens| **tokens == [Token::Messages, Token::Mail])
            .count(),
        2
    );
}

#[tokio::test]
async fn default_adapters_never_advertise_available_and_manifest_is_unchanged() {
    let before = serde_json::to_value(build_manifest("cerebellum")).unwrap();
    for platform in [Platform::MacOs, Platform::Windows, Platform::Linux] {
        let plane = stores::unavailable_readers(platform);
        let reply = plane
            .describe(Arc::new(reader_terminal(request(
                json!({"method":DESCRIBE}),
            ))))
            .await;
        assert_eq!(
            reply["tokens"].as_array().unwrap().len(),
            platform.tokens().len()
        );
        for token in reply["tokens"].as_array().unwrap() {
            // Notes has no reader to ask; only a read finds out whether it answers.
            if token["token"] == Token::Notes.as_str() {
                assert_eq!(token["available"], true);
                continue;
            }
            assert_eq!(token["available"], false);
            assert!(token["unavailable_reason"].is_string());
        }
    }
    assert_eq!(
        serde_json::to_value(build_manifest("cerebellum")).unwrap(),
        before
    );
}

async fn assert_pending(method: &str, route: AcceptedBindFacts, code: &str) {
    let source = Arc::new(FakeStatus::default());
    let planes = fixture(source.clone(), platform());
    let before = planes.activity_lines_for_test();
    let gate = Arc::new(reader_terminal(request(json!({"method": method}))));
    let holder = unit_in(&planes, Token::Calendar)
        .unwrap()
        .arrive_for_test(gate)
        .unwrap()
        .wait()
        .await
        .unwrap();
    let start = tokio::time::Instant::now();
    let reply = exchange(
        &planes,
        &route,
        json!({"method":method,"params":{"token":Token::Calendar.as_str(), "key":"calendar"}}),
    )
    .await;
    assert_refusal(&reply, code);
    assert_eq!(start.elapsed(), std::time::Duration::from_secs(10),);
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
    assert_eq!(planes.activity_lines_for_test(), before);
    drop(holder);
}
#[tokio::test(start_paused = true)]
async fn scope_choices_queue_expiry_refuses_without_source_or_journal() {
    assert_pending(SCOPE_CHOICES, facts("prefrontal"), "ability_source_timeout").await;
}
#[tokio::test(start_paused = true)]
async fn hung_or_quarantined_unit_describes_unresponsive_without_hiding_other_units() {
    let block = Arc::new(Block::default());
    let release = Release(block.clone());
    let source = Arc::new(FakeStatus {
        block_pim: Some(block.clone()),
        ..Default::default()
    });
    let planes = Arc::new(fixture(source.clone(), Platform::MacOs));
    let request_planes = planes.clone();
    let work = tokio::spawn(async move {
        exchange(
            &request_planes,
            &facts("prefrontal"),
            json!({"method": DESCRIBE}),
        )
        .await
    });
    block.started.notified().await;
    // The messages/mail status must run while the calendar/reminders/contacts
    // helper is blocked, not after that helper's deadline.
    while source.calls.load(Ordering::SeqCst) < 2 {
        tokio::task::yield_now().await;
    }
    wait_for_status_to_release(unit_in(&planes, Token::Mail).unwrap()).await;
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    let reply = work.await.unwrap();
    assert_eq!(reply.header.ty, FrameType::Response);
    let reply = body(&reply);
    for (index, token) in reply["tokens"].as_array().unwrap().iter().enumerate() {
        assert_eq!(token["available"], index >= 3);
        if index < 3 {
            assert_eq!(token["unavailable_reason"], "source_unresponsive");
        }
    }
    assert!(unit_in(&planes, Token::Calendar).unwrap().quarantined());
    let reply = exchange(&planes, &facts("prefrontal"), json!({"method":DESCRIBE})).await;
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(
        body(&reply)["tokens"][0]["unavailable_reason"],
        "source_unresponsive"
    );
    assert_eq!(
        source.calls.load(Ordering::SeqCst),
        3,
        "quarantine started a second PIM worker"
    );
    drop(release);
}

#[tokio::test(start_paused = true)]
async fn busy_unit_describe_uses_queue_limit_and_still_returns_tokens() {
    let source = Arc::new(FakeStatus::default());
    let planes = Arc::new(fixture(source.clone(), Platform::MacOs));
    let gate = Arc::new(reader_terminal(request(json!({"method":DESCRIBE}))));
    let holder = unit_in(&planes, Token::Calendar)
        .unwrap()
        .arrive_for_test(gate)
        .unwrap()
        .wait()
        .await
        .unwrap();
    let request_planes = planes.clone();
    let work = tokio::spawn(async move {
        exchange(
            &request_planes,
            &facts("prefrontal"),
            json!({"method": DESCRIBE}),
        )
        .await
    });
    while source.calls.load(Ordering::SeqCst) < 1 {
        tokio::task::yield_now().await;
    }
    wait_for_status_to_release(unit_in(&planes, Token::Mail).unwrap()).await;
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    let reply = work.await.unwrap();
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(
        body(&reply)["tokens"][0]["unavailable_reason"],
        "source_unresponsive"
    );
    assert_eq!(body(&reply)["tokens"][3]["available"], true);
    drop(holder);
}

#[tokio::test(start_paused = true)]
async fn queued_then_hung_status_gets_a_source_budget_after_the_queue_wait() {
    let block = Arc::new(Block::default());
    let release = Release(block.clone());
    let source = Arc::new(FakeStatus {
        block_pim: Some(block.clone()),
        ..Default::default()
    });
    let planes = Arc::new(fixture(source.clone(), Platform::MacOs));
    let gate = Arc::new(reader_terminal(request(json!({"method": DESCRIBE}))));
    let holder = unit_in(&planes, Token::Calendar)
        .unwrap()
        .arrive_for_test(gate)
        .unwrap()
        .wait()
        .await
        .unwrap();
    let start = tokio::time::Instant::now();
    let request_planes = planes.clone();
    let work = tokio::spawn(async move {
        exchange(
            &request_planes,
            &facts("prefrontal"),
            json!({"method": DESCRIBE}),
        )
        .await
    });
    while source.calls.load(Ordering::SeqCst) < 1 {
        tokio::task::yield_now().await;
    }
    wait_for_status_to_release(unit_in(&planes, Token::Mail).unwrap()).await;
    tokio::time::advance(std::time::Duration::from_millis(9_999)).await;
    drop(holder);
    block.started.notified().await;
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    let reply = work.await.unwrap();
    assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
    assert_eq!(
        body(&reply)["tokens"][0]["unavailable_reason"],
        "source_unresponsive"
    );
    assert_eq!(body(&reply)["tokens"][3]["available"], true);
    assert_eq!(start.elapsed(), std::time::Duration::from_millis(19_999));
    drop(release);
}
