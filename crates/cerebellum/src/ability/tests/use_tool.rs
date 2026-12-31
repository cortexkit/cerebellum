use super::*;
use crate::{
    ability_grants::{turn_on::AbilityVersion, AbilityGrants, GrantRow, Picks},
    cingulate_client::{
        desk::ConsentDesk, features::CingulateFeatures, wire, Reply, ScriptedCingulate,
    },
    flat_tools::{ABILITY_USE, ABILITY_USE_CAPABILITY},
};
use cerebellum_ability::{
    filter::TaggedItem,
    items::Event,
    package::{builtin_manifest, parse_builtin},
    page::ScopeChoice,
    Item,
};
use tokio::sync::mpsc;

mod automations_discovery;
#[cfg(any_app_commands_reviewed)]
mod commands;
#[cfg(all(app_commands_reviewed, mail_reviewed))]
pub(crate) use commands::CommandHarness;
mod native;
mod organizer_changes;
mod organizer_resends;
mod packaged;
mod permission_ended;
mod runner;

const AGENT: &str = "fixture-alfonso";
const CALENDAR: &str = "@cortexkit/ability-calendar";
const ASK: &str = "el_ability_test";
const CHANNEL: u16 = 51;

#[derive(Default)]
struct FakeStore {
    steps: Mutex<Vec<&'static str>>,
    scopes: Mutex<Vec<(BoundScope, usize, String)>>,
    availability: Option<&'static str>,
    events: Vec<Event>,
    read_error: Option<Refusal>,
    block_read: Option<Arc<Block>>,
}

pub(crate) fn fake_calendar_plane() -> AbilityPlane {
    AbilityPlane::new(Platform::Linux, Arc::new(FakeStore::default()), true)
}

pub(crate) fn counting_mail_plane() -> (AbilityPlane, impl Fn() -> bool) {
    let source = Arc::new(FakeStore::default());
    let plane = AbilityPlane::new(
        Platform::MacOs,
        Arc::clone(&source) as Arc<dyn StatusSource>,
        true,
    );
    (plane, move || {
        source.steps.lock().unwrap().contains(&"read")
    })
}

impl StatusSource for FakeStore {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
        self.steps.lock().unwrap().push("status");
        Ok(tokens
            .iter()
            .map(|&token| {
                (
                    token,
                    Availability {
                        unavailable_reason: self.availability,
                    },
                )
            })
            .collect())
    }

    fn choices(&self, token: Token) -> Result<Vec<ScopeChoice>, Refusal> {
        assert!(matches!(token, Token::Calendar | Token::Mail), "{token:?}");
        self.steps.lock().unwrap().push("choices");
        Ok(["first", "second"]
            .map(|id| ScopeChoice {
                id: id.into(),
                label: id.into(),
                account: None,
                kind: None,
                detail: None,
            })
            .into())
    }

    fn read(
        &self,
        token: Token,
        op: &str,
        args: &ValidatedArgs,
        scope: &BoundScope,
    ) -> Result<serving::SourceRead, Refusal> {
        assert_eq!(token, scope.token());
        self.steps.lock().unwrap().push("read");
        self.scopes
            .lock()
            .unwrap()
            .push((scope.clone(), args.limit().unwrap_or(0), op.to_owned()));
        if let Some(block) = &self.block_read {
            block.started.notify_one();
            let mut done = block.done.lock().unwrap();
            while !*done {
                done = block.wake.wait(done).unwrap();
            }
        }
        if let Some(error) = self.read_error {
            return Err(error);
        }
        Ok(serving::SourceRead {
            containers: ["first", "second", "bound", "outside"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            time_zone: Some("America/New_York".into()),
            omitted: 0,
            records: self
                .events
                .iter()
                .cloned()
                .map(|event| serving::SourceRecord {
                    tagged: TaggedItem::from_item(Item::Event(event)),
                    reminder_due: None,
                })
                .collect(),
        })
    }
}

struct Fixture {
    planes: Planes,
    source: Arc<FakeStore>,
    service: Arc<ScriptedCingulate>,
}

