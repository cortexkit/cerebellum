use super::*;
use crate::{
    ability_source::{SourceUnit, UnitKind, UnitStatus},
    browser::BrowserPlane,
    HealthState, Planes, TerminalArbiter,
};
use cerebellum_ability::{address::Address, schema::token_schemas};
use serde_json::Map;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Condvar, Mutex,
};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};

mod retired_wire;
mod serving_tests;
pub(crate) mod for_readers {
    pub(crate) use super::serving_tests::{call, list, reserved};
    pub(crate) use super::{
        assert_refusal, body, exchange, facts, fixture, flow, request, Block, Release, CALL,
        DESCRIBE, SCOPE_CHOICES,
    };
}
mod use_tool;
pub(crate) use use_tool::counting_mail_plane;
pub(crate) use use_tool::fake_calendar_plane;
#[cfg(all(app_commands_reviewed, mail_reviewed))]
pub(crate) use use_tool::CommandHarness;

pub(crate) const DESCRIBE: &str = "fixture.status";
pub(crate) const SCOPE_CHOICES: &str = "fixture.choices";
const SETUP: &str = "fixture.setup";
pub(crate) const CALL: &str = "fixture.read";

fn principal(name: &str) -> Option<Principal> {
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

#[derive(Default)]
struct FakeStatus {
    calls: AtomicUsize,
    seen: Mutex<Vec<Vec<Token>>>,
    fail_pim: bool,
    block_pim: Option<Arc<Block>>,
}

#[derive(Default)]
pub(crate) struct Block {
    pub(crate) started: tokio::sync::Notify,
    pub(crate) done: Mutex<bool>,
    pub(crate) wake: Condvar,
}
impl Block {
    fn release(&self) {
        *self.done.lock().unwrap() = true;
        self.wake.notify_all();
    }
}
pub(crate) struct Release(pub(crate) Arc<Block>);
impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl StatusSource for FakeStatus {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(tokens.to_vec());
        if tokens.contains(&Token::Calendar) {
            if let Some(block) = &self.block_pim {
                block.started.notify_one();
                let mut done = block.done.lock().unwrap();
                while !*done {
                    done = block.wake.wait(done).unwrap();
                }
            }
            if self.fail_pim {
                return Err(());
            }
        }
        Ok(tokens
            .iter()
            .map(|&token| {
                (
                    token,
                    Availability {
                        unavailable_reason: None,
                    },
                )
            })
            .collect())
    }
}

impl AbilityPlane {
    async fn describe(&self, gate: Arc<TerminalArbiter>) -> Value {
        let mut checks = tokio::task::JoinSet::new();
        let mut statuses = Vec::new();
        for unit in self.units.iter() {
            #[cfg(notes_reviewed)]
            if unit.kind() == UnitKind::Notes {
                // Notes has no helper. Describing Notes must not open the app
                // or test the person's Automation permission.
                if !unit.quarantined() {
                    statuses.push((
                        Token::Notes,
                        Availability {
                            unavailable_reason: None,
                        },
                    ));
                }
                continue;
            }
            let unit = unit.clone();
            let source = self.source.clone();
            let gate = gate.clone();
            let tokens = if unit.kind() == UnitKind::Pim && !self.macos_14_or_newer {
                &[Token::Contacts][..]
            } else {
                unit.kind().tokens()
            };
            let helper = self
                .helpers
                .as_ref()
                .map(|helpers| helpers.for_unit(unit.kind()));
            checks.spawn(async move {
                if let Some(helper) = helper {
                    helper::describe(&unit, &helper, gate, tokens).await
                } else {
                    unit.status_for_tokens(source, gate, tokens).await
                }
            });
        }
        while let Some(result) = checks.join_next().await {
            if let Ok(UnitStatus::Responsive(values)) = result {
                statuses.extend(values);
            }
        }
        let tokens: Vec<_> = token_schemas(self.platform)
            .into_iter()
            .map(|schema| {
                let reason = if self.os_unsupported(schema.token) {
                    Some("os_unsupported")
                } else {
                    statuses
                        .iter()
                        .find(|(token, _)| *token == schema.token)
                        .map_or(Some("source_unresponsive"), |(_, availability)| {
                            availability.unavailable_reason
                        })
                };
                let mut entry = serde_json::to_value(schema).unwrap();
                entry["available"] = json!(reason.is_none());
                if let Some(reason) = reason {
                    entry["unavailable_reason"] = json!(reason);
                }
                entry
            })
            .collect();
        json!({"tokens": tokens})
    }

