use crate::{
    ability::{
        platform,
        serving::{ReadReply, ReadRequest, ReadResult},
        AbilityPlane, Refusal, StoreCall,
    },
    ability_grants::{
        card_picks::{PickError, PickRequest},
        InvocationGuard,
    },
    ability_source::{SourceUnit, UnitKind},
    browser::BrowserPlane,
    AcceptedBindFacts, HealthState, Planes, TerminalArbiter,
};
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
use serde_json::{json, Map, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};

mod serving_tests;
pub(crate) mod for_readers {
    pub(crate) use super::serving_tests::helper_tests::{
        for_access_setup_tests, for_permission_setup_test,
    };
    pub(crate) use super::serving_tests::reserved;
    pub(crate) use super::{
        assert_refusal, body, exchange, facts, fixture, flow, principal, request,
    };
    pub(crate) use cerebellum_ability_service::for_tests::ability::reader::{
        call, list, CALL, DESCRIBE, SCOPE_CHOICES,
    };
    pub(crate) use cerebellum_ability_service::for_tests::ability::status::{
        Block, FakeStatus, Release,
    };
}

pub(crate) fn principal(name: &str) -> Option<Principal> {
    Some(Principal::Reserved {
        module_id: name.into(),
    })
}

pub(crate) fn facts(name: &str) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("ability-test", "session"),
        principal(name),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}

fn stamp(kind: ScopeKind, attrs: ScopeAttributes) -> ScopeStamp {
    ScopeStamp::new(principal("prefrontal").unwrap(), "ability-test", 1, kind)
        .with_owner_authorized(true)
        .with_attributes(attrs)
}

pub(crate) fn flow() -> AcceptedBindFacts {
    facts("basal").with_scope(Some(stamp(
        ScopeKind::Ephemeral,
        ScopeAttributes::new().with_flow_id(Some("flow-test".into())),
    )))
}

fn unit_in(planes: &Planes, token: Token) -> Option<&SourceUnit> {
    cerebellum_ability_service::for_tests::ability::unit(
        &planes.management.abilities.abilities,
        token,
    )
}

pub(crate) fn fixture(source: Arc<dyn StatusSource>, platform: Platform) -> Planes {
    let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
    let mut management = crate::management::ManagementPlane::new(Arc::new(
        crate::computer_capability::apps::PlatformResolver::new(),
    ));
    management.abilities.abilities = Arc::new(stores::plane(platform, source));
    planes.management = Arc::new(management);
    planes
}

async fn wait_for_status_to_release(unit: &SourceUnit) {
    let gate = Arc::new(TerminalArbiter::new(request(json!({"method": DESCRIBE}))));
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

pub(crate) fn request(body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        19,
        1,
        7,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

async fn dispatch(
    plane: &AbilityPlane,
    _browser: &BrowserPlane,
    _facts: &AcceptedBindFacts,
    method: &str,
    request: &Map<String, Value>,
    gate: Arc<TerminalArbiter>,
) -> Result<Option<Value>, Refusal> {
    reader::dispatch(plane, method, request, gate).await
}

pub(crate) async fn exchange(planes: &Planes, facts: &AcceptedBindFacts, inputs: Value) -> Frame {
    let frame = request(inputs.clone());
    let gate = Arc::new(TerminalArbiter::new(frame.clone()));
    let result = dispatch(
        &planes.management.abilities.abilities,
        &planes.browser,
        facts,
        inputs["method"].as_str().unwrap(),
        inputs.as_object().unwrap(),
        gate,
    )
    .await;
    let (writer, mut reader) = tokio::sync::mpsc::channel(1);
    respond(&frame, &writer, result).await;
    reader.recv().await.unwrap()
}

async fn respond(
    frame: &Frame,
    writer: &tokio::sync::mpsc::Sender<Frame>,
    result: Result<Option<Value>, Refusal>,
) {
    let (ver, channel, epoch, corr) = (
        frame.header.ver,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
    );
    match result {
        Ok(Some(reply)) => crate::send_tool_response(writer, ver, channel, epoch, corr, reply)
            .await
            .unwrap(),
        Err(refusal) => {
            let (code, message) = refusal.wire();
            crate::send_route_error(writer, ver, channel, epoch, corr, code, message)
                .await
                .unwrap();
        }
        Ok(None) => (),
    }
}

pub(crate) fn body(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.body).unwrap()
}
pub(crate) fn assert_refusal(frame: &Frame, code: &str) {
    assert_eq!(frame.header.ty, FrameType::Error, "{}", body(frame));
    let body = body(frame);
    assert_eq!(body["code"], code);
    assert_eq!(body.as_object().unwrap().len(), 2);
    assert!(body["message"].is_string());
}
#[test]
fn declared_manifest_capabilities_pass_pinned_hello_and_placement_grammar() {
    use subc_protocol::manifest::{
        validate_hello_capability_grammar, validate_manifest_capability_grammar,
    };
    let manifest = crate::manifest::build("cerebellum");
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
    let before = serde_json::to_value(crate::manifest::build("cerebellum")).unwrap();
    for platform in [Platform::MacOs, Platform::Windows, Platform::Linux] {
        let plane = stores::unavailable_readers(platform);
        let reply = plane
            .describe(Arc::new(TerminalArbiter::new(request(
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
        serde_json::to_value(crate::manifest::build("cerebellum")).unwrap(),
        before
    );
}

async fn assert_pending(method: &str, route: AcceptedBindFacts, code: &str) {
    let source = Arc::new(FakeStatus::default());
    let planes = fixture(source.clone(), platform());
    let before = planes.activity_lines_for_test();
    let gate = Arc::new(TerminalArbiter::new(request(json!({"method": method}))));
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
    let gate = Arc::new(TerminalArbiter::new(request(json!({"method":DESCRIBE}))));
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
    let gate = Arc::new(TerminalArbiter::new(request(json!({"method": DESCRIBE}))));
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