impl Fixture {
    fn new(availability: Option<&'static str>) -> Self {
        Self::with_source(
            Platform::Linux,
            FakeStore {
                availability,
                ..Default::default()
            },
        )
    }

    fn with_source(platform: Platform, source: FakeStore) -> Self {
        let source = Arc::new(source);
        Self::with_planes(fixture(source.clone(), platform), source)
    }

    fn with_planes(mut planes: Planes, source: Arc<FakeStore>) -> Self {
        Arc::get_mut(&mut planes.management)
            .unwrap()
            .abilities
            .ability_grants = Some(Arc::new(AbilityGrants::in_memory()));
        let service = ScriptedCingulate::new().accept_execution_reports();
        service.report_features(Some(CingulateFeatures {
            card_picks: true,
            card_presence: true,
            ..Default::default()
        }));
        planes.consent = Arc::new(ConsentDesk::new(Arc::new(service.clone())));
        Self {
            planes,
            source,
            service,
        }
    }

    fn store(&self) -> &AbilityGrants {
        self.planes
            .management
            .abilities
            .ability_grants
            .as_ref()
            .unwrap()
    }

    fn seed(&self, agent: &str) {
        self.seed_picks(agent, Token::Calendar, &["second"]);
    }

    fn seed_picks(&self, agent: &str, token: Token, ids: &[&str]) {
        if token == Token::Mail {
            self.store().enable_unrestricted_mail_fixture(agent);
        }
        let version =
            AbilityVersion::from_package(&parse_builtin(builtin_manifest(token)).unwrap());
        let snapshot = self.store().snapshot(agent, &version.ability).unwrap();
        let row = GrantRow {
            agent_id: agent.into(),
            ability: version.ability.clone(),
            reach_digest: version.reach_digest.clone(),
            acts_allowed: version.acts,
            reach: version.reach.clone(),
            granted_at_ms: 1,
            machine_uuid: None,
            picks: Picks {
                apps: vec![],
                sites: vec![],
                stores: if ids.is_empty() {
                    Default::default()
                } else {
                    [(
                        token.as_str().into(),
                        ids.iter().map(|&id| id.into()).collect(),
                    )]
                    .into()
                },
            },
        };
        if self.store().supports_changes(&row.ability) {
            let change = self
                .store()
                .capture_settings_change(&version, snapshot.row.as_ref(), Some(false), || true)
                .unwrap_or_else(|_| panic!("the fixture can capture a reading-only save"));
            let captured = self
                .store()
                .capture_settings_save([(row, snapshot.stamp, change.as_ref())])
                .unwrap();
            assert!(matches!(
                self.store()
                    .commit_settings_save(captured, None, || true, |_, _| true, None)
                    .unwrap(),
                Some(crate::ability_grants::settings_save::SettingsSave::Saved(_))
            ));
            return;
        }
        self.store()
            .compare_and_write(row, snapshot.stamp)
            .unwrap()
            .unwrap();
    }

    fn bind(
        &self,
        channel: u16,
        scope: &str,
        flow: bool,
        agent: Option<&str>,
        delegates: bool,
        capability: &str,
    ) {
        let mut facts = AcceptedBindFacts::from_bind(
            &BindIdentity::new("ability-use-fixture", "session"),
            principal(if flow { "basal" } else { "prefrontal" }),
            None,
            None,
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        )
        .with_scope(Some(
            ScopeStamp::new(
                principal("prefrontal").unwrap(),
                scope,
                1,
                if flow {
                    ScopeKind::Ephemeral
                } else {
                    ScopeKind::Head
                },
            )
            .with_owner_authorized(true)
            .with_attributes(
                ScopeAttributes::new()
                    .with_delegates(delegates)
                    .with_agent_id(agent.map(str::to_owned))
                    .with_flow_id(flow.then(|| "fixture-flow".into())),
            ),
        ));
        facts.effective_capability_scope = Some(vec![capability.into()]);
        self.planes.routes.insert(channel, 1, facts);
    }