    /// For settings tests: nothing can be listed from any store, for this reason.
    pub(crate) fn for_refused_access_tests(platform: Platform, reason: &'static str) -> Self {
        struct Refusing(&'static str);
        impl StatusSource for Refusing {
            fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
                let refused = |&token| (token, Availability::unavailable(self.0));
                Ok(tokens.iter().map(refused).collect())
            }
        }
        // A system that is too old is refused before anything is read.
        let system_is_new_enough = reason != "os_unsupported";
        Self::new(platform, Arc::new(Refusing(reason)), system_is_new_enough)
    }

    pub(crate) fn for_access_tests(
        platform: Platform,
        choices: Arc<Mutex<Vec<serving::ScopeChoice>>>,
        source_calls: Arc<AtomicUsize>,
    ) -> Self {
        struct Choices {
            records: Arc<Mutex<Vec<serving::ScopeChoice>>>,
            source_calls: Arc<AtomicUsize>,
        }
        impl StatusSource for Choices {
            fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
                self.source_calls.fetch_add(1, Ordering::SeqCst);
                FakeStatus::default().status(tokens)
            }

            fn choices(&self, _: Token) -> Result<Vec<serving::ScopeChoice>, Refusal> {
                self.source_calls.fetch_add(1, Ordering::SeqCst);
                Ok(self.records.lock().unwrap().clone())
            }

            // As the macOS helper does for an address on no contact card: one
            // option per address, in its canonical spelling.
            fn choices_with_saved(
                &self,
                token: Token,
                saved: &[String],
            ) -> Result<Vec<serving::ScopeChoice>, Refusal> {
                let mut choices = self.choices(token)?;
                for id in saved {
                    let Some(address) = id.strip_prefix("h:").map(Address::parse) else {
                        continue;
                    };
                    let id = format!("h:{}", address.canonical());
                    if choices.iter().any(|choice| choice.id == id) {
                        continue;
                    }
                    choices.push(serving::ScopeChoice {
                        id,
                        label: address.canonical().into(),
                        account: None,
                        kind: None,
                        detail: None,
                    });
                }
                Ok(choices)
            }

            fn read(
                &self,
                _: Token,
                _: &str,
                _: &ValidatedArgs,
                _: &BoundScope,
            ) -> Result<serving::SourceRead, Refusal> {
                self.source_calls.fetch_add(1, Ordering::SeqCst);
                Err(Refusal::SourceFailed)
            }
        }
        Self::new(
            platform,
            Arc::new(Choices {
                records: choices,
                source_calls,
            }),
            true,
        )
    }

    /// A plane whose stores are set up but can't be read.
    pub(crate) fn unreadable_for_access_tests(platform: Platform) -> Self {
        Self::new(platform, Arc::new(FakeStatus::default()), true)
    }
}

pub(crate) fn fixture(source: Arc<dyn StatusSource>, platform: Platform) -> Planes {
    let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
    let mut management = crate::management::ManagementPlane::new(Arc::new(
        crate::computer_capability::apps::PlatformResolver::new(),
    ));
    management.abilities.abilities = Arc::new(AbilityPlane::new(platform, source, true));
    planes.management = Arc::new(management);
    planes
}