    fn head(&self) {
        self.bind(
            CHANNEL,
            "ability-head",
            false,
            Some(AGENT),
            true,
            ABILITY_USE_CAPABILITY,
        );
    }

    async fn call(
        &self,
        channel: u16,
        ability: &str,
        action: &str,
        input: Value,
        key: Option<&str>,
    ) -> (FrameType, Value) {
        self.call_with_timeout(
            channel,
            ability,
            action,
            input,
            key,
            std::time::Duration::from_secs(5),
        )
        .await
    }

    async fn call_with_timeout(
        &self,
        channel: u16,
        ability: &str,
        action: &str,
        input: Value,
        key: Option<&str>,
        timeout: std::time::Duration,
    ) -> (FrameType, Value) {
        let mut body = json!({"name": ABILITY_USE, "arguments": {"ability": ability, "action": action, "input": input}});
        if let Some(key) = key {
            body["call_key"] = json!(key);
        }
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            channel,
            1,
            7,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        let (writer, mut outgoing) = mpsc::channel(8);
        crate::handle_frame_for_test(frame, &writer, &self.planes)
            .await
            .unwrap();
        let reply = tokio::time::timeout(timeout, outgoing.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(outgoing.try_recv().is_err(), "one terminal reply");
        (
            reply.header.ty,
            serde_json::from_slice(&reply.body).unwrap(),
        )
    }

    async fn calendar(&self, key: Option<&str>) -> Value {
        let (ty, reply) = self
            .call(CHANNEL, CALENDAR, "calendars.list", json!({}), key)
            .await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        reply
    }
}

#[tokio::test]
async fn native_events_read_rechecks_its_original_grant_before_reading() {
    let mut fixture = Fixture::new(None);
    fixture.head();
    fixture.seed(AGENT);
    let management = Arc::get_mut(&mut fixture.planes.management).unwrap();
    let store = management
        .abilities
        .ability_grants
        .as_ref()
        .unwrap()
        .clone();
    Arc::get_mut(&mut management.abilities.abilities)
        .unwrap()
        .before_read = Some(Arc::new(move || {
        let mut row = store.snapshot(AGENT, CALENDAR).unwrap().row.unwrap();
        store.revoke(AGENT, CALENDAR).unwrap();
        row.picks
            .stores
            .insert(Token::Calendar.as_str().into(), vec!["first".into()]);
        let stamp = store.snapshot(AGENT, CALENDAR).unwrap().stamp;
        store.compare_and_write(row, stamp).unwrap().unwrap();
    }));

    let (kind, reply) = fixture
        .call(
            CHANNEL,
            CALENDAR,
            "events.list",
            json!({"from_ms":0, "to_ms":60_000}),
            None,
        )
        .await;
    assert_eq!(kind, FrameType::Response);
    assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
    assert!(
        fixture.source.steps.lock().unwrap().is_empty(),
        "the old picks must not reach the source"
    );
}

fn calendar_unit(fixture: &Fixture) -> &SourceUnit {
    fixture
        .planes
        .management
        .abilities
        .abilities
        .units
        .for_token(Token::Calendar)
        .unwrap()
}

async fn hold_calendar(unit: &SourceUnit) -> crate::ability_source::SourceLease {
    unit.arrive(Arc::new(TerminalArbiter::new(request(json!({})))))
        .unwrap()
        .wait()
        .await
        .unwrap()
}

fn regrant_first_calendar(fixture: &Fixture, ability: &str) {
    let store = fixture.store();
    let mut row = store.snapshot(AGENT, ability).unwrap().row.unwrap();
    let token = Token::Calendar.as_str();
    assert_eq!(row.picks.stores[token], ["second"]);
    store.revoke(AGENT, ability).unwrap().unwrap();
    row.picks.stores.insert(token.into(), vec!["first".into()]);
    store
        .compare_and_write(row, store.snapshot(AGENT, ability).unwrap().stamp)
        .unwrap()
        .unwrap();
}

async fn wait_for_queued_calendar(unit: &SourceUnit) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !unit.has_users_for_test(2) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the ability read must queue behind the held calendar lease");
}