async fn wait_for_status_to_release(unit: &SourceUnit) {
    let gate = Arc::new(TerminalArbiter::new(request(json!({"method": DESCRIBE}))));
    let waiting = unit.arrive(gate).unwrap().wait();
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

// Existing adapter fixtures express their inputs as JSON. Translate them to
// internal operations without exercising a management envelope or admission.
async fn dispatch(
    plane: &AbilityPlane,
    _browser: &BrowserPlane,
    _facts: &AcceptedBindFacts,
    method: &str,
    request: &Map<String, Value>,
    gate: Arc<TerminalArbiter>,
) -> Result<Option<Value>, Refusal> {
    if method == DESCRIBE {
        return Ok(Some(plane.describe(gate).await));
    }
    let params = request["params"].as_object().unwrap();
    let token = Token::parse(params["token"].as_str().unwrap()).unwrap();
    assert!(plane.platform.tokens().contains(&token));
    if plane.os_unsupported(token) {
        return Err(Refusal::Unavailable("os_unsupported"));
    }
    let operation = match method {
        CALL => {
            let op = params["op"].as_str().unwrap();
            let scope =
                validate_scope(token, &params["scope"]).map_err(|_| Refusal::ScopeInvalid)?;
            let args = StoreCall::prepare(token, op, &params["args"], None)
                .map_err(|_| Refusal::ArgsInvalid)?
                .args;
            if let Some(cursor) = args.cursor() {
                CursorContext::for_call(token, op, &args, &scope)
                    .and_then(|context| context.validate(cursor))
                    .map_err(|_| Refusal::ArgsInvalid)?;
            }
            check_message_scope(token, op, &args, &scope)?;
            ReadOperation::Call {
                op: op.into(),
                args,
                scope,
            }
        }
        SCOPE_CHOICES => ReadOperation::choices(params),
        SETUP => {
            assert!(plane.helpers.is_some(), "setup runs only on the helper");
            ReadOperation::Setup
        }
        _ => unreachable!("unknown reader fixture"),
    };
    plane
        .read(token, gate, operation, || Ok(()))
        .await
        .map(|result| result.map(wire_read))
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

#[test]
fn catalog_mapping_matches_entorhinal_resolver_token_vectors() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../tests/vectors/ability-v1/catalog-token-mapping.json"
    ))
    .unwrap();
    for value in vectors["capability_tokens"]["valid"].as_array().unwrap() {
        assert!(map_capability(value.as_str().unwrap()).is_some(), "{value}");
    }
    for value in vectors["capability_tokens"]["invalid"].as_array().unwrap() {
        assert!(map_capability(value.as_str().unwrap()).is_none(), "{value}");
    }
    let mapping = &vectors["capability_manifest_mapping"];
    for pair in mapping["pairs"].as_array().unwrap() {
        let token = pair["token"].as_str().unwrap();
        let capability = pair["capability"].as_str().unwrap();
        assert_eq!(map_capability(token).as_deref(), Some(capability));
        assert_eq!(map_capability(capability).as_deref(), Some(token));
    }
    assert!(map_capability(mapping["token_too_long"].as_str().unwrap()).is_none());
    for value in mapping["capability_not_a_token"].as_array().unwrap() {
        assert!(map_capability(value.as_str().unwrap()).is_none(), "{value}");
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
        let plane = AbilityPlane::new(platform, Arc::new(UnavailableSource(platform)), true);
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
    let holder = planes
        .management
        .abilities
        .abilities
        .units
        .for_token(Token::Calendar)
        .unwrap()
        .arrive(gate)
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
    wait_for_status_to_release(
        planes
            .management
            .abilities
            .abilities
            .units
            .for_token(Token::Mail)
            .unwrap(),
    )
    .await;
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
    assert!(planes
        .management
        .abilities
        .abilities
        .units
        .for_token(Token::Calendar)
        .unwrap()
        .quarantined());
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
    let holder = planes
        .management
        .abilities
        .abilities
        .units
        .for_token(Token::Calendar)
        .unwrap()
        .arrive(gate)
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
    wait_for_status_to_release(
        planes
            .management
            .abilities
            .abilities
            .units
            .for_token(Token::Mail)
            .unwrap(),
    )
    .await;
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
    let holder = planes
        .management
        .abilities
        .abilities
        .units
        .for_token(Token::Calendar)
        .unwrap()
        .arrive(gate)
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
    wait_for_status_to_release(
        planes
            .management
            .abilities
            .abilities
            .units
            .for_token(Token::Mail)
            .unwrap(),
    )
    .await;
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