#[tokio::test]
async fn native_events_read_does_not_use_old_picks_after_its_lease_wait() {
    let fixture = Fixture::new(None);
    fixture.head();
    fixture.seed(AGENT);
    let unit = calendar_unit(&fixture);
    let lease = hold_calendar(unit).await;
    let call = fixture.call(
        CHANNEL,
        CALENDAR,
        "events.list",
        json!({"from_ms":0,"to_ms":60_000}),
        None,
    );
    tokio::pin!(call);
    tokio::select! {
        () = wait_for_queued_calendar(unit) => {},
        reply = &mut call => panic!("the call must wait on its lease: {reply:?}"),
    }
    regrant_first_calendar(&fixture, CALENDAR);
    drop(lease);

    let (kind, reply) = call.await;
    assert_eq!(kind, FrameType::Response);
    assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
    assert!(reply.get("ability_progress").is_none());
    assert!(fixture.source.steps.lock().unwrap().is_empty());
}

#[tokio::test]
async fn missing_or_unattested_agent_refuses_before_loading_grants() {
    for (flow, agent, delegates) in [
        (false, None, true),
        (true, Some(AGENT), false),
        (true, None, false),
    ] {
        let fixture = Fixture::new(None);
        fixture.bind(
            CHANNEL,
            "agent-admission",
            flow,
            agent,
            delegates,
            ABILITY_USE_CAPABILITY,
        );
        assert_eq!(
            fixture.calendar(None).await,
            json!({"outcome": "ability_agent_required"})
        );
        assert_eq!(fixture.store().load_count(), 0);
        assert_eq!(fixture.service.opens(), 0);
    }
}

#[tokio::test]
async fn flow_miss_has_settings_remedy_and_never_touches_a_source() {
    let fixture = Fixture::new(Some("permission_missing"));
    fixture.bind(
        CHANNEL,
        "delegated-flow",
        true,
        Some(AGENT),
        true,
        ABILITY_USE_CAPABILITY,
    );
    let reply = fixture.calendar(None).await;
    assert_eq!(
        reply,
        json!({"outcome":"ability_grant_required", "remedy":"Turn on this ability in this Fonso's settings."})
    );
    assert!(fixture.source.steps.lock().unwrap().is_empty());
    assert_eq!(fixture.service.opens(), 0);
}

#[tokio::test]
async fn retired_ability_is_indistinguishable_from_an_unknown_ability() {
    let fixture = Fixture::with_source(Platform::MacOs, FakeStore::default());
    fixture.head();
    let (kind, reply) = fixture
        .call(
            CHANNEL,
            cerebellum_ability::package::MAIL_ADDRESS,
            "messages.list",
            json!({}),
            None,
        )
        .await;
    assert_eq!(kind, FrameType::Response);
    let expected = fixture
        .call(
            CHANNEL,
            "@example/ability-unknown",
            "messages.list",
            json!({}),
            None,
        )
        .await;
    assert_eq!((kind, reply), expected);
    assert!(fixture.source.steps.lock().unwrap().is_empty());
    assert_eq!(fixture.service.opens(), 0);
}

#[tokio::test]
async fn capability_scope_denial_precedes_the_grants_store() {
    let fixture = Fixture::new(None);
    fixture.bind(
        CHANNEL,
        "flow-scope",
        true,
        Some(AGENT),
        true,
        "browser.use/v1",
    );
    let (ty, reply) = fixture
        .call(CHANNEL, CALENDAR, "calendars.list", json!({}), None)
        .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "capability_denied");
    assert_eq!(fixture.store().load_count(), 0);
}

#[tokio::test]
async fn unknown_lists_installed_builtins_and_never_audits_untrusted_names() {
    let fixture = Fixture::new(None);
    fixture.head();
    fixture.seed(AGENT);
    let (_, reply) = fixture
        .call(
            CHANNEL,
            "@example/ability-name-marker",
            "action-marker",
            json!({}),
            None,
        )
        .await;
    assert_eq!(reply["outcome"], "ability_unknown");
    let abilities = reply["detail"]["abilities"].as_array().unwrap();
    assert_eq!(
        abilities
            .iter()
            .map(|ability| ability["ability"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            CALENDAR,
            "@cortexkit/ability-contacts",
            "@cortexkit/ability-reminders"
        ]
    );
    assert_eq!(
        abilities
            .iter()
            .map(|ability| ability["turned_on"].as_bool().unwrap())
            .collect::<Vec<_>>(),
        [true, false, false]
    );
    let (_, reply) = fixture
        .call(CHANNEL, CALENDAR, "action-marker", json!({}), None)
        .await;
    assert_eq!(reply["outcome"], "ability_unknown_action");
    assert_eq!(
        reply["detail"]["operations"],
        json!(["calendars.list", "events.list", "events.get"])
    );
    let export = fixture.planes.activity_lines_for_test();
    assert!(
        !export.contains("marker"),
        "unknown names or actions are not audited"
    );
    assert!(export.contains("ability_unknown_action"));
    assert!(export.contains(CALENDAR));
    assert!(fixture.source.steps.lock().unwrap().is_empty());
}

#[tokio::test]
async fn organizer_changes_call_never_falls_through_to_the_reader() {
    for platform in [Platform::MacOs, Platform::Linux] {
        let fixture = Fixture::with_source(platform, FakeStore::default());
        fixture.head();
        let (_, reply) = fixture
            .call(
                CHANNEL,
                "@cortexkit/ability-reminders",
                "reminders.complete",
                json!({"list": "list-id", "id": "reminder-id", "revision": "revision"}),
                None,
            )
            .await;
        if cfg!(organizer_changes_reviewed) && platform == Platform::MacOs {
            assert_eq!(reply["outcome"], "call_key_required");
        } else {
            assert_eq!(reply["outcome"], "ability_unknown_action");
            assert_eq!(
                reply["detail"]["operations"],
                json!(["lists.list", "reminders.list", "reminders.get"])
            );
        }
        assert!(fixture.source.steps.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn input_failures_do_not_open_a_desk_session_or_read_a_source() {
    let fixture = Fixture::new(None);
    fixture.head();
    let package = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
    let operations = package.manifest()["operations"].as_array().unwrap();
    for (action, input, field) in [
        (
            "calendars.list",
            json!({"limit": "private-marker"}),
            "limit",
        ),
        (
            "events.list",
            json!({"from_ms":0, "to_ms":8_000_000_000_i64}),
            "from_ms/to_ms",
        ),
    ] {
        let (_, reply) = fixture.call(CHANNEL, CALENDAR, action, input, None).await;
        let operation = operations.iter().find(|op| op["name"] == action).unwrap();
        assert_eq!(reply["outcome"], "ability_input_invalid", "{reply}");
        assert_eq!(reply["detail"]["schema"], "input");
        assert_eq!(reply["detail"]["input_schema"], operation["input"]);
        assert_eq!(reply["detail"]["field"], field);
        assert!(!reply["detail"]["problem"].as_str().unwrap().is_empty());
    }
    assert_eq!(fixture.service.opens(), 0);
    assert!(fixture.source.steps.lock().unwrap().is_empty());
    assert!(!fixture
        .planes
        .activity_lines_for_test()
        .contains("private-marker"));
}

#[tokio::test]
async fn checked_card_feature_is_tested_before_source_status() {
    let fixture = Fixture::new(None);
    fixture.head();
    fixture.service.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_presence: false,
        ..Default::default()
    }));
    assert_eq!(
        fixture.calendar(None).await["outcome"],
        "ability_card_unsupported"
    );
    assert_eq!(fixture.service.opens(), 1);
    assert!(fixture.service.methods().is_empty());
    assert!(fixture.source.steps.lock().unwrap().is_empty());

    fixture.seed(AGENT);
    assert_eq!(fixture.calendar(None).await["result"], json!({"items": []}));
    assert_eq!(
        fixture.service.opens(),
        1,
        "a covered call does not check card features"
    );
}

fn answer(service: &ScriptedCingulate, decision: &str) -> Value {
    let calls = service.calls();
    let (_, request) = calls
        .iter()
        .find(|(method, _)| method == wire::CONSENT_REQUEST)
        .expect("card request");
    assert_eq!(request["require_presence"], true);
    assert_eq!(request["title"], "Allow Calendar?");
    json!({"elicitation_id": ASK, "state": "answered", "answered_choice_id": decision,
        "picks_digest": request["picks_digest"], "presence": "verified",
        "selections": {"calendar": [request["card_picks"]["sections"][0]["options"][1]["id"]]}})
}

#[tokio::test]
async fn classic_person_stop_closes_the_ability_card_in_both_frame_orders() {
    use crate::call_mode_tests::classic_stop as classic;

    for cancel_first in [false, true] {
        let fixture = Fixture::new(None);
        fixture.head();
        fixture.service.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":ASK})),
        );
        let request = json!({"name":ABILITY_USE,"call_key":classic::CALL_KEY,"arguments":{
            "ability":CALENDAR,"action":"calendars.list","input":{}
        }});
        let call = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            CHANNEL,
            1,
            7,
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        classic::check_both_stop_frames(&fixture.planes, &fixture.service, call, ASK, cancel_first)
            .await;
        let yes = answer(&fixture.service, "allow");
        classic::check_late_answer_ignored(&fixture.planes, &fixture.service, (CHANNEL, 1), yes)
            .await;
        assert!(fixture
            .store()
            .snapshot(AGENT, CALENDAR)
            .unwrap()
            .row
            .is_none());
        assert!(fixture.source.scopes.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn classic_person_stop_closes_a_mail_turn_on_while_filing_or_awaiting() {
    use crate::{call_mode_tests::classic_stop as classic, test_support::HANG_GUARD};
    use tokio::sync::oneshot;

    const MAIL: &str = "@cortexkit/ability-mail";
    for while_filing in [false, true] {
        let fixture = Fixture::with_source(Platform::MacOs, FakeStore::default());
        fixture.head();
        fixture.service.report_features(Some(CingulateFeatures {
            card_picks: true,
            card_presence: true,
            withdraw_person_stopped: true,
            ..Default::default()
        }));
        fixture.store().enable_unrestricted_mail_fixture(AGENT);
        let call = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            CHANNEL,
            1,
            7,
            serde_json::to_vec(
                &json!({"name":ABILITY_USE,"call_key":classic::CALL_KEY,"arguments":{
                    "ability":MAIL,"action":"mailboxes.list","input":{}
                }}),
            )
            .unwrap(),
        )
        .unwrap();
        let raised = json!({"elicitation_id":ASK,"state":"pending"});
        if while_filing {
            let (called, started) = oneshot::channel();
            let (give_id, reply) = oneshot::channel();
            fixture
                .service
                .then(wire::CONSENT_REQUEST, Reply::Controlled { called, reply });
            let (called, withdrawing) = oneshot::channel();
            let (withdrawn, reply) = oneshot::channel();
            fixture
                .service
                .then(wire::CONSENT_WITHDRAW, Reply::Controlled { called, reply });
            let (writer, mut outgoing) = mpsc::channel(8);
            crate::handle_frame_for_test(call.clone(), &writer, &fixture.planes)
                .await
                .unwrap();
            tokio::time::timeout(HANG_GUARD, async {
                started.await.unwrap();
                let stop = classic::withdraw(&fixture.planes, &call, true);
                let finish_filing = async {
                    assert_eq!(
                        classic::next_reply(&mut outgoing).await.header.corr,
                        call.header.corr
                    );
                    give_id.send(raised).unwrap();
                    withdrawing.await.unwrap();
                    withdrawn
                        .send(json!({"elicitation_id":ASK,"state":"withdrawn"}))
                        .unwrap();
                };
                let (answer, ()) = tokio::join!(stop, finish_filing);
                assert_eq!(answer["answer"], "already_started");
                classic::stopped(&fixture.planes, &call).await;
                while fixture.planes.consent.raised(ASK).is_some() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("stopped Mail filing is taken back");
        } else {
            fixture
                .service
                .then(wire::CONSENT_REQUEST, Reply::Result(raised));
            classic::check_both_stop_frames(&fixture.planes, &fixture.service, call, ASK, false)
                .await;
        }
        let calls = fixture.service.calls();
        let withdrawals: Vec<_> = calls
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_WITHDRAW)
            .map(|(_, params)| params)
            .collect();
        assert_eq!(
            withdrawals,
            [&json!({"elicitation_id":ASK,"reason":"person_stopped"})]
        );
        assert!(!calls
            .iter()
            .any(|(method, _)| method == wire::CONSENT_DETACH));
        let (_, request) = calls
            .iter()
            .find(|(method, _)| method == wire::CONSENT_REQUEST)
            .unwrap();
        let section = &request["card_picks"]["sections"][0];
        let key = section["key"].as_str().unwrap();
        let yes = json!({"elicitation_id":ASK,"state":"answered","answered_choice_id":"allow",
            "picks_digest":request["picks_digest"],"presence":"verified",
            "selections":{key:[section["options"][1]["id"]]}});
        classic::check_late_answer_ignored(&fixture.planes, &fixture.service, (CHANNEL, 1), yes)
            .await;
        assert!(fixture.store().snapshot(AGENT, MAIL).unwrap().row.is_none());
        assert!(fixture.source.scopes.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn in_call_allow_runs_once_with_the_saved_pick_decline_runs_nothing() {
    for decision in ["allow", "decline"] {
        let fixture = Fixture::new(None);
        fixture.head();
        let (called, started) = tokio::sync::oneshot::channel();
        let (finish, reply) = tokio::sync::oneshot::channel();
        fixture
            .service
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id": ASK})),
            )
            .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
        let respond = async {
            started.await.unwrap();
            assert_eq!(*fixture.source.steps.lock().unwrap(), ["status", "choices"]);
            assert!(fixture
                .store()
                .snapshot(AGENT, CALENDAR)
                .unwrap()
                .row
                .is_none());
            finish.send(answer(&fixture.service, decision)).unwrap();
        };
        let (reply, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(fixture.calendar(Some("held-ability-test")), respond)
        })
        .await
        .unwrap();
        let row = fixture.store().snapshot(AGENT, CALENDAR).unwrap().row;
        if decision == "allow" {
            assert_eq!(
                reply,
                json!({"ability": CALENDAR, "version": "1.0.0", "action": "calendars.list", "result": {"items": []}})
            );
            let scopes = fixture.source.scopes.lock().unwrap();
            assert_eq!(scopes.len(), 1);
            assert_eq!(scopes[0].0.as_json(), json!({"calendar":["second"]}));
            assert_eq!(scopes[0].1, 100);
            assert_eq!(
                row.unwrap().picks.stores[Token::Calendar.as_str()],
                ["second"]
            );
        } else {
            assert_eq!(
                reply,
                json!({"outcome":"consent_denied", "grant":"ability"})
            );
            assert!(row.is_none());
            assert!(fixture.source.scopes.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn late_allow_drain_saves_a_row_without_running_the_parked_call() {
    let mut fixture = Fixture::new(None);
    let (publisher, events) = crate::event_publish::tests::publisher();
    let mut calls = crate::journal::call_records::CallRecords::in_memory();
    calls.events = publisher;
    fixture.planes.calls = Arc::new(calls);
    fixture.head();
    let (called, started) = tokio::sync::oneshot::channel();
    let (_keep_waiting, reply) = tokio::sync::oneshot::channel();
    fixture
        .service
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id": ASK})),
        )
        .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply })
        .then(
            wire::CONSENT_DETACH,
            Reply::Result(json!({"elicitation_id": ASK, "state":"pending", "detached":true})),
        );
    let park = crate::computer_grants::CONSENT_PARK_LIMIT;
    let test_wait = std::time::Duration::from_secs(5);
    let expire = async {
        tokio::time::timeout(test_wait, started)
            .await
            .unwrap()
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(park + std::time::Duration::from_millis(1)).await;
        tokio::time::resume();
    };
    let call = fixture.call_with_timeout(
        CHANNEL,
        CALENDAR,
        "calendars.list",
        json!({}),
        Some("parked-ability-test"),
        park + test_wait,
    );
    let ((ty, reply), ()) = tokio::join!(call, expire);
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    assert_eq!(reply["ask_id"], ASK);
    assert!(fixture
        .store()
        .snapshot(AGENT, CALENDAR)
        .unwrap()
        .row
        .is_none());
    let allowed = answer(&fixture.service, "allow");
    fixture
        .service
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[allowed], "cursor":1})),
        )
        .then(wire::CONSENT_GET, Reply::Result(allowed))
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    // The trigger has no operation to run; any read would be the parked call.
    let (_, reply) = fixture
        .call(CHANNEL, CALENDAR, "unknown", json!({}), None)
        .await;
    assert_eq!(reply["outcome"], "ability_unknown_action", "{reply}");
    assert!(fixture
        .store()
        .snapshot(AGENT, CALENDAR)
        .unwrap()
        .row
        .is_some());
    assert!(fixture.source.scopes.lock().unwrap().is_empty());
    let late = fixture
        .planes
        .calls
        .late_results(
            "reserved:prefrontal",
            &cortexkit_role_tool_provider::late_results::LateResultsRequest::new(),
            crate::wall_clock_ms(),
        )
        .unwrap();
    assert!(
        late.entries.is_empty(),
        "the parked call has no late result"
    );
    crate::event_publish::tests::settle().await;
    let writes = events.writes.lock().unwrap();
    assert_eq!(
        writes.len(),
        1,
        "only the change to ability access is published"
    );
    assert!(matches!(
        writes[0].kind,
        crate::event_publish::Kind::AbilityAccessChanged { .. }
    ));
}

#[tokio::test]
async fn keyed_replay_cannot_cross_alfonso_scopes_or_a_revoke() {
    let fixture = Fixture::new(None);
    fixture.bind(
        CHANNEL,
        "first-flow",
        true,
        Some(AGENT),
        true,
        ABILITY_USE_CAPABILITY,
    );
    fixture.bind(
        CHANNEL + 1,
        "other-flow",
        true,
        Some("other-alfonso"),
        true,
        ABILITY_USE_CAPABILITY,
    );
    fixture.seed(AGENT);
    fixture.seed("other-alfonso");
    let key = Some("shared-ability-replay-key");
    let original = fixture.calendar(key).await;
    assert_eq!(original["result"], json!({"items":[]}));
    assert_eq!(fixture.calendar(key).await, original);
    let (ty, other) = fixture
        .call(CHANNEL + 1, CALENDAR, "calendars.list", json!({}), key)
        .await;
    assert_eq!(ty, FrameType::Error, "{other}");
    assert_eq!(other["code"], "call_result_not_retained");
    fixture.store().revoke(AGENT, CALENDAR).unwrap().unwrap();
    assert_eq!(
        fixture.calendar(key).await["outcome"],
        "ability_grant_required"
    );
    fixture.seed(AGENT);
    assert_eq!(
        fixture.calendar(key).await["outcome"],
        "ability_grant_required",
        "a regrant cannot reopen an older pick set"
    );
    assert_eq!(fixture.source.scopes.lock().unwrap().len(), 1);
}
fn activity_endings(export: &str, actions: &[&str]) -> Vec<Value> {
    let mut effects = std::collections::BTreeMap::new();
    export
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|mut row| {
            match row["do"].as_str() {
                Some("begin") => {
                    effects.insert(row["id"].as_str().unwrap().to_owned(), row["what"].clone());
                    return None;
                }
                Some("end") => {
                    row["what"] = effects
                        .remove(row["id"].as_str().unwrap())
                        .expect("end matches a begin");
                }
                Some("note") => {}
                _ => return None,
            }
            actions
                .contains(&row["what"].as_str().unwrap())
                .then_some(row)
        })
        .collect()
}
